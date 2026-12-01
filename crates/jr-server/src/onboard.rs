//! `POST /api/fleet/onboard` — new-device onboarding pipeline (mirrors `joyrun_new_device.sh`:
//! install APK -> grant permissions/appops -> preset -> push face -> register -> connect).
//!
//! Automated step failures do not abort subsequent diagnostic steps. Steps requiring human
//! action are emitted in `manual` (`ok=false` with actionable `detail`). `done` is true iff
//! all automated and blocking steps succeeded (non-blocking manual checks like login excluded).

use std::{path::PathBuf, sync::Arc, time::Duration};

use axum::{
    body::Bytes,
    extract::State,
    response::{IntoResponse, Response},
};
use jr_adb::{Adb, DeviceState};
use jr_engine::{AndroidOptions, Target};
use jr_preset::{PACKAGE, preset, push_face};
use jr_registry::{DeviceEntry, RegistryDoc};
use serde::Serialize;
use serde_json::Value;

use crate::{
    AppState,
    fleet::{find_entry, load_doc_or_default, matches_serial, preset_params},
    guard::{ApiError, json_ok, parse_object},
};

/// Direct ADB shell command timeout.
const STEP_TIMEOUT: Duration = Duration::from_secs(15);
/// APK install timeout (large package pushes exceed standard shell timeouts).
const INSTALL_TIMEOUT: Duration = Duration::from_secs(120);
/// Runtime permissions granted via `pm grant` (`joyrun_new_device.sh:48-51`).
const PERMISSIONS: [&str; 4] = [
    "android.permission.CAMERA",
    "android.permission.ACCESS_FINE_LOCATION",
    "android.permission.ACCESS_COARSE_LOCATION",
    "android.permission.ACTIVITY_RECOGNITION",
];

/// `POST /api/fleet/onboard` — `{serial}` -> `{steps, done, manual}`.
pub(crate) async fn post_onboard(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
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
    json_ok(&run(&state, serial).await)
}

/// Per-step result matching the preset/guard step table shape.
#[derive(Debug, Serialize)]
struct StepDto {
    step: String,
    ok: bool,
    detail: String,
}

/// Onboarding pipeline response payload.
#[derive(Debug, Serialize)]
struct OnboardOutcome {
    steps: Vec<StepDto>,
    /// True when every automated (and blocking manual) step succeeded.
    done: bool,
    /// Names of steps requiring manual operator intervention.
    manual: Vec<String>,
}

/// Accumulates step outcomes and tracks overall automated success.
struct Pipeline {
    steps: Vec<StepDto>,
    manual: Vec<String>,
    auto_ok: bool,
}

impl Pipeline {
    fn new() -> Self {
        Self {
            steps: Vec::new(),
            manual: Vec::new(),
            auto_ok: true,
        }
    }

    fn step(&mut self, name: impl Into<String>, ok: bool, detail: impl Into<String>) {
        if !ok {
            self.auto_ok = false;
        }
        self.steps.push(StepDto {
            step: name.into(),
            ok,
            detail: detail.into(),
        });
    }

    /// Records a manual step (`ok=false`); if `blocking`, marks overall `done=false`.
    fn manual_step(&mut self, name: &str, detail: impl Into<String>, blocking: bool) {
        if blocking {
            self.auto_ok = false;
        }
        self.steps.push(StepDto {
            step: name.to_owned(),
            ok: false,
            detail: detail.into(),
        });
        self.manual.push(name.to_owned());
    }

    fn finish(self) -> OnboardOutcome {
        OnboardOutcome {
            steps: self.steps,
            done: self.auto_ok,
            manual: self.manual,
        }
    }
}

/// Executes the onboarding sequence without holding any shared locks.
async fn run(state: &AppState, serial: &str) -> OnboardOutcome {
    let mut pipeline = Pipeline::new();
    let adb = &state.adb;

    // 1. get-state — abort early if unauthorized or offline.
    match adb.get_state(serial).await {
        Ok(DeviceState::Device) => pipeline.step("get-state", true, "device"),
        Ok(DeviceState::Unauthorized) => {
            pipeline.step(
                "get-state",
                false,
                "设备未授权: 请在手机上确认 USB 调试授权",
            );
            pipeline.manual_step(
                "需授权",
                "在手机开发者选项/弹窗中允许 USB 调试后重试接入",
                true,
            );
            return pipeline.finish();
        }
        Ok(other) => {
            pipeline.step(
                "get-state",
                false,
                format!("设备状态: {}", state_label(other)),
            );
            return pipeline.finish();
        }
        Err(error) => {
            pipeline.step("get-state", false, error.to_string());
            return pipeline.finish();
        }
    }

    // 2. Check package presence via `pm path`; install patched APK if missing.
    let installed = matches!(
        adb.shell_checked(serial, &["pm", "path", PACKAGE], STEP_TIMEOUT)
            .await,
        Ok(output) if output.contains("package:")
    );
    if installed {
        pipeline.step("install", true, format!("{PACKAGE} 已安装"));
    } else {
        install_apk(adb, serial, &mut pipeline).await;
    }

    // 3. Grant 4 runtime permissions (continue on per-permission failure).
    let mut failed_permissions = Vec::new();
    for permission in PERMISSIONS {
        if adb
            .shell_checked(serial, &["pm", "grant", PACKAGE, permission], STEP_TIMEOUT)
            .await
            .is_err()
        {
            failed_permissions.push(permission);
        }
    }
    if failed_permissions.is_empty() {
        pipeline.step(
            "pm grant ×4",
            true,
            "CAMERA/FINE/COARSE/ACTIVITY_RECOGNITION ok",
        );
    } else {
        pipeline.step(
            "pm grant ×4",
            false,
            format!("失败: {}", failed_permissions.join(", ")),
        );
    }

    // Load registry params early to decide whether `mock_location` appop is needed.
    let doc = load_doc_or_default(&state.registry);
    let params = find_entry(&doc, serial)
        .map(preset_params)
        .unwrap_or_default();

    // 4. mock_location appop: only `settings` mode (in-process GpsFeed) needs `allow`;
    //    `testprovider` injects via shell, so keep `default` to avoid exposing the app to AppOpsManager.
    let (op_name, op_val) = if params.mode == "settings" {
        ("appops mock_location allow", "allow")
    } else {
        ("appops mock_location clean", "default")
    };
    match adb
        .shell_checked(
            serial,
            &["appops", "set", PACKAGE, "android:mock_location", op_val],
            STEP_TIMEOUT,
        )
        .await
    {
        Ok(_) => pipeline.step(op_name, true, "ok"),
        Err(error) => pipeline.step(op_name, false, error.to_string()),
    }

    // 5. Enable master location toggle (vivo ROMs reset on WiFi reconnect; ignore missing `cmd location` on Huawei).
    match adb
        .shell_checked(
            serial,
            &["cmd", "location", "set-location-enabled", "true"],
            STEP_TIMEOUT,
        )
        .await
    {
        Ok(_) => pipeline.step("set-location-enabled", true, "ok"),
        Err(_) => pipeline.step(
            "set-location-enabled",
            true,
            "cmd location unavailable (吞错)",
        ),
    }

    // 5b. Device hygiene check: AMap's `setInstallHighDangerMockApp` enumerates known
    //     mock-GPS packages for risk telemetry. Report hits as warnings without failing onboarding.
    check_mock_apps(adb, serial, state, &mut pipeline).await;

    // 6. Apply device preset (registry params or defaults).
    match preset(adb, serial, &params).await {
        Ok(steps) => {
            let ok = steps.iter().all(|step| step.ok);
            let detail = if ok {
                format!("{} 步全部成功", steps.len())
            } else {
                steps
                    .iter()
                    .filter(|step| !step.ok)
                    .map(|step| format!("{}: {}", step.name, step.detail))
                    .collect::<Vec<_>>()
                    .join("; ")
            };
            pipeline.step("preset", ok, detail);
        }
        Err(error) => pipeline.step("preset", false, error.to_string()),
    }

    // 7. Push registered face image if configured; otherwise skip.
    push_registered_face(state, serial, &doc, &mut pipeline).await;

    // 8. Login verification — always a non-blocking manual step with `jrdiag` guidance.
    pipeline.manual_step(
        "登录检查",
        format!(
            "打开补丁版 app 确认已登录; 取证: adb -s {serial} shell settings put global jrdiag 1, \
             随后导出 {} 或 diag.txt",
            jr_guard::MODULE_LOG
        ),
        false,
    );

    // 9. Register device if missing (assigns `next_port`, `mode="auto"`, `cadence=131`).
    register_if_missing(state, serial, &mut pipeline);

    // 10. Connect session (treat existing session as success).
    let connected = if let Some(handle) = state.fleet.get(serial) {
        pipeline.step("connect", true, "会话已存在");
        Some(handle)
    } else {
        match state
            .fleet
            .connect(Target::Udid(serial.to_owned()), AndroidOptions::default())
            .await
        {
            Ok((key, handle)) => {
                pipeline.step("connect", true, format!("已连接: {key}"));
                Some(handle)
            }
            Err(error) => {
                pipeline.step("connect", false, error.to_string());
                None
            }
        }
    };

    // 11. Persist probed channel mode back to registry when `mode="auto"`, so later presets
    //     know whether to set `secure location_mode 3` (required for `settings` devices).
    if let Some(handle) = connected
        && let Some(mode) = handle
            .status()
            .diagnostics
            .and_then(|diagnostics| diagnostics.mode)
    {
        persist_probed_mode(state, serial, mode, &mut pipeline);
    }

    pipeline.finish()
}

/// Step 2: installs APK via `JOYRUNST_APK` (fallback `RUNST_APK`) if present, else emits a blocking manual step.
async fn install_apk(adb: &Adb, serial: &str, pipeline: &mut Pipeline) {
    let configured = std::env::var_os("JOYRUNST_APK")
        .or_else(|| std::env::var_os("RUNST_APK"))
        .map(PathBuf::from);
    let Some(apk) = configured.filter(|path| path.is_file()) else {
        let detail = if std::env::var_os("JOYRUNST_APK").is_some()
            || std::env::var_os("RUNST_APK").is_some()
        {
            "RUNST_APK 指向的 APK 不存在, 无法安装补丁包".to_owned()
        } else {
            "未安装补丁包: 设置 RUNST_APK 指向补丁 APK 后重试, 或手动安装".to_owned()
        };
        pipeline.manual_step("安装补丁包", detail, true);
        return;
    };
    let apk_arg = apk.to_string_lossy().into_owned();
    match adb
        .run(&["-s", serial, "install", "-r", &apk_arg], INSTALL_TIMEOUT)
        .await
    {
        Ok(output)
            if output.exit_code == 0 && output.text.to_ascii_lowercase().contains("success") =>
        {
            pipeline.step("install", true, output.text);
        }
        Ok(output) => pipeline.step("install", false, output.text),
        Err(error) => pipeline.step("install", false, error.to_string()),
    }
}

/// Step 7: pushes the registry `face` image if non-empty.
/// Resolves wireless `IP:port` serials to their hardware serial for registry lookup,
/// while still pushing over the active ADB transport `serial`.
async fn push_registered_face(
    state: &AppState,
    serial: &str,
    doc: &RegistryDoc,
    pipeline: &mut Pipeline,
) {
    let registry_serial = state
        .fleet
        .discovery()
        .registry_serial_of(serial)
        .unwrap_or_else(|| serial.to_owned());
    let face = find_entry(doc, &registry_serial)
        .or_else(|| find_entry(doc, serial))
        .map(|entry| entry.face.clone())
        .filter(|face| !face.is_empty());
    let Some(face) = face else {
        pipeline.step("face", true, "registry 未配置人脸, 跳过");
        return;
    };
    let path = std::path::Path::new(&face);
    if !path.is_file() {
        pipeline.step("face", false, format!("registry 人脸文件不存在: {face}"));
        return;
    }
    match push_face(&state.adb, serial, path).await {
        Ok(detail) => pipeline.step("face", true, detail),
        Err(error) => pipeline.step("face", false, error.to_string()),
    }
}

/// Step 11: persists the probed channel mode back to the registry when `mode == "auto"`.
fn persist_probed_mode(
    state: &AppState,
    serial: &str,
    mode: jr_engine::ChannelMode,
    pipeline: &mut Pipeline,
) {
    let mode_str = match mode {
        jr_engine::ChannelMode::TestProvider => "testprovider",
        jr_engine::ChannelMode::Settings => "settings",
    };
    let mut doc = load_doc_or_default(&state.registry);
    let Some((alias, entry)) = doc
        .entries
        .iter_mut()
        .find(|(_, entry)| matches_serial(entry, serial))
    else {
        return;
    };
    if entry.mode != "auto" {
        pipeline.step("mode", true, format!("registry mode={} (不变)", entry.mode));
        return;
    }
    entry.mode = mode_str.to_owned();
    let alias = alias.clone();
    match state.registry.save(&doc) {
        Ok(()) => pipeline.step(
            "mode",
            true,
            format!("registry[{alias}].mode -> {mode_str}"),
        ),
        Err(error) => pipeline.step("mode", false, format!("registry 回写失败: {error}")),
    }
}

/// Step 9: upserts an unregistered device or backfills WiFi on an existing entry.
fn register_if_missing(state: &AppState, serial: &str, pipeline: &mut Pipeline) {
    let mut doc = load_doc_or_default(&state.registry);
    // Resolve hardware serial for wireless `IP:port` sessions before matching;
    // backfill `wifi` on hit so face/guard lookups by udid succeed later.
    let physical = state
        .fleet
        .discovery()
        .registry_serial_of(serial)
        .unwrap_or_else(|| serial.to_owned());
    // Complete the mutable borrow for WiFi backfill before saving the full document.
    let mut backfill_wifi = false;
    let mut matched_alias: Option<String> = None;
    if let Some((alias, entry)) = doc
        .entries
        .iter_mut()
        .find(|(_, entry)| matches_serial(entry, &physical) || matches_serial(entry, serial))
    {
        if entry.wifi.is_empty() && serial.contains(':') {
            entry.wifi.clone_from(&serial.to_string());
            backfill_wifi = true;
        }
        matched_alias = Some(alias.clone());
    }
    if let Some(alias) = matched_alias {
        if backfill_wifi {
            let backfilled = state.registry.save(&doc).is_ok();
            let note = if backfilled {
                format!("已登记: {alias} (wifi={serial})")
            } else {
                format!("已登记: {alias} (wifi 回填失败)")
            };
            pipeline.step("registry", true, note);
        } else {
            pipeline.step("registry", true, format!("已登记: {alias}"));
        }
        return;
    }
    let alias = unique_alias(&doc, &physical);
    let port = doc.next_port();
    let entry = DeviceEntry {
        serial: physical.clone(),
        wifi: if serial.contains(':') && physical != serial {
            serial.to_string()
        } else {
            String::new()
        },
        port,
        mode: "auto".to_owned(),
        cadence: 131,
        speed_kmh: 13.33,
        face: String::new(),
        jrdevice: String::new(),
    };
    match doc
        .upsert(&alias, entry)
        .and_then(|()| state.registry.save(&doc))
    {
        Ok(()) => pipeline.step("registry", true, format!("已登记 {alias} (port={port})")),
        Err(error) => pipeline.step("registry", false, error.to_string()),
    }
}

/// Derives a valid registry alias (`^[a-z][a-z0-9_]*$`) from `serial`, suffixing on collision.
fn unique_alias(doc: &RegistryDoc, serial: &str) -> String {
    let slug: String = serial
        .chars()
        .map(|c| c.to_ascii_lowercase())
        .filter(|c| c.is_ascii_alphanumeric())
        .collect();
    let base = if slug.is_empty() {
        "dev_device".to_owned()
    } else {
        format!("dev_{slug}")
    };
    let mut candidate = base.clone();
    let mut suffix = 2;
    while doc.entries.iter().any(|(alias, _)| alias == &candidate) {
        candidate = format!("{base}_{suffix}");
        suffix += 1;
    }
    candidate
}

/// Maps [`DeviceState`] to a step detail label.
fn state_label(state: DeviceState) -> &'static str {
    match state {
        DeviceState::Device => "device",
        DeviceState::Offline => "offline",
        DeviceState::Unauthorized => "unauthorized",
        DeviceState::Missing => "missing",
    }
}

/// Known mock-GPS package names checked by AMap risk telemetry (`setInstallHighDangerMockApp`).
/// Additional packages can be appended via `<registry_dir>/mockapps.txt` (one per line, `#` comments).
const KNOWN_MOCK_APPS: [&str; 6] = [
    "com.incorporateapps.fakegps_fre",
    "com.incorporateapps.fakegps_route",
    "com.blogspot.newapphorizons.fakegps",
    "com.lexa.fakegps",
    "com.lexa.fakegpsdonate",
    "com.theappninjas.fakegpsjoystick",
];

/// Step 5b: scans `pm list packages -3` against known mock-GPS apps.
/// Always records `ok=true` (advisory only) with uninstall guidance on hits.
async fn check_mock_apps(adb: &Adb, serial: &str, state: &AppState, pipeline: &mut Pipeline) {
    let extra = mock_app_extra_list(state);
    let total = KNOWN_MOCK_APPS.len() + extra.len();
    let Ok(output) = adb
        .shell_checked(serial, &["pm", "list", "packages", "-3"], STEP_TIMEOUT)
        .await
    else {
        pipeline.step("设备卫生", true, "pm list packages 不可用, 跳过");
        return;
    };
    let candidates: Vec<String> = KNOWN_MOCK_APPS
        .iter()
        .map(|pkg| (*pkg).to_owned())
        .chain(extra)
        .collect();
    let hits: Vec<String> = candidates
        .iter()
        .filter(|pkg| output.contains(&format!("package:{pkg}")))
        .cloned()
        .collect();
    if hits.is_empty() {
        pipeline.step(
            "设备卫生",
            true,
            format!("无已知虚拟定位 app (比对 {total} 项)"),
        );
    } else {
        pipeline.step(
            "设备卫生",
            true,
            format!(
                "发现已知虚拟定位 app: {} — 高德 setInstallHighDangerMockApp 风控可见, 建议卸载",
                hits.join(", ")
            ),
        );
    }
}

/// Loads optional extra package names from `<registry_dir>/mockapps.txt` (`#` comments ignored).
fn mock_app_extra_list(state: &AppState) -> Vec<String> {
    let Some(dir) = state.registry.path().parent() else {
        return Vec::new();
    };
    let Ok(text) = std::fs::read_to_string(dir.join("mockapps.txt")) else {
        return Vec::new();
    };
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(str::to_owned)
        .collect()
}
