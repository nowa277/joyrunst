//! M2 多设备 fleet API (`/api/fleet/*`) 与设备登记表 (`/api/registry`)。
//!
//! 语义基准: `reference/webui/main.py` (prepare/face/step-cadence/registry) 与
//! `docs/background/protocol.md` §5。所有会话动作经 [`jr_engine::Fleet`] 定位到
//! 对应 [`jr_engine::Handle`], 响应沿用 M1 [`crate::dto::StatusDto`] 形态。

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    body::Bytes,
    extract::{Path as UrlPath, State},
    response::{IntoResponse, Response},
};
use base64::Engine as _;
use jr_adb::Adb;
use jr_core::{Settings, parse_gpx};
use jr_engine::{AndroidOptions, Command, Fleet, Handle};
use jr_guard::{GuardHandle, GuardReport};
use jr_preset::{PresetParams, push_face};
use jr_registry::{DeviceEntry, Registry, RegistryDoc};
use serde_json::{Map, Value, json};

use crate::{
    Action, AppState, DEFAULT_NAME, NAME_MAX_CHARS,
    dto::{DeviceDto, ImportDto, StatusDto},
    finish,
    guard::{ApiError, json_ok, parse_object},
    object_parse_error, optional_name, parse_route_points, position_point,
};

/// 人脸源图下限 — webui main.py:118 (`1000 < len(raw)`).
const FACE_MIN_BYTES: usize = 1_000;
/// 人脸源图上限 — webui main.py:118 (`len(raw) < 20_000_000`).
const FACE_MAX_BYTES: usize = 20_000_000;
/// 人脸文件名 stem 最大长度 — main.py:20 `^[A-Za-z0-9._-]{1,64}$`。
const FACE_STEM_MAX: usize = 64;
/// 守卫默认轮询间隔 — face_watch.py `--interval 1.5`。
const GUARD_INTERVAL: Duration = Duration::from_millis(1_500);
/// 直连 adb 步骤超时 (与 jr-adb 统一子命令超时一致)。
const STEP_TIMEOUT: Duration = Duration::from_secs(15);

/// `GET /api/fleet` — active + 会话快照 + RS 发现映射 + 登记表 + 守卫快照。
pub(crate) async fn get_fleet(State(state): State<Arc<AppState>>) -> Response {
    let mut sessions = state.fleet.sessions();
    // HashMap 会话序不稳定 — 响应按 key 排序, 便于 GUI/脚本比对。
    sessions.sort_by(|left, right| left.key.cmp(&right.key));
    let sessions: Vec<Value> = sessions
        .into_iter()
        .map(|session| {
            json!({
                "key": session.key,
                "status": StatusDto::new(session.status),
            })
        })
        .collect();
    let discovered: Vec<Value> = {
        let discovery = state.fleet.discovery();
        discovery
            .devices()
            .iter()
            .map(|info| {
                // 暴露登记表视角的物理序列号 (getprop → mDNS 反查),
                // 前端据此把 IP/mDNS/USB 条目合并成同一台设备。
                let serial = discovery.registry_serial_of(&info.serial);
                serde_json::to_value(DeviceDto::new(info).with_serial(serial))
                    .unwrap_or(Value::Null)
            })
            .collect()
    };
    let wifi: Vec<serde_json::Value> = state
        .fleet
        .discovery()
        .wifi_services()
        .iter()
        .map(|service| serde_json::to_value(service).unwrap_or(Value::Null))
        .collect();
    let registry = registry_entries(&load_doc_or_default(&state.registry));
    let guards: BTreeMap<String, GuardReport> = {
        let guards = state.guards.lock().expect("guards lock poisoned");
        guards
            .iter()
            .map(|(key, guard)| (key.clone(), guard.report()))
            .collect()
    };
    json_ok(&json!({
        "active": state.fleet.active_key(),
        "sessions": sessions,
        "discovered": discovered,
        "wifi": wifi,
        "registry": registry,
        "guards": guards,
    }))
}

/// `POST /api/fleet/pair {address, code}` — 无线调试配对 (Android 11+ mDNS)。
/// 成功后前端对 `_adb-tls-connect` 服务调用 `/api/fleet/connect {address}`。
pub(crate) async fn post_fleet_pair(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    let address = data
        .get("address")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let code = data
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if address.is_empty() {
        return ApiError::bad_request("address required").into_response();
    }
    match state.adb.pair(address, code).await {
        Ok(detail) => json_ok(&json!({"ok": true, "detail": detail})),
        Err(error) => ApiError::bad_request(error.to_string()).into_response(),
    }
}

/// `POST /api/fleet/connect` — 新会话; 重复 key/物理设备冲突 → 400。
pub(crate) async fn post_fleet_connect(
    State(state): State<Arc<AppState>>,
    body: Bytes,
) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    if data.get("platform").and_then(Value::as_str) != Some("android") {
        return ApiError::bad_request("Platform must be ios or android").into_response();
    }
    let options =
        match AndroidOptions::parse(data.get("android_options").filter(|value| !value.is_null())) {
            Ok(options) => options,
            Err(error) => return ApiError::bad_request(error.to_string()).into_response(),
        };
    let target = crate::connect_target(&data);
    match state.fleet.connect(target, options).await {
        Ok((key, handle)) => json_ok(&json!({
            "key": key,
            "status": StatusDto::new(handle.status()),
        })),
        Err(error) => ApiError::bad_request(error.to_string()).into_response(),
    }
}

/// `POST /api/fleet/{key}/disconnect` — 幂等移除会话 (并停掉该 key 的守卫)。
pub(crate) async fn post_fleet_disconnect(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
) -> Response {
    if let Some(guard) = state
        .guards
        .lock()
        .expect("guards lock poisoned")
        .remove(&key)
    {
        guard.stop();
    }
    state.fleet.set_guard(&key, false);
    match state.fleet.disconnect(&key).await {
        Ok(()) => json_ok(&json!({ "ok": true })),
        Err(error) => ApiError::bad_request(error.to_string()).into_response(),
    }
}

/// `POST /api/fleet/{key}/start`
pub(crate) async fn post_fleet_start(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> Response {
    fleet_action(&state, &key, &body, Action::Start).await
}

/// `POST /api/fleet/{key}/pause`
pub(crate) async fn post_fleet_pause(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> Response {
    fleet_action(&state, &key, &body, Action::Pause).await
}

/// `POST /api/fleet/{key}/stop`
pub(crate) async fn post_fleet_stop(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> Response {
    fleet_action(&state, &key, &body, Action::Stop).await
}

/// 会话动作: 解析 body → 定位会话 → 状态机裁决 → status DTO。
async fn fleet_action(state: &AppState, key: &str, body: &Bytes, action: Action) -> Response {
    if let Some(response) = object_parse_error(body) {
        return response;
    }
    let Some(handle) = state.fleet.get(key) else {
        return session_not_found(key);
    };
    finish(&handle, action.dispatch(&handle).await)
}

/// `POST /api/fleet/{key}/position`
pub(crate) async fn post_fleet_position(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    let point = match position_point(&data) {
        Ok(point) => point,
        Err(error) => return error.into_response(),
    };
    let Some(handle) = state.fleet.get(&key) else {
        return session_not_found(&key);
    };
    finish(
        &handle,
        handle
            .call(|reply| Command::Position { point, reply })
            .await,
    )
}

/// `POST /api/fleet/{key}/import` — GPX 解析 (不触碰状态机), 返回路线点。
pub(crate) async fn post_fleet_import(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> Response {
    let Some(_handle) = state.fleet.get(&key) else {
        return session_not_found(&key);
    };
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    let Some(text) = data.get("gpx").and_then(Value::as_str) else {
        return ApiError::bad_request("GPX exceeds 2 MB").into_response();
    };
    let points = match parse_gpx(text) {
        Ok(points) => points,
        Err(error) => return ApiError::bad_request(error.to_string()).into_response(),
    };
    let name: String = data
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_NAME)
        .chars()
        .take(NAME_MAX_CHARS)
        .collect();
    json_ok(&ImportDto::new(points, name))
}

/// `POST /api/fleet/{key}/route` — 替换该会话路线。
pub(crate) async fn post_fleet_route(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    let points = match parse_route_points(data.get("points")) {
        Ok(points) => points,
        Err(message) => return ApiError::bad_request(message).into_response(),
    };
    let Some(handle) = state.fleet.get(&key) else {
        return session_not_found(&key);
    };
    let name = optional_name(&data);
    finish(
        &handle,
        handle
            .call(|reply| Command::Route {
                points,
                name,
                reply,
            })
            .await,
    )
}

/// `POST /api/fleet/{key}/face` — main.py:95-136 等价:
/// 文件名/大小校验 → 落盘 `face_dir` → magick 裁图 + push (`jr_preset::push_face`)。
pub(crate) async fn post_fleet_face(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> Response {
    let Some(handle) = state.fleet.get(&key) else {
        return session_not_found(&key);
    };
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    let filename = data
        .get("filename")
        .and_then(Value::as_str)
        .unwrap_or("upload.png");
    let (stem, ext) = match face_name(filename) {
        Ok(parts) => parts,
        Err(message) => return ApiError::bad_request(message).into_response(),
    };
    let encoded = data.get("data_b64").and_then(Value::as_str).unwrap_or("");
    let compact: String = encoded
        .chars()
        .filter(|c| !c.is_ascii_whitespace())
        .collect();
    let raw = match base64::engine::general_purpose::STANDARD.decode(compact) {
        Ok(raw) => raw,
        Err(_) => return ApiError::bad_request("Invalid base64 image data").into_response(),
    };
    if raw.len() <= FACE_MIN_BYTES || raw.len() >= FACE_MAX_BYTES {
        return ApiError::bad_request("图片大小须在 1KB~20MB").into_response();
    }
    let face_path = match save_face(&state.face_dir, &stem, &ext, &raw) {
        Ok(path) => path,
        Err(error) => {
            return ApiError::bad_request(format!("无法写入人脸图: {error}")).into_response();
        }
    };
    // 先确认 ImageMagick 可用再调用 push_face (缺失时给可比对的错误文本);
    // jr-preset 内部仍会独立解析同一配置链。
    if find_magick().is_none() {
        return ApiError::bad_request(
            "未找到 magick (ImageMagick), 设置 RUNST_MAGICK 或安装 magick 后重试",
        )
        .into_response();
    }
    let serial = handle.status().udid.unwrap_or(key.clone());
    match push_face(&state.adb, &serial, &face_path).await {
        Ok(detail) => {
            // WebUI main.py:134: 推送成功后登记表 face 指向落盘源图。
            // 无线会话 udid 是 IP:port — 用发现层解析出的物理序列号匹配登记行
            // (行不存在则新建, 否则守卫/下次接入找不到人脸)。
            let physical = physical_serial(&state, &serial);
            let face_text = face_path.display().to_string();
            let alias = upsert_registry_face(&state, &physical, &serial, &face_text);
            let mut body = json!({
                "ok": true,
                "detail": detail,
                "face": face_text,
                // 登记表是否成功关联 (false = 物理序列号未解析, 仅本次推送生效)
                "registry_linked": alias.is_some(),
            });
            if let Some(alias) = alias {
                body["alias"] = Value::String(alias);
            }
            json_ok(&body)
        }
        Err(error) => ApiError::bad_request(error.to_string()).into_response(),
    }
}

/// 登记表用的物理序列号 (getprop → mDNS 反查; 都失败回落 udid)。
fn physical_serial(state: &AppState, udid: &str) -> String {
    state
        .fleet
        .discovery()
        .registry_serial_of(udid)
        .unwrap_or_else(|| udid.to_owned())
}

/// 人脸登记: 匹配到行就更新; 匹配不到且能确定物理序列号 (USB 或已解析)
/// 则新建行, wifi 指向当前 IP:port。解析失败 (物理序列号仍是 IP) 时不建
/// 垃圾行, 返回 None。返回 alias。
fn upsert_registry_face(
    state: &AppState,
    physical: &str,
    udid: &str,
    face: &str,
) -> Option<String> {
    if let Some(alias) = update_registry_entry(state, physical, |entry| {
        entry.face.clone_from(&face.to_string());
        if entry.wifi.is_empty() && udid.contains(':') {
            entry.wifi.clone_from(&udid.to_string());
        }
    }) {
        return Some(alias);
    }
    let resolvable = physical != udid || !udid.contains(':');
    if !resolvable {
        return None;
    }
    // 无匹配行 → upsert 新行 (alias 由物理序列号派生)。
    let mut doc = load_doc_or_default(&state.registry);
    let alias = format!("dev_{}", physical.to_lowercase());
    let entry = DeviceEntry {
        serial: physical.to_string(),
        wifi: if udid.contains(':') {
            udid.to_string()
        } else {
            String::new()
        },
        port: 0,
        mode: "auto".to_owned(),
        cadence: 131,
        speed_kmh: 13.33,
        face: face.to_string(),
        jrdevice: String::new(),
    };
    if doc.upsert(&alias, entry).is_err() {
        return None;
    }
    if state.registry.save(&doc).is_err() {
        tracing::warn!(alias = %alias, "registry 人脸新行保存失败");
        return None;
    }
    Some(alias)
}

/// `POST /api/fleet/{key}/step-cadence` — `{cadence 80..220}` 写
/// `jrstep_cadence` + `jrstep_on=1` (main.py:139-169 的 adb 部分)。
pub(crate) async fn post_fleet_step_cadence(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> Response {
    let Some(handle) = state.fleet.get(&key) else {
        return session_not_found(&key);
    };
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    let cadence = data.get("cadence").and_then(loose_u64);
    let Some(cadence) = cadence.filter(|value| (80..=220).contains(value)) else {
        return ApiError::bad_request("cadence 须在 80~220 步/分").into_response();
    };
    let serial = handle.status().udid.unwrap_or(key);
    let cadence_text = cadence.to_string();
    let write = state
        .adb
        .shell_checked(
            &serial,
            &["settings", "put", "global", "jrstep_cadence", &cadence_text],
            STEP_TIMEOUT,
        )
        .await;
    if let Err(error) = write {
        return ApiError::bad_request(error.to_string()).into_response();
    }
    if let Err(error) = state
        .adb
        .shell_checked(
            &serial,
            &["settings", "put", "global", "jrstep_on", "1"],
            STEP_TIMEOUT,
        )
        .await
    {
        return ApiError::bad_request(error.to_string()).into_response();
    }
    // WebUI main.py:165: 写入成功后同步登记表 cadence。
    let alias = update_registry_entry(&state, &serial, |entry| {
        entry.cadence = u32::try_from(cadence).unwrap_or(entry.cadence);
    });
    let mut detail = format!("jrstep_cadence={cadence}, jrstep_on=1 已写入 ({serial})");
    if let Some(alias) = &alias {
        detail.push_str(&format!(", devices.json[{alias}].cadence 已同步"));
    }
    json_ok(&json!({
        "ok": true,
        "detail": detail,
        "cadence": cadence,
    }))
}

/// `POST /api/fleet/{key}/settings` — 指定会话应用 7 字段整包 (RS `/api/settings`
/// 语义), 成功返回该会话 status DTO (与其它 per-key 动作一致)。
pub(crate) async fn post_fleet_settings(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    let settings = match Settings::parse(&Value::Object(data)) {
        Ok(settings) => settings,
        Err(error) => return ApiError::bad_request(error.to_string()).into_response(),
    };
    let Some(handle) = state.fleet.get(&key) else {
        return session_not_found(&key);
    };
    finish(
        &handle,
        handle
            .call(|reply| Command::Settings { settings, reply })
            .await,
    )
}

/// `POST /api/fleet/{key}/guard-start` — 启动人脸验证弹窗守卫。
pub(crate) async fn post_fleet_guard_start(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
) -> Response {
    let Some(handle) = state.fleet.get(&key) else {
        return session_not_found(&key);
    };
    let serial = handle.status().udid.unwrap_or_else(|| key.clone());
    let guard = jr_guard::spawn(Arc::clone(&state.adb), serial, GUARD_INTERVAL);
    let report = guard.report();
    let replaced = {
        let mut guards = state.guards.lock().expect("guards lock poisoned");
        guards.insert(key.clone(), guard)
    };
    if let Some(replaced) = replaced {
        replaced.stop();
    }
    state.fleet.set_guard(&key, true);
    json_ok(&json!({ "ok": true, "report": report }))
}

/// `POST /api/fleet/{key}/guard-stop` — 停止并移除守卫 (幂等)。
pub(crate) async fn post_fleet_guard_stop(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
) -> Response {
    if let Some(guard) = state
        .guards
        .lock()
        .expect("guards lock poisoned")
        .remove(&key)
    {
        guard.stop();
    }
    state.fleet.set_guard(&key, false);
    json_ok(&json!({ "ok": true }))
}

/// `POST /api/fleet/prepare` — main.py:172-218:
/// 播放冲突检查 (409) → registry 参数或未登记默认 → `jr_preset::preset`。
pub(crate) async fn post_prepare(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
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
    if let Some(message) = state.fleet.playing_conflict(serial) {
        return ApiError::conflict(message).into_response();
    }
    let doc = load_doc_or_default(&state.registry);
    let params = find_entry(&doc, serial)
        .map(preset_params)
        .unwrap_or_default();
    match jr_preset::preset(&state.adb, serial, &params).await {
        Ok(steps) => json_ok(&json!({ "steps": steps })),
        Err(error) => ApiError::bad_request(error.to_string()).into_response(),
    }
}

/// `GET /api/registry` — main.py:297-299 形态 `{"devices": {alias: entry}}`。
pub(crate) async fn get_registry(State(state): State<Arc<AppState>>) -> Response {
    match state.registry.load() {
        Ok(doc) => json_ok(&json!({ "devices": registry_object(&doc) })),
        Err(jr_registry::RegistryError::Io(error))
            if error.kind() == std::io::ErrorKind::NotFound =>
        {
            json_ok(&json!({ "devices": {} }))
        }
        Err(error) => ApiError::bad_request(error.to_string()).into_response(),
    }
}

/// `POST /api/registry` — 整表保存 (jr-registry 自动备份), 校验失败 → 400。
pub(crate) async fn post_registry(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    // 兼容 webui `{devices: {...}}` 与裸 `{alias: entry}` 两种整表形态。
    let devices = match data.get("devices") {
        Some(Value::Object(devices)) => devices.clone(),
        _ => data,
    };
    let mut doc = RegistryDoc::default();
    for (alias, raw) in devices {
        if alias.starts_with('_') {
            doc.meta.push((alias, raw));
            continue;
        }
        match serde_json::from_value::<DeviceEntry>(raw) {
            Ok(entry) => doc.entries.push((alias, entry)),
            Err(error) => {
                return ApiError::bad_request(format!("[{alias}] {error}")).into_response();
            }
        }
    }
    match state.registry.save(&doc) {
        Ok(()) => json_ok(&json!({
            "ok": true,
            "devices": registry_object(&doc),
        })),
        Err(error) => ApiError::bad_request(error.to_string()).into_response(),
    }
}

/// 会话 key 不存在时的统一 400。
pub(crate) fn session_not_found(key: &str) -> Response {
    ApiError::bad_request(format!("no such session: {key}")).into_response()
}

/// registry 整表 → `{alias: entry}` JSON 对象 (排除 `_` 元数据键)。
fn registry_object(doc: &RegistryDoc) -> Map<String, Value> {
    let mut object = Map::new();
    for (alias, entry) in &doc.entries {
        object.insert(
            alias.clone(),
            serde_json::to_value(entry).unwrap_or(Value::Null),
        );
    }
    object
}

/// `/api/fleet` 的 registry 列表形态: `{alias, ...entry}`。
fn registry_entries(doc: &RegistryDoc) -> Vec<Value> {
    doc.entries
        .iter()
        .map(|(alias, entry)| {
            let mut value = serde_json::to_value(entry).unwrap_or(Value::Null);
            if let Value::Object(object) = &mut value {
                object.insert("alias".to_owned(), Value::String(alias.clone()));
            }
            value
        })
        .collect()
}

/// 读登记表; 文件缺失/损坏时不阻断 fleet 聚合 (warn 后按空表)。
pub(crate) fn load_doc_or_default(registry: &Registry) -> RegistryDoc {
    match registry.load() {
        Ok(doc) => doc,
        Err(error) => {
            tracing::warn!(error = %error, "devices.json 读取失败, 按空表处理");
            RegistryDoc::default()
        }
    }
}

/// 按 serial (或 wifi 主机前缀) 匹配登记条目 — main.py:196-200 语义。
pub(crate) fn find_entry<'a>(doc: &'a RegistryDoc, serial: &str) -> Option<&'a DeviceEntry> {
    doc.entries
        .iter()
        .map(|(_, entry)| entry)
        .find(|entry| matches_serial(entry, serial))
}

/// 更新 matched 登记条目并保存 — WebUI main.py:134/165 的 registry 同步语义。
/// 返回 alias; 未登记或保存失败返回 `None` (best-effort, 调用方不因此失败)。
pub(crate) fn update_registry_entry(
    state: &AppState,
    serial: &str,
    update: impl FnOnce(&mut DeviceEntry),
) -> Option<String> {
    let mut doc = load_doc_or_default(&state.registry);
    let (alias, entry) = doc
        .entries
        .iter_mut()
        .find(|(_, entry)| matches_serial(entry, serial))?;
    update(entry);
    let alias = alias.clone();
    if let Err(error) = state.registry.save(&doc) {
        tracing::warn!(alias = %alias, error = %error, "registry 同步失败");
        return None;
    }
    Some(alias)
}

/// serial 与条目匹配: USB serial 相等, 或输入是 `wifi主机:port` 且主机与登记一致。
pub(crate) fn matches_serial(entry: &DeviceEntry, serial: &str) -> bool {
    if entry.serial == serial {
        return true;
    }
    if entry.wifi.is_empty() {
        return false;
    }
    let host = entry
        .wifi
        .split_once(':')
        .map_or(entry.wifi.as_str(), |(host, _)| host);
    serial
        .strip_prefix(host)
        .is_some_and(|rest| rest.starts_with(':'))
}

/// registry 条目 → preset 参数 (未登记设备用 [`PresetParams::default`])。
pub(crate) fn preset_params(entry: &DeviceEntry) -> PresetParams {
    PresetParams {
        mode: entry.mode.clone(),
        cadence: entry.cadence,
        jrdevice: entry.jrdevice.clone(),
    }
}

/// main.py:112-117 的文件名校验: `stem` 为 1..=64 位 ASCII `[A-Za-z0-9._-]`,
/// 扩展名 ∈ png/jpg/jpeg (大小写不敏感, 缺失回落 png)。
fn face_name(name: &str) -> Result<(String, String), &'static str> {
    let (raw_stem, raw_ext) = match name.rsplit_once('.') {
        Some((stem, ext)) => (stem, ext),
        None => (name, ""),
    };
    let stem = if raw_stem.is_empty() { name } else { raw_stem };
    let ext = if raw_ext.is_empty() { "png" } else { raw_ext }.to_ascii_lowercase();
    let valid_stem = (1..=FACE_STEM_MAX).contains(&stem.len())
        && stem
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    if !valid_stem || !matches!(ext.as_str(), "png" | "jpg" | "jpeg") {
        return Err("文件名须为 ASCII snake_case, 后缀 png/jpg");
    }
    Ok((stem.to_owned(), ext))
}

/// 人脸源图落盘 — `<face_dir>/<stem>_ui_<unix 秒>.<ext>`, 重名追加序号。
fn save_face(dir: &Path, stem: &str, ext: &str, bytes: &[u8]) -> std::io::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs());
    let base = format!("{stem}_ui_{stamp}");
    let mut path = dir.join(format!("{base}.{ext}"));
    let mut suffix = 1;
    while path.exists() {
        path = dir.join(format!("{base}_{suffix}.{ext}"));
        suffix += 1;
    }
    std::fs::write(&path, bytes)?;
    Ok(path)
}

/// 数值或数字字符串 — 对齐 main.py `int(payload.get("cadence") or 0)`。
fn loose_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse().ok())
}

/// 解析 ImageMagick 可执行: `RUNST_MAGICK` (存在才用) → PATH `magick` → `/usr/bin/magick`。
fn find_magick() -> Option<PathBuf> {
    if let Some(configured) = std::env::var_os("RUNST_MAGICK") {
        let path = PathBuf::from(configured);
        if path.is_file() {
            return Some(path);
        }
    }
    find_in_path("magick").or_else(|| {
        let fallback = PathBuf::from("/usr/bin/magick");
        fallback.is_file().then_some(fallback)
    })
}

/// PATH 中查找可执行文件 (仅做存在性判断 — 与 jr-preset 的配置链一致)。
fn find_in_path(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// 运行时不可达的编译期断言: 守卫句柄必须可跨 handler 共享。
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Arc<Mutex<HashMap<String, GuardHandle>>>>();
    assert_send_sync::<Arc<Fleet>>();
    assert_send_sync::<Arc<Adb>>();
    assert_send_sync::<Handle>();
};
