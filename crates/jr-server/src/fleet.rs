//! Multi-device fleet API (`/api/fleet/*`) and device registry (`/api/registry`).
//!
//! Behavioral baseline: `reference/webui/main.py` (prepare/face/step-cadence/registry)
//! and `docs/background/protocol.md` §5. Per-session actions route through
//! [`jr_engine::Fleet`] to the target [`jr_engine::Handle`] and reuse [`StatusDto`].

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

/// Minimum decoded face image size in bytes (`main.py:118`).
const FACE_MIN_BYTES: usize = 1_000;
/// Maximum decoded face image size in bytes (`main.py:118`).
const FACE_MAX_BYTES: usize = 20_000_000;
/// Maximum face filename stem length (`^[A-Za-z0-9._-]{1,64}$`).
const FACE_STEM_MAX: usize = 64;
/// Default face-guard polling interval (`--interval 1.5`).
const GUARD_INTERVAL: Duration = Duration::from_millis(1_500);
/// Direct ADB command timeout (matches `jr-adb` subcommand timeout).
const STEP_TIMEOUT: Duration = Duration::from_secs(15);

/// `GET /api/fleet` — active key, sorted sessions, discovered devices, WiFi mDNS, registry, and guards.
pub(crate) async fn get_fleet(State(state): State<Arc<AppState>>) -> Response {
    let mut sessions = state.fleet.sessions();
    // Stabilize HashMap iteration order by sorting sessions on key for deterministic output.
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
                // Expose registry-level hardware serial (getprop -> mDNS reverse lookup)
                // so the frontend can merge IP/mDNS/USB entries for the same device.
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
    let adb_available = state.adb.is_available();
    let adb_message = (!adb_available).then_some(
        "ADB not found. Reinstall with the complete Windows installer, or install Android Platform-Tools and restart.",
    );
    json_ok(&json!({
        "active": state.fleet.active_key(),
        "adb": {
            "available": adb_available,
            "message": adb_message,
        },
        "sessions": sessions,
        "discovered": discovered,
        "wifi": wifi,
        "registry": registry,
        "guards": guards,
    }))
}

/// `POST /api/fleet/pair {address, code}` — Android 11+ wireless debugging pairing.
/// On success, the caller connects via `/api/fleet/connect {address}` on `_adb-tls-connect`.
pub(crate) async fn post_fleet_pair(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    if let Err(error) = crate::require_adb(&state) {
        return error.into_response();
    }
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

/// `POST /api/fleet/connect` — opens a session; duplicate key or physical device returns 400.
pub(crate) async fn post_fleet_connect(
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

/// `POST /api/fleet/{key}/disconnect` — idempotently tears down the session and its face guard.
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

/// Per-session action helper: validate JSON object -> lookup handle -> dispatch -> StatusDto.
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

/// `POST /api/fleet/{key}/import` — parses GPX without mutating session state and returns points.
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

/// `POST /api/fleet/{key}/route` — replaces the session's active route.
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

/// `POST /api/fleet/{key}/face` — validates filename/size, persists source image under
/// `face_dir`, then crops and pushes via ImageMagick (`jr_preset::push_face`).
pub(crate) async fn post_fleet_face(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> Response {
    if let Err(error) = crate::require_adb(&state) {
        return error.into_response();
    }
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
    // Pre-check ImageMagick availability to surface a predictable error before invoking
    // push_face (which resolves the same binary lookup chain internally).
    if find_magick().is_none() {
        return ApiError::bad_request(
            "未找到 magick (ImageMagick), 设置 RUNST_MAGICK 或安装 magick 后重试",
        )
        .into_response();
    }
    let serial = handle.status().udid.unwrap_or(key.clone());
    match push_face(&state.adb, &serial, &face_path).await {
        Ok(detail) => {
            // Sync registry `face` to the persisted source path after a successful push.
            // Resolve hardware serial for wireless `IP:port` sessions so existing rows match
            // (or upsert a new row so guards and future runs can locate the face image).
            let physical = physical_serial(&state, &serial);
            let face_text = face_path.display().to_string();
            let alias = upsert_registry_face(&state, &physical, &serial, &face_text);
            let mut body = json!({
                "ok": true,
                "detail": detail,
                "face": face_text,
                // Whether the push was linked to a registry row (false if hardware serial was unresolved).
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

/// Resolves hardware serial for registry lookup (getprop -> mDNS; falls back to `udid`).
fn physical_serial(state: &AppState, udid: &str) -> String {
    state
        .fleet
        .discovery()
        .registry_serial_of(udid)
        .unwrap_or_else(|| udid.to_owned())
}

/// Updates the matching registry entry's `face` path, or inserts a new entry when
/// a real hardware serial is known (USB or resolved). Skips inserting a junk IP-only
/// entry if resolution failed and returns `None`; otherwise returns the entry alias.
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
    // No matching row -> upsert a new entry with an alias derived from the hardware serial.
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

/// `POST /api/fleet/{key}/step-cadence` — validates `cadence` in `80..=220`, writes
/// `jrstep_cadence` and `jrstep_on=1` via ADB, and syncs the registry entry.
pub(crate) async fn post_fleet_step_cadence(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
    body: Bytes,
) -> Response {
    if let Err(error) = crate::require_adb(&state) {
        return error.into_response();
    }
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
    // Best-effort sync of registry cadence after device settings update.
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

/// `POST /api/fleet/{key}/settings` — applies the full 7-field settings payload to a
/// specific session (same semantics as `/api/settings`) and returns its `StatusDto`.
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

/// `POST /api/fleet/{key}/guard-start` — starts (or replaces) the face-dialog guard.
pub(crate) async fn post_fleet_guard_start(
    State(state): State<Arc<AppState>>,
    UrlPath(key): UrlPath<String>,
) -> Response {
    if let Err(error) = crate::require_adb(&state) {
        return error.into_response();
    }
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

/// `POST /api/fleet/{key}/guard-stop` — idempotently stops and removes the face guard.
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

/// `POST /api/fleet/prepare` — rejects with 409 if the device is actively playing,
/// then runs `jr_preset::preset` with registry params (or defaults if unregistered).
pub(crate) async fn post_prepare(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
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

/// `GET /api/registry` — returns `{"devices": {alias: entry}}`.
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

/// `POST /api/registry` — saves the full registry (auto-backed up); validation failure returns 400.
pub(crate) async fn post_registry(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    // Accept both `{"devices": {...}}` and bare `{alias: entry}` full-table shapes.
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

/// Uniform 400 response when a session key does not exist.
pub(crate) fn session_not_found(key: &str) -> Response {
    ApiError::bad_request(format!("no such session: {key}")).into_response()
}

/// Converts registry entries to `{alias: entry}`, excluding `_`-prefixed metadata keys.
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

/// Converts registry entries to the `/api/fleet` array shape: `{alias, ...entry}`.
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

/// Loads `devices.json`, degrading to an empty doc with a warning on read/parse failure.
pub(crate) fn load_doc_or_default(registry: &Registry) -> RegistryDoc {
    match registry.load() {
        Ok(doc) => doc,
        Err(error) => {
            tracing::warn!(error = %error, "devices.json 读取失败, 按空表处理");
            RegistryDoc::default()
        }
    }
}

/// Looks up a registry entry by exact serial or matching WiFi host prefix.
pub(crate) fn find_entry<'a>(doc: &'a RegistryDoc, serial: &str) -> Option<&'a DeviceEntry> {
    doc.entries
        .iter()
        .map(|(_, entry)| entry)
        .find(|entry| matches_serial(entry, serial))
}

/// Mutates and saves the matching registry entry (best-effort; returns `None` if
/// unregistered or save fails without failing the caller).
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

/// Matches an entry by exact USB serial or by `wifi_host:port` sharing the registered host.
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

/// Converts a registry entry into [`PresetParams`] (unregistered devices use defaults).
pub(crate) fn preset_params(entry: &DeviceEntry) -> PresetParams {
    PresetParams {
        mode: entry.mode.clone(),
        cadence: entry.cadence,
        jrdevice: entry.jrdevice.clone(),
    }
}

/// Validates face filename (`main.py:112-117`): stem is 1..=64 ASCII `[A-Za-z0-9._-]`,
/// extension is case-insensitive `png`/`jpg`/`jpeg` (defaults to `png` if omitted).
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

/// Persists face image to `<face_dir>/<stem>_ui_<unix_secs>.<ext>`, appending a counter on collision.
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

/// Parses a JSON integer or numeric string (mirrors `int(payload.get("cadence") or 0)`).
fn loose_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse().ok())
}

#[cfg(windows)]
const MAGICK_FILE: &str = "magick.exe";
#[cfg(not(windows))]
const MAGICK_FILE: &str = "magick";

/// Resolves ImageMagick binary: `RUNST_MAGICK` (if file) -> `PATH/magick` -> `/usr/bin/magick`.
fn find_magick() -> Option<PathBuf> {
    if let Some(configured) = std::env::var_os("RUNST_MAGICK") {
        let path = PathBuf::from(configured);
        if path.is_file() {
            return Some(path);
        }
    }
    find_in_path(MAGICK_FILE).or_else(|| {
        let fallback = PathBuf::from("/usr/bin/magick");
        fallback.is_file().then_some(fallback)
    })
}

/// Locates an executable in `PATH` (existence check matching `jr-preset`).
fn find_in_path(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(name))
        .find(|candidate| candidate.is_file())
}

/// Compile-time Send + Sync guard for types shared across axum handlers.
const _: () = {
    const fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Arc<Mutex<HashMap<String, GuardHandle>>>>();
    assert_send_sync::<Arc<Fleet>>();
    assert_send_sync::<Arc<Adb>>();
    assert_send_sync::<Handle>();
};
