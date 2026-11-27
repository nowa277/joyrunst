//! M3 一键流水线与设备运维端点 (`/api/fleet/{key}/run|stop-pipeline|device-log`,
//! `/api/fleet/wifi-enable`)。
//!
//! 行为基准: `reference/webui/runner.py` (`run_pipeline` / `stop_pipeline` 的
//! confirm 语义、步骤表与容错顺序) 与 `reference/scripts/joyrun_wifi.sh --enable`。
//! 步骤失败不中断后续步骤 (逐条 `ok=false`), 只有 start 失败才使一键开跑整体失败。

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

/// confirm 停播后的轮询窗口 — runner.py:57-65 (`_wait_not_playing` 8s)。
const PRE_STOP_POLL: Duration = Duration::from_secs(8);
/// 守卫轮询间隔 — runner.py:189 / face_watch.py `--interval 1.5`。
const GUARD_INTERVAL: Duration = Duration::from_millis(1_500);
/// 直连 adb 步骤超时 (与 jr-adb 统一子命令超时一致)。
const STEP_TIMEOUT: Duration = Duration::from_secs(15);
/// registry 未配置配速时的默认值 — runner.py:183。
const DEFAULT_SPEED_KMH: f64 = 13.33;
/// 步骤 detail 截断长度 — runner.py:135 `str(detail)[:220]`。
const DETAIL_LIMIT: usize = 220;
/// device-log 默认行数 — main.py:300-314 / adbtools.py:131-134。
const DEFAULT_LOG_LINES: u32 = 40;
/// device-log 行数上限 (防御性收敛, 避免拉爆 adb 输出)。
const MAX_LOG_LINES: u32 = 10_000;

/// 流水线互斥槽 — 同一设备同时只允许一个 run/stop-pipeline (runner.py
/// `_lock_for`/`_active` 语义); Drop 时自动释放。
pub(crate) struct PipelineSlot {
    busy: Arc<Mutex<HashSet<String>>>,
    key: String,
}

impl PipelineSlot {
    /// 尝试占用 `key`; 已被占用返回 `None`。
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

/// 单个流水线步骤 — 与 preset/guard 的步骤表同形。
#[derive(Debug, Serialize)]
struct StepDto {
    step: String,
    ok: bool,
    detail: String,
}

/// 流水线结果 (`{ok, steps}`; confirm 场景走 409 的独立错误形态)。
#[derive(Debug, Serialize)]
struct PipelineOutcome {
    ok: bool,
    steps: Vec<StepDto>,
}

/// 步骤累加器 — 逐条截断 detail, 不因单步失败中断。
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

/// strip + 按字符截断 (runner.py 的 `str(detail)[:220]`)。
fn clip(text: &str) -> String {
    let text = text.trim();
    if text.chars().count() <= DETAIL_LIMIT {
        text.to_owned()
    } else {
        text.chars().take(DETAIL_LIMIT).collect()
    }
}

/// 步骤失败 → 400 `{"error": "... 失败: ...", "detail": ...}`。
fn step_error(step: &str, detail: impl Into<String>) -> Response {
    let detail = detail.into();
    guard::error_with_detail(format!("{step} 失败: {detail}"), detail)
}

/// `POST /api/fleet/{key}/run {confirm?:bool}` — runner.py:125-207 等价:
/// 状态确认 → (可选) 停旧播放 → 预置 → 人脸 → **RS connect** → settings 整包 →
/// 守卫 → start → 终态。
pub(crate) async fn post_fleet_run(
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
    // 每设备流水线互斥 (runner.py:141-143): 并发 run 直接 400。
    let Some(_slot) = state.try_pipeline_slot(&key) else {
        return ApiError::bad_request("该设备的流水线正在执行中").into_response();
    };
    let initial = handle.status();

    // playing/error 需要前端显式确认 (runner.py:146-156); 未确认前不做任何动作。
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

    // ③ confirm=true 且正在播放: stop 并轮询等状态机离开 playing (≤8s)。
    if initial.state == EngineState::Playing && confirm {
        let stopped = handle.call(|reply| Command::Stop { reply }).await;
        let after = wait_not_playing(&handle, PRE_STOP_POLL).await;
        let mut detail = format!("confirm=true, stop 后 state={}", after.state.as_str());
        if let Err(error) = &stopped {
            detail.push_str(&format!("; stop 失败: {error}"));
        }
        steps.push("stop", after.state != EngineState::Playing, detail);
    }

    // ④ 预置 (registry 参数或未登记默认); preset 自身的子步骤逐条进入流水线。
    let params = entry.map(preset_params).unwrap_or_default();
    match preset(&state.adb, &serial, &params).await {
        Ok(preset_steps) => {
            for preset_step in preset_steps {
                steps.push(preset_step.name, preset_step.ok, preset_step.detail);
            }
        }
        Err(error) => steps.push("preset", false, error.to_string()),
    }

    // ⑤ registry face 非空才推送; 未配置记录跳过 (runner.py:166-170)。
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

    // ⑤½ RS connect (runner.py:172-180): 每次开跑都重连 — error 态重建通道
    // (设备已被引擎释放), ready 态幂等 (回路线起点)。失败即终止流水线。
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

    // ⑥ settings 整包 (runner.py:182-185): 配速取 registry, 其余固定。
    // seed 每跑随机 (拟真): 固定 seed 会让横向抖动/配速相位/精度游走/减速带位置
    // 天天相同, 同一路线的 GPS 轨迹完全重合 — 服务端连看两次跑就能看出机器特征。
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

    // ⑦ 守卫: 未在跑则拉起重启恢复时也复用的 1.5s 轮询任务。
    let guard_detail = ensure_guard(&state, &key, &handle);
    steps.push("guard", true, guard_detail);

    // ⑧ start — 唯一决定整体 ok 的步骤 (runner.py:192-197)。
    let started = handle.call(|reply| Command::Start { reply }).await;
    let start_ok = started.is_ok();
    steps.push(
        "start",
        start_ok,
        started.map_or_else(|error| error.to_string(), |()| "ok".to_owned()),
    );

    // ⑨ 最终状态 (始终 ok, 仅作展示 — runner.py:198-200)。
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

/// `POST /api/fleet/{key}/stop-pipeline {confirm?:bool}` — runner.py:210-267 等价:
/// 守卫总是先停; playing/paused/error 未确认 → 409; error 只 disconnect;
/// 正常态 pause → stop → 复查 → disconnect。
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

    // ① 守卫 stop + 台账置 false — 无论如何先做 (runner.py:225-228)。
    let guard_detail = stop_guard(&state, &key);
    steps.push("guard", true, guard_detail);

    // ② playing/paused 未确认: 409 (守卫已停)。
    if matches!(initial.state, EngineState::Playing | EngineState::Paused) && !confirm {
        return guard::confirm_required("正在播放, 前端须先弹确认 (confirm=true)");
    }
    // error 未确认: 保护错误现场, 409。
    if initial.state == EngineState::Error && !confirm {
        return guard::confirm_required(
            "RS 处于 error 态, 未经确认不动 RS (避免清掉错误现场); 仅停了守卫",
        );
    }

    if initial.state == EngineState::Error {
        // ③ error 已确认: 跳过 pause/stop, 仅 disconnect (runner.py:242-245)。
        match state.fleet.disconnect(&key).await {
            Ok(()) => steps.push("disconnect", true, "error 态, 仅 disconnect"),
            Err(error) => steps.push("disconnect", false, error.to_string()),
        }
    } else {
        // ④ 正常态: pause → stop → sleep 1s → 复查 → disconnect。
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
            // runner.py:252-258 — stop 后仍在播放则跳过 disconnect, 防误伤。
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

/// `GET /api/fleet/{key}/device-log?lines=40` — 设备端 jrpatch.log tail。
pub(crate) async fn get_fleet_device_log(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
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

/// `POST /api/fleet/wifi-enable {serial}` — `joyrun_wifi.sh --enable` 等价:
/// `tcpip 5555` → 读 wlan0 inet → `connect ip:5555` → registry 条目 wifi 回写。
pub(crate) async fn post_fleet_wifi_enable(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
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

    // ① adb -s <serial> tcpip 5555
    match state
        .adb
        .run(&["-s", serial, "tcpip", "5555"], STEP_TIMEOUT)
        .await
    {
        Ok(output) if !output.is_error() => {}
        Ok(output) => return step_error("tcpip 5555", output.text),
        Err(error) => return step_error("tcpip 5555", error.to_string()),
    }

    // ①½ tcpip 会重启设备 adbd (USB 短暂掉线): 等设备恢复后再读 wlan0,
    // 否则必然命中 adbd 重启窗口的 `error: closed` (真机验收发现)。
    let _ = state
        .adb
        .run(&["-s", serial, "wait-for-device"], STEP_TIMEOUT)
        .await;

    // ② adb shell ip -f inet addr show wlan0 → 首个 inet IPv4 (重试 ~10s)
    let ip = match read_wlan_ip_retry(&state.adb, serial).await {
        Ok(Some(ip)) => ip,
        Ok(None) => return step_error("读取 wlan0 IP", "输出中没有 inet 地址"),
        Err(error) => return step_error("读取 wlan0 IP", error.to_string()),
    };

    // ③ adb connect <ip>:5555
    let address = format!("{ip}:5555");
    if let Err(error) = state.adb.connect_wifi(&address).await {
        return step_error("adb connect", error.to_string());
    }

    // ④ registry 条目 wifi 更新 (load/save 语义; 找不到条目视为步骤失败)。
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

/// 轮询直到离开 playing 或超时 (runner.py:57-65)。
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

/// 确保该会话有运行中的守卫; 返回步骤 detail。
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

/// 停掉该会话的守卫 (幂等) 并把台账置 false。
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

/// 流水线结束后清理已停止的守卫句柄, 保持 guards 表与实际运行态一致。
fn refresh_guards(state: &AppState) {
    state
        .guards
        .lock()
        .expect("guards lock poisoned")
        .retain(|_, guard| guard.report().running);
}

/// tcpip 重启 adbd 后读 wlan0 — 最多重试 20 次 × 500ms (约 10s)。
/// 返回 `Ok(None)` = 设备已恢复但 wlan0 没有 inet 地址; `Err` = 始终读不到。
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

/// 从 `ip -f inet addr show wlan0` 输出提取首个 inet IPv4 (去掉 /prefix)。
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

/// 跑级随机种子: 纳秒时钟 × 黄金比例, 截到 Settings 合法域 0..=2^31-1
/// (不引 rand 依赖; 每次一键流水线取一次, 同跑内所有拟真维度共享该种子)。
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

    /// 同 key 互斥; 不同 key 独立; Drop 释放。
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
