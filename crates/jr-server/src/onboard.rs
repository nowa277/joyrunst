//! `POST /api/fleet/onboard` — 新设备接入编排 (对照 `joyrun_new_device.sh`:
//! 装包 → 权限/appop → 预置 → 人脸 → 登记 → 连接)。
//!
//! 自动步骤失败不中断后续可诊断步骤; 需要人工介入的节点以 `manual` 列表返回
//! (步骤 ok=false, detail 给出取证/操作指引)。`done` 表示全部自动步骤成功
//! (人工节点不计入; 登录检查恒为人工节点)。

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

/// 直连 adb 步骤超时。
const STEP_TIMEOUT: Duration = Duration::from_secs(15);
/// 安装 APK 的单次超时 — 大包推送可能远超普通 shell 步骤。
const INSTALL_TIMEOUT: Duration = Duration::from_secs(120);
/// 需要 `pm grant` 的运行时权限 (joyrun_new_device.sh:48-51)。
const PERMISSIONS: [&str; 4] = [
    "android.permission.CAMERA",
    "android.permission.ACCESS_FINE_LOCATION",
    "android.permission.ACCESS_COARSE_LOCATION",
    "android.permission.ACTIVITY_RECOGNITION",
];

/// `POST /api/fleet/onboard` — `{serial}` → `{steps, done, manual}`。
pub(crate) async fn post_onboard(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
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

/// 单步结果 — 与 preset/guard 的步骤表同形。
#[derive(Debug, Serialize)]
struct StepDto {
    step: String,
    ok: bool,
    detail: String,
}

/// 接入结果。
#[derive(Debug, Serialize)]
struct OnboardOutcome {
    steps: Vec<StepDto>,
    /// 全部自动步骤成功 (人工节点不计入)。
    done: bool,
    /// 待人工处理的节点名。
    manual: Vec<String>,
}

/// 流水线累加器。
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

    /// 人工节点: step 恒 ok=false; `blocking` 表示自动流程无法继续 (计入失败)。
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

/// 编排主流程 (单次运行, 不持有共享锁)。
async fn run(state: &AppState, serial: &str) -> OnboardOutcome {
    let mut pipeline = Pipeline::new();
    let adb = &state.adb;

    // ① get-state — 未授权/离线时提前结束并给出人工节点。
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

    // ② pm path 检查 / 安装补丁包。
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

    // ③ pm grant ×4 (单条失败不中断其余权限)。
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

    // 提前读取登记表参数 (决定 mock_location 是否需要给 app 开放)。
    let doc = load_doc_or_default(&state.registry);
    let params = find_entry(&doc, serial)
        .map(preset_params)
        .unwrap_or_default();

    // ④ mock location appop: 仅 settings (进程内 GpsFeed) 需要给 app 开放;
    //    testprovider 走 shell 注入, 保持 default 避免 AppOpsManager 暴露目标 app。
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

    // ⑤ 定位总开关 (vivo 类 ROM WiFi 重连会重置; 华为 cmd location 被裁剪 → 吞错)。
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

    // ⑤b 设备卫生检查 (v10 防检测): 高德 `setInstallHighDangerMockApp` 会枚举设备上
    //    已装的已知虚拟定位 app 并写进质量报告交给 app 风控 (看雪 thread-293280)。
    //    命中只警示不阻塞 (用户可能有保留理由)。
    check_mock_apps(adb, serial, state, &mut pipeline).await;

    // ⑥ 设备预置 (registry 参数或未登记默认)。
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

    // ⑦ registry 配置了人脸 → 推送; 未配置跳过。
    push_registered_face(state, serial, &doc, &mut pipeline).await;

    // ⑧ 登录检查 — 人工节点 (jrdiag 取证指引)。
    pipeline.manual_step(
        "登录检查",
        format!(
            "打开补丁版 app 确认已登录; 取证: adb -s {serial} shell settings put global jrdiag 1, \
             随后导出 {} 或 diag.txt",
            jr_guard::MODULE_LOG
        ),
        false,
    );

    // ⑨ 未登记 → upsert (port=next_port, mode auto, cadence 131)。
    register_if_missing(state, serial, &mut pipeline);

    // ⑩ 连接 (已有会话视为成功)。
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

    // ⑪ 探测结果回写 registry: mode="auto" 时固化为实际注通道 (testprovider/settings)。
    // 后续预置据此决定是否补 `secure location_mode 3` (settings 机型必需, pitfalls #1)。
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

/// ② 未安装: `RUNST_APK` 存在则 `install -r`, 否则人工节点 (ok=false)。
async fn install_apk(adb: &Adb, serial: &str, pipeline: &mut Pipeline) {
    let configured = std::env::var_os("RUNST_APK").map(PathBuf::from);
    let Some(apk) = configured.filter(|path| path.is_file()) else {
        let detail = if std::env::var_os("RUNST_APK").is_some() {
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

/// ⑦ registry `face` 非空 → `jr_preset::push_face`。
/// 登记行按物理序列号建键; 无线会话传入的 serial 可能是 IP:port —
/// 先经发现层解析物理序列号再查找 (push 仍用原 serial, 即当前可用传输)。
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

/// ⑨ 未登记设备 upsert; 已登记只报告 alias。
/// ⑪ 探测结果回写: registry 条目 mode=="auto" 时固化为实际通道。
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

fn register_if_missing(state: &AppState, serial: &str, pipeline: &mut Pipeline) {
    let mut doc = load_doc_or_default(&state.registry);
    // 无线会话的 serial 可能是 IP:port — 先解析物理序列号再匹配;
    // 匹配到已登记行时回填 wifi (否则人脸/守卫按 udid 永远找不到该行)。
    let physical = state
        .fleet
        .discovery()
        .registry_serial_of(serial)
        .unwrap_or_else(|| serial.to_owned());
    // 先在可变借用了结 wifi 回填, 再落盘 (借用随后结束, save 需要整份 doc)。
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

/// 从 serial 派生合法 alias (`^[a-z][a-z0-9_]*$`), 冲突时追加序号。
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

/// [`DeviceState`] → 步骤 detail 文本。
fn state_label(state: DeviceState) -> &'static str {
    match state {
        DeviceState::Device => "device",
        DeviceState::Offline => "offline",
        DeviceState::Unauthorized => "unauthorized",
        DeviceState::Missing => "missing",
    }
}

/// 已知虚拟定位 app 包名 (高德风控枚举对象, 看雪 thread-293280)。
/// 各包名均为公开应用市场可查的主流假定位 app; 名单可用
/// `<registry 目录>/mockapps.txt` 追加 (一行一个包名, `#` 注释)。
const KNOWN_MOCK_APPS: [&str; 6] = [
    "com.incorporateapps.fakegps_fre",
    "com.incorporateapps.fakegps_route",
    "com.blogspot.newapphorizons.fakegps",
    "com.lexa.fakegps",
    "com.lexa.fakegpsdonate",
    "com.theappninjas.fakegpsjoystick",
];

/// ⑤b 设备卫生: `pm list packages -3` 比对已知虚拟定位 app。
/// 命中恒 ok=true (不计入失败), detail 带卸载建议。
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

/// 用户自定义补充名单: `<registry 目录>/mockapps.txt`, 一行一个包名, `#` 注释。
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
