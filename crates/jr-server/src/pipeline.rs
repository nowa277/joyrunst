//! One-click run/stop pipelines and device ops (`/api/fleet/{key}/run|stop-pipeline|device-log`,
//! `/api/fleet/wifi-enable`).
//!
//! Behavioral baseline: `reference/webui/runner.py` (`run_pipeline` / `stop_pipeline`
//! confirmation, step tables, and fault tolerance) and `joyrun_wifi.sh --enable`.
//! Intermediate step failures are recorded with `ok=false` without aborting; only `connect`
//! aborts early, and `start` determines overall `run` success.

use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::Bytes,
    extract::{Path as UrlPath, Query, State},
    response::{IntoResponse, Response},
};
use jr_adb::Adb;
use jr_core::Settings;
use jr_engine::{Command, Handle, State as EngineState, Status};
use jr_guard::MODULE_LOG;
use jr_preset::{preset, push_face};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    AppState,
    fleet::{find_entry, load_doc_or_default, matches_serial, preset_params, session_not_found},
    guard::{self, ApiError, json_ok, parse_object},
};

/// Polling window after confirmed pre-stop (`_wait_not_playing`, 8 s).
const PRE_STOP_POLL: Duration = Duration::from_secs(8);
/// Face-guard polling interval (`--interval 1.5`).
const GUARD_INTERVAL: Duration = Duration::from_millis(1_500);
/// Direct ADB command timeout (matches `jr-adb` subcommand timeout).
const STEP_TIMEOUT: Duration = Duration::from_secs(15);
/// Fallback speed (km/h) when unregistered (`runner.py:183`).
const DEFAULT_SPEED_KMH: f64 = 13.33;
/// Per-step detail truncation limit in chars (`runner.py:135`).
const DETAIL_LIMIT: usize = 220;
/// Default tail line count for `device-log` (`main.py:300-314`).
const DEFAULT_LOG_LINES: u32 = 40;
/// Upper bound on `device-log` lines to prevent unbounded ADB output.
const MAX_LOG_LINES: u32 = 10_000;

/// RAII per-device pipeline exclusion guard: permits at most one concurrent
/// `run`/`stop-pipeline` per key (`runner.py` `_lock_for`) and releases on drop.
pub(crate) struct PipelineSlot {
    busy: Arc<Mutex<HashSet<String>>>,
    key: String,
}

impl PipelineSlot {
    /// Acquires the exclusive slot for `key`, returning `None` if already held.
    pub(crate) fn acquire(busy: &Arc<Mutex<HashSet<String>>>, key: &str) -> Option<Self> {
        let mut set = busy.lock().expect("pipeline lock poisoned");
        if !set.insert(key.to_owned()) {
            return None;
        }
        Some(Self {
            busy: Arc::clone(busy),
            key: key.to_owned(),
        })
    }
}

impl Drop for PipelineSlot {
    fn drop(&mut self) {
        self.busy
            .lock()
            .expect("pipeline lock poisoned")
            .remove(&self.key);
    }
}

/// Per-step pipeline result matching preset/guard step table shape.
#[derive(Debug, Serialize)]
struct StepDto {
    step: String,
    ok: bool,
    detail: String,
}

/// Pipeline outcome (`{ok, steps}`; confirmation gates return 409 separately).
#[derive(Debug, Serialize)]
struct PipelineOutcome {
    ok: bool,
    steps: Vec<StepDto>,
}

/// Step collector that clips `detail` and continues past non-fatal failures.
#[derive(Default)]
struct Steps(Vec<StepDto>);

impl Steps {
    fn new() -> Self {
        Self(Vec::new())
    }

    fn push(&mut self, step: impl Into<String>, ok: bool, detail: impl Into<String>) {
        self.0.push(StepDto {
            step: step.into(),
            ok,
            detail: clip(&detail.into()),
        });
    }

    fn all_ok(&self) -> bool {
        self.0.iter().all(|step| step.ok)
    }
}

/// Trims whitespace and truncates to `DETAIL_LIMIT` chars (`str(detail)[:220]`).
fn clip(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= DETAIL_LIMIT {
        text.to_owned()
    } else {
        text.chars().take(DETAIL_LIMIT).collect()
    }
}

/// Formats a step failure into a 400 response with structured `detail`.
fn step_error(step: &str, detail: impl Into<String>) -> Response {
    let detail = detail.into();
    guard::error_with_detail(format!("{step} 失败: {detail}"), detail)
}

/// `POST /api/fleet/{key}/run {confirm?:bool}` (`runner.py:125-207`):
/// confirm gate -> optional pre-stop -> preset -> face -> reconnect -> settings -> guard -> start -> status.
pub(crate) async fn post_fleet_run(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> Response {
    if let Err(error) = crate::require_adb(&state) {
        return error.into_response();
    }
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    let confirm = data
        .get("confirm")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let Some(handle) = state.fleet.get(&key) else {
        return session_not_found(&key);
    };
    // Enforce per-device mutual exclusion (`runner.py:141-143`): concurrent run returns 400.
    let Some(_slot) = state.try_pipeline_slot(&key) else {
        return ApiError::bad_request("该设备的流水线正在执行中").into_response();
    };
    let initial = handle.status();

    // Playing/error states require explicit caller confirmation before mutating anything.
    if initial.state == EngineState::Playing && !confirm {
        return guard::confirm_required(
            "RS 实例正在播放 (state=playing), 请在 UI 确认后重试 (confirm)",
        );
    }
    if initial.state == EngineState::Error && !confirm {
        return guard::confirm_required(
            "RS 实例处于 error (设备掉线/注入被拆)。一键开跑会重连覆盖现场, 需 UI 确认 (confirm)",
        );
    }

    let serial = initial.udid.clone().unwrap_or_else(|| key.clone());
    let doc = load_doc_or_default(&state.registry);
    let entry = find_entry(&doc, &serial);
    let mut steps = Steps::new();

    // 3. Confirmed restart from playing: stop and poll until engine leaves playing (<= 8 s).
    if initial.state == EngineState::Playing && confirm {
        let stopped = handle.call(|reply| Command::Stop { reply }).await;
        let after = wait_not_playing(&handle, PRE_STOP_POLL).await;
        let mut detail = format!("confirm=true, stop 后 state={}", after.state.as_str());
        if let Err(error) = &stopped {
            detail.push_str(&format!("; stop 失败: {error}"));
        }
        steps.push("stop", after.state != EngineState::Playing, detail);
    }

    // 4. Device preset (registry params or defaults); append each preset sub-step.
    let params = entry.map(preset_params).unwrap_or_default();
    match preset(&state.adb, &serial, &params).await {
        Ok(preset_steps) => {
            for preset_step in preset_steps {
                steps.push(preset_step.name, preset_step.ok, preset_step.detail);
            }
        }
        Err(error) => steps.push("preset", false, error.to_string()),
    }

    // 5. Push registered face image if configured; skip otherwise.
    match entry
        .map(|entry| entry.face.as_str())
        .filter(|face| !face.is_empty())
    {
        Some(face) => match push_face(&state.adb, &serial, Path::new(face)).await {
            Ok(detail) => steps.push("face", true, detail),
            Err(error) => steps.push("face", false, error.to_string()),
        },
        None => steps.push("face", true, "registry 未配置人脸, 跳过"),
    }

    // 5b. Reconnect channel on every run: rebuilds channel after error (engine released it),
    //     idempotent in ready state (resets to route origin). Failure aborts the pipeline.
    let target = state
        .fleet
        .saved_sessions()
        .into_iter()
        .find(|saved| saved.key == key)
        .map_or_else(
            || jr_engine::Target::Udid(serial.clone()),
            |saved| saved.target.to_target(),
        );
    match handle
        .call(|reply| Command::Connect {
            target,
            options: jr_engine::AndroidOptions::default(),
            reply,
        })
        .await
    {
        Ok(()) => {
            let status = handle.status();
            let mode = status
                .diagnostics
                .as_ref()
                .and_then(|diagnostics| diagnostics.mode)
                .map_or("?", |mode| match mode {
                    jr_engine::ChannelMode::TestProvider => "testprovider",
                    jr_engine::ChannelMode::Settings => "settings",
                });
            steps.push("connect", true, format!("mode={mode}"));
        }
        Err(error) => {
            steps.push("connect", false, error.to_string());
            refresh_guards(&state);
            return json_ok(&PipelineOutcome {
                ok: false,
                steps: steps.0,
            });
        }
    }

    // 6. Push full settings payload (`runner.py:182-185`): speed from registry, rest fixed.
    //    Randomize `random_seed` per run so lateral jitter, speed phase, accuracy drift, and
    //    slowdown zones vary across runs instead of replaying identical GPS traces.
    let speed = entry.map_or(DEFAULT_SPEED_KMH, |entry| entry.speed_kmh);
    let settings = Settings {
        speed_kmh: speed,
        interval: 1.0,
        speed_variation_pct: 3.0,
        lateral_variation_m: 1.5,
        variation_period: 10.0,
        loop_: true,
        random_seed: run_seed(),
    };
    match handle
        .call(|reply| Command::Settings { settings, reply })
        .await
    {
        Ok(()) => steps.push("settings", true, format!("speed_kmh={speed}")),
        Err(error) => steps.push("settings", false, error.to_string()),
    }

    // 7. Ensure the 1.5 s face guard is running (same cadence used by startup recovery).
    let guard_detail = ensure_guard(&state, &key, &handle);
    steps.push("guard", true, guard_detail);

    // 8. Start playback — sole determinant of overall pipeline `ok` (`runner.py:192-197`).
    let started = handle.call(|reply| Command::Start { reply }).await;
    let start_ok = started.is_ok();
    steps.push(
        "start",
        start_ok,
        started.map_or_else(|error| error.to_string(), |()| "ok".to_owned()),
    );

    // 9. Snapshot final state (informational, always `ok=true`).
    let final_status = handle.status();
    steps.push(
        "status",
        true,
        format!(
            "state={} total_m={} route={}",
            final_status.state.as_str(),
            final_status.total_m,
            if final_status.route.name.is_empty() {
                "-"
            } else {
                &final_status.route.name
            }
        ),
    );

    refresh_guards(&state);
    json_ok(&PipelineOutcome {
        ok: start_ok,
        steps: steps.0,
    })
}

/// `POST /api/fleet/{key}/stop-pipeline {confirm?:bool}` (`runner.py:210-267`):
/// always stops the guard first; gates playing/paused/error on `confirm` (409);
/// error disconnects directly; normal states run pause -> stop -> verify -> disconnect.
pub(crate) async fn post_fleet_stop_pipeline(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    let confirm = data
        .get("confirm")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let Some(handle) = state.fleet.get(&key) else {
        return session_not_found(&key);
    };
    let Some(_slot) = state.try_pipeline_slot(&key) else {
        return ApiError::bad_request("该设备的流水线正在执行中").into_response();
    };
    let initial = handle.status();
    let mut steps = Steps::new();

    // 1. Always stop guard and clear ledger flag first (`runner.py:225-228`).
    let guard_detail = stop_guard(&state, &key);
    steps.push("guard", true, guard_detail);

    // 2. Require confirmation while playing or paused (guard already stopped).
    if matches!(initial.state, EngineState::Playing | EngineState::Paused) && !confirm {
        return guard::confirm_required("正在播放, 前端须先弹确认 (confirm=true)");
    }
    // Preserve error state until explicitly confirmed.
    if initial.state == EngineState::Error && !confirm {
        return guard::confirm_required(
            "RS 处于 error 态, 未经确认不动 RS (避免清掉错误现场); 仅停了守卫",
        );
    }

    if initial.state == EngineState::Error {
        // 3. Confirmed error state: skip pause/stop and disconnect only.
        match state.fleet.disconnect(&key).await {
            Ok(()) => steps.push("disconnect", true, "error 态, 仅 disconnect"),
            Err(error) => steps.push("disconnect", false, error.to_string()),
        }
    } else {
        // 4. Normal state: pause -> stop -> 1 s settle -> verify not playing -> disconnect.
        match handle.call(|reply| Command::Pause { reply }).await {
            Ok(()) => steps.push("pause", true, "ok"),
            Err(error) => steps.push("pause", false, error.to_string()),
        }
        match handle.call(|reply| Command::Stop { reply }).await {
            Ok(()) => steps.push("stop", true, "ok"),
            Err(error) => steps.push("stop", false, error.to_string()),
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        if handle.status().state == EngineState::Playing {
            // Skip disconnect if playback failed to stop to avoid tearing down an active feed.
            steps.push(
                "disconnect",
                false,
                "stop 后仍在播放, 跳过 disconnect (防误伤)",
            );
        } else {
            match state.fleet.disconnect(&key).await {
                Ok(()) => steps.push("disconnect", true, "ok"),
                Err(error) => steps.push("disconnect", false, error.to_string()),
            }
        }
    }

    let final_status = handle.status();
    steps.push(
        "status",
        true,
        format!("state={}", final_status.state.as_str()),
    );
    refresh_guards(&state);
    let ok = steps.all_ok();
    json_ok(&PipelineOutcome { ok, steps: steps.0 })
}

/// `GET /api/fleet/{key}/device-log?lines=40` — tails on-device `jrpatch.log`.
pub(crate) async fn get_fleet_device_log(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    if let Err(error) = crate::require_adb(&state) {
        return error.into_response();
    }
    let Some(handle) = state.fleet.get(&key) else {
        return session_not_found(&key);
    };
    let serial = handle.status().udid.unwrap_or_else(|| key.clone());
    let lines = query
        .get("lines")
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(DEFAULT_LOG_LINES)
        .clamp(1, MAX_LOG_LINES)
        .to_string();
    match state
        .adb
        .shell_checked(
            &serial,
            &["tail", "-n", lines.as_str(), MODULE_LOG],
            STEP_TIMEOUT,
        )
        .await
    {
        Ok(log) => json_ok(&json!({ "log": log, "channel": key })),
        Err(error) => ApiError::bad_request(error.to_string()).into_response(),
    }
}

/// `POST /api/fleet/wifi-enable {serial}` (`joyrun_wifi.sh --enable`):
/// `tcpip 5555` -> read `wlan0` IPv4 -> `adb connect ip:5555` -> persist `wifi` in registry.
pub(crate) async fn post_fleet_wifi_enable(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    if let Err(error) = crate::require_adb(&state) {
        return error.into_response();
    }
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    let Some(serial) = data
        .get("serial")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|serial| !serial.is_empty())
    else {
        return ApiError::bad_request("serial required").into_response();
    };

    // 1. adb -s <serial> tcpip 5555
    match state
        .adb
        .run(&["-s", serial, "tcpip", "5555"], STEP_TIMEOUT)
        .await
    {
        Ok(output) if !output.is_error() => {}
        Ok(output) => return step_error("tcpip 5555", output.text),
        Err(error) => return step_error("tcpip 5555", error.to_string()),
    }

    // 1b. `tcpip` restarts on-device `adbd` (transient USB drop); wait for reconnect
    //     before querying `wlan0` to avoid `error: closed` during the restart window.
    let _ = state
        .adb
        .run(&["-s", serial, "wait-for-device"], STEP_TIMEOUT)
        .await;

    // 2. Read first IPv4 address from `ip -f inet addr show wlan0` (retry ~10 s).
    let ip = match read_wlan_ip_retry(&state.adb, serial).await {
        Ok(Some(ip)) => ip,
        Ok(None) => return step_error("读取 wlan0 IP", "输出中没有 inet 地址"),
        Err(error) => return step_error("读取 wlan0 IP", error.to_string()),
    };

    // 3. adb connect <ip>:5555
    let address = format!("{ip}:5555");
    if let Err(error) = state.adb.connect_wifi(&address).await {
        return step_error("adb connect", error.to_string());
    }

    // 4. Persist `wifi` address into the matching registry entry (missing entry fails the step).
    let mut doc = load_doc_or_default(&state.registry);
    let Some((alias, entry)) = doc
        .entries
        .iter_mut()
        .find(|(_, entry)| matches_serial(entry, serial))
    else {
        return step_error("registry", format!("serial 未登记: {serial}"));
    };
    entry.wifi = address.clone();
    let alias = alias.clone();
    if let Err(error) = state.registry.save(&doc) {
        return step_error("registry save", error.to_string());
    }
    tracing::info!(alias, serial, address, "WiFi adb 已开通");
    json_ok(&json!({ "ok": true, "address": address }))
}

/// Polls session status until it leaves `Playing` or `limit` elapses.
async fn wait_not_playing(handle: &Handle, limit: Duration) -> Status {
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let status = handle.status();
        if status.state != EngineState::Playing || tokio::time::Instant::now() >= deadline {
            return status;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Ensures a face guard is running for `key`; returns step detail.
fn ensure_guard(state: &AppState, key: &str, handle: &Handle) -> String {
    let running = {
        let guards = state.guards.lock().expect("guards lock poisoned");
        guards.get(key).is_some_and(|guard| guard.report().running)
    };
    if running {
        return "已在运行 (interval=1.5s)".to_owned();
    }
    let serial = handle.status().udid.unwrap_or_else(|| key.to_owned());
    let guard = jr_guard::spawn(Arc::clone(&state.adb), serial, GUARD_INTERVAL);
    let replaced = state
        .guards
        .lock()
        .expect("guards lock poisoned")
        .insert(key.to_owned(), guard);
    if let Some(replaced) = replaced {
        replaced.stop();
    }
    state.fleet.set_guard(key, true);
    "started (interval=1.5s)".to_owned()
}

/// Idempotently stops the face guard for `key` and clears its ledger flag.
fn stop_guard(state: &AppState, key: &str) -> String {
    let removed = state
        .guards
        .lock()
        .expect("guards lock poisoned")
        .remove(key);
    let detail = match removed {
        Some(guard) => {
            guard.stop();
            "stopped".to_owned()
        }
        None => "not running".to_owned(),
    };
    state.fleet.set_guard(key, false);
    detail
}

/// Prunes stopped guard handles so the guard map matches live task state.
fn refresh_guards(state: &AppState) {
    state
        .guards
        .lock()
        .expect("guards lock poisoned")
        .retain(|_, guard| guard.report().running);
}

/// Retries `wlan0` IPv4 lookup after `tcpip` restarts `adbd` (up to 20 x 500 ms = ~10 s).
/// Returns `Ok(None)` if reachable without an inet address, or `Err` on persistent ADB failure.
async fn read_wlan_ip_retry(adb: &Adb, serial: &str) -> Result<Option<String>, jr_adb::Error> {
    let mut last_error = None;
    for _ in 0..20 {
        match adb
            .shell_checked(
                serial,
                &["ip", "-f", "inet", "addr", "show", "wlan0"],
                STEP_TIMEOUT,
            )
            .await
        {
            Ok(text) => {
                if let Some(ip) = parse_wlan_ip(&text) {
                    return Ok(Some(ip));
                }
                last_error = None;
            }
            Err(error) => last_error = Some(error),
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    match last_error {
        Some(error) => Err(error),
        None => Ok(None),
    }
}

/// Extracts the first IPv4 address (stripping `/prefix`) from `ip -f inet addr show wlan0`.
fn parse_wlan_ip(text: &str) -> Option<String> {
    for line in text.lines() {
        let Some(position) = line.find("inet ") else {
            continue;
        };
        let Some(token) = line[position + "inet ".len()..].split_whitespace().next() else {
            continue;
        };
        let ip = token.split('/').next().unwrap_or(token);
        if ip.parse::<std::net::Ipv4Addr>().is_ok() {
            return Some(ip.to_owned());
        }
    }
    None
}

/// Per-run random seed derived from wall-clock nanos * golden-ratio constant, clamped to
/// `0..=2^31-1` (no `rand` dependency; shared across all jitter dimensions within one run).
fn run_seed() -> i64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(14, |d| d.as_nanos() as u64);
    (nanos.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 33) as i64 % 2_147_483_648
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use jr_engine::{ChannelMode, ChannelSpawner, Fleet, WatchdogPolicy, mock::MockSpawner};

    use super::*;

    /// Same key is mutually exclusive; distinct keys are independent; released on Drop.
    #[tokio::test]
    async fn pipeline_slot_is_exclusive_and_released_on_drop() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state_dir = dir.path().join("state");
        std::fs::create_dir_all(&state_dir).expect("state dir");
        let adb = Arc::new(jr_adb::Adb::from_path(PathBuf::from("/nonexistent")));
        let spawner: Arc<dyn ChannelSpawner> = Arc::new(MockSpawner::new(ChannelMode::Settings));
        let fleet = Fleet::new(
            spawner,
            Arc::clone(&adb),
            Some(state_dir),
            WatchdogPolicy::default(),
        );
        let state = AppState::new(
            fleet,
            adb,
            dir.path().join("devices.json"),
            dir.path().join("face"),
        );

        let first = state.try_pipeline_slot("a").expect("first slot");
        assert!(state.try_pipeline_slot("a").is_none(), "同 key 必须互斥");
        let other = state.try_pipeline_slot("b").expect("other key independent");
        drop(first);
        assert!(state.try_pipeline_slot("a").is_some(), "Drop 后释放");
        drop(other);
    }
}
