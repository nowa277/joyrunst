//! joyrunst frontend (Leptos 0.8 CSR) — multi-device fleet console.
//!
//! Data plane polls `GET /api/fleet` every 2s; control plane dispatches via
//! `POST /api/fleet/*`. Any response containing a non-null top-level `error`
//! key is treated as failure. When the backend is unreachable, stale fleet data
//! stays visible under a retry banner.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gloo_net::http::Request;
use leptos::mount::mount_to_body;
use leptos::prelude::*;
use leptos_meta::{Title, provide_meta_context};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wasm_bindgen::{JsCast, JsValue, closure::Closure};
use wasm_bindgen_futures::{JsFuture, spawn_local};

use widgets::{LiquidToggle, RollingCounter, WakeSlider, decimal_cols, int_cols, pace_cols};

pub mod widgets;

const API: &str = "http://127.0.0.1:8820";

// ---------- Contract types (lenient deserialization: ignore unknown fields, default missing) ----------

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
struct PointData {
    lat: f64,
    lng: f64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct PointOut {
    lat: f64,
    lng: f64,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct RouteData {
    name: String,
    points: Vec<PointData>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct SettingsData {
    speed_kmh: f64,
    interval: f64,
    speed_variation_pct: f64,
    lateral_variation_m: f64,
    variation_period: f64,
    #[serde(rename = "loop")]
    loop_: bool,
    random_seed: u64,
}

impl SettingsData {
    fn normalized(mut self) -> Self {
        if self.speed_kmh <= 0.0 || !self.speed_kmh.is_finite() {
            self.speed_kmh = 13.33;
        }
        if self.interval <= 0.0 || !self.interval.is_finite() {
            self.interval = 1.0;
        }
        if self.variation_period <= 0.0 || !self.variation_period.is_finite() {
            self.variation_period = 10.0;
        }
        self
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct SessionStatus {
    state: String,
    connected: bool,
    udid: Option<String>,
    route: Option<RouteData>,
    current: Option<PointData>,
    settings: SettingsData,
    speed_kmh: f64,
    distance_m: f64,
    elapsed_s: f64,
    total_m: f64,
    laps: u64,
    error: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct SessionInfo {
    key: String,
    status: SessionStatus,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct DiscoveredDevice {
    udid: String,
    platform: String,
    #[serde(rename = "type")]
    kind: String,
    /// Physical hardware serial (`get-serialno`; `None` until resolved).
    #[serde(default)]
    serial: Option<String>,
}

/// Device registry row — mirrors `jr-registry` `DeviceEntry`.
#[derive(Debug, Clone, Deserialize, Default, PartialEq)]
#[serde(default)]
struct RegistryRow {
    alias: String,
    serial: String,
    wifi: String,
    port: u16,
    mode: String,
    cadence: u32,
    speed_kmh: f64,
    face: String,
    jrdevice: String,
}

/// Editable registry buffer row: string-typed inputs keyed by monotonic `id`
/// (full reloads allocate fresh IDs to force `<For>` inputs to reinitialize).
#[derive(Debug, Clone, Default, PartialEq)]
struct RegistryEditRow {
    id: u64,
    alias: String,
    serial: String,
    wifi: String,
    port: String,
    mode: String,
    cadence: String,
    speed_kmh: String,
    face: String,
    jrdevice: String,
    is_new: bool,
}

impl RegistryEditRow {
    fn from_source(row: &RegistryRow, id: u64) -> Self {
        Self {
            id,
            alias: row.alias.clone(),
            serial: row.serial.clone(),
            wifi: row.wifi.clone(),
            port: row.port.to_string(),
            mode: if row.mode.is_empty() {
                "testprovider".to_owned()
            } else {
                row.mode.clone()
            },
            cadence: row.cadence.to_string(),
            speed_kmh: row.speed_kmh.to_string(),
            face: row.face.clone(),
            jrdevice: row.jrdevice.clone(),
            is_new: false,
        }
    }

    fn new_row(id: u64, port: u16) -> Self {
        Self {
            id,
            alias: String::new(),
            serial: String::new(),
            wifi: String::new(),
            port: port.to_string(),
            mode: "testprovider".to_owned(),
            cadence: "131".to_owned(),
            speed_kmh: "13.33".to_owned(),
            face: String::new(),
            jrdevice: String::new(),
            is_new: true,
        }
    }
}

/// One-click pipeline response: 200 `{ok, steps}` or 409 `{error, confirm_required}`.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct PipelineResult {
    ok: Option<bool>,
    steps: Vec<StepInfo>,
    error: Option<String>,
    confirm_required: Option<bool>,
}

/// Response payload from `GET /api/fleet/{key}/device-log`.
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct DeviceLog {
    log: String,
    channel: Value,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct GuardInfo {
    running: bool,
    taps: u64,
    last_log_tail: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(default)]
struct AdbStatus {
    available: bool,
    message: Option<String>,
}

impl Default for AdbStatus {
    fn default() -> Self {
        Self {
            available: true,
            message: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct FleetData {
    active: Option<String>,
    adb: AdbStatus,
    sessions: Vec<SessionInfo>,
    discovered: Vec<DiscoveredDevice>,
    wifi: Vec<WifiService>,
    registry: Vec<RegistryRow>,
    guards: HashMap<String, GuardInfo>,
}

/// Wireless debugging mDNS service entry (`adb mdns services`).
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct WifiService {
    name: String,
    kind: String,
    address: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct StepInfo {
    step: String,
    ok: bool,
    detail: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct OnboardResult {
    steps: Vec<StepInfo>,
    done: bool,
    manual: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
struct ImportedRoute {
    points: Vec<PointOut>,
    name: String,
}

/// Place search hit from `POST /api/search` (capped at 5 results, name <= 300 chars).
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct SearchResult {
    name: String,
    lat: f64,
    lng: f64,
}

// ---------- Query helpers ----------

fn find_session<'a>(fleet: &'a Option<FleetData>, key: &str) -> Option<&'a SessionInfo> {
    fleet.as_ref()?.sessions.iter().find(|s| s.key == key)
}

fn find_guard<'a>(fleet: &'a Option<FleetData>, key: &str) -> Option<&'a GuardInfo> {
    fleet.as_ref()?.guards.get(key)
}

fn fmt_elapsed(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

fn cell(v: &Value) -> String {
    match v {
        Value::Null => "-".to_owned(),
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        other => other.to_string(),
    }
}

fn session_route(fleet: &Option<FleetData>, key: &str) -> String {
    match find_session(fleet, key).and_then(|s| s.status.route.as_ref()) {
        Some(r) => {
            let name = if r.name.is_empty() {
                "-"
            } else {
                r.name.as_str()
            };
            format!("Route: {name} ({} pts)", r.points.len())
        }
        None => "Route: -".to_owned(),
    }
}

#[allow(dead_code)] // guard-start/stop API retained; UI controls removed.
fn guard_status(fleet: &Option<FleetData>, key: &str) -> String {
    match find_guard(fleet, key) {
        Some(g) => format!(
            "Guard: {} · taps {}",
            if g.running { "running" } else { "stopped" },
            g.taps
        ),
        None => "Guard: off".to_owned(),
    }
}

// ---------- HTTP: contract semantics ----------

fn error_text(v: &Value) -> Option<String> {
    match v.get("error") {
        // Status DTOs emit `"error": null` when healthy — not an error.
        Some(Value::Null) | None => None,
        Some(Value::String(s)) => Some(s.clone()),
        Some(other) => Some(other.to_string()),
    }
}

fn http_error(text: &str, status: u16) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(text)
        && let Some(e) = error_text(&v)
    {
        return e;
    }
    let snippet: String = text.chars().take(200).collect();
    format!("HTTP {status}: {snippet}")
}

async fn get_fleet() -> Result<FleetData, String> {
    let resp = Request::get(&format!("{API}/api/fleet"))
        .send()
        .await
        .map_err(|e| format!("Cannot reach {API}: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    if !(200..300).contains(&status) {
        return Err(http_error(&text, status));
    }
    serde_json::from_str(&text).map_err(|e| format!("Failed to parse /api/fleet: {e}"))
}

/// Minimal base64 encoder (avoids extra wasm deps; used for face image uploads).
fn b64(data: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let b0 = chunk[0];
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        out.push(TABLE[(b0 >> 2) as usize] as char);
        out.push(TABLE[(((b0 & 0x03) << 4) | (b1 >> 4)) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(b2 & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// POST returning `(status, JSON)`. Transport and parse errors return `Err`;
/// non-2xx JSON payloads still return `Ok((status, value))` so callers can
/// inspect 409 `confirm_required` before checking top-level `error`.
async fn post_status(path: &str, body: String) -> Result<(u16, Value), String> {
    let resp = Request::post(&format!("{API}{path}"))
        .header("Content-Type", "application/json")
        .body(body)
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| format!("Cannot reach {API}: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    match serde_json::from_str::<Value>(&text) {
        Ok(value) => Ok((status, value)),
        Err(e) => {
            if (200..300).contains(&status) {
                let snippet: String = text.chars().take(200).collect();
                Err(format!("Failed to parse response: {e} (body: {snippet})"))
            } else {
                Err(http_error(&text, status))
            }
        }
    }
}

/// GET returning JSON; rejects non-2xx responses and non-null top-level `error`.
async fn get_value(path: &str) -> Result<Value, String> {
    let resp = Request::get(&format!("{API}{path}"))
        .send()
        .await
        .map_err(|e| format!("Cannot reach {API}: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    if !(200..300).contains(&status) {
        return Err(http_error(&text, status));
    }
    let value: Value = serde_json::from_str(&text).map_err(|e| {
        let snippet: String = text.chars().take(200).collect();
        format!("Failed to parse response: {e} (body: {snippet})")
    })?;
    if let Some(e) = error_text(&value) {
        return Err(e);
    }
    Ok(value)
}

/// POST returning JSON; rejects non-2xx responses and non-null top-level `error`.
async fn post_value(path: &str, body: String) -> Result<Value, String> {
    let (status, value) = post_status(path, body).await?;
    if !(200..300).contains(&status) {
        return Err(error_text(&value).unwrap_or_else(|| format!("HTTP {status}")));
    }
    if let Some(e) = error_text(&value) {
        return Err(e);
    }
    Ok(value)
}

fn refresh_fleet(fleet: RwSignal<Option<FleetData>>, fleet_error: RwSignal<Option<String>>) {
    spawn_local(async move {
        match get_fleet().await {
            Ok(f) => {
                fleet.set(Some(f));
                fleet_error.set(None);
            }
            Err(e) => fleet_error.set(Some(e)),
        }
    });
}

#[allow(clippy::too_many_arguments)] // Flat signal parameters read clearer than a wrapper struct.
fn run_session_action(
    key: String,
    suffix: &'static str,
    note: &'static str,
    busy: RwSignal<bool>,
    card_error: RwSignal<Option<String>>,
    card_note: RwSignal<Option<String>>,
    fleet: RwSignal<Option<FleetData>>,
    fleet_error: RwSignal<Option<String>>,
) {
    busy.set(true);
    spawn_local(async move {
        let result = post_value(&format!("/api/fleet/{key}/{suffix}"), "{}".to_owned()).await;
        busy.set(false);
        match result {
            Ok(_) => {
                card_error.set(None);
                card_note.set(Some(note.to_owned()));
                refresh_fleet(fleet, fleet_error);
            }
            Err(e) => card_error.set(Some(e)),
        }
    });
}

#[allow(dead_code, clippy::too_many_arguments)] // guard-start/stop API retained; UI controls removed.
fn run_guard_action(
    key: String,
    suffix: &'static str,
    note: &'static str,
    busy: RwSignal<bool>,
    card_error: RwSignal<Option<String>>,
    card_note: RwSignal<Option<String>>,
    fleet: RwSignal<Option<FleetData>>,
    fleet_error: RwSignal<Option<String>>,
) {
    busy.set(true);
    spawn_local(async move {
        let result = post_value(&format!("/api/fleet/{key}/{suffix}"), "{}".to_owned()).await;
        busy.set(false);
        match result {
            Ok(v) => {
                if v.get("ok").and_then(|b| b.as_bool()) == Some(false) {
                    let detail = v
                        .get("detail")
                        .map(cell)
                        .unwrap_or_else(|| "Guard action did not succeed".to_owned());
                    card_error.set(Some(detail));
                } else {
                    card_error.set(None);
                    card_note.set(Some(note.to_owned()));
                }
                refresh_fleet(fleet, fleet_error);
            }
            Err(e) => card_error.set(Some(e)),
        }
    });
}

/// Success banner — renders `.note-ok` when present, hidden when `None`.
#[component]
fn NoteOk(note: RwSignal<Option<String>>) -> impl IntoView {
    view! {
        <Show when=move || note.get().is_some()>
            <p class="note-ok">{move || note.get().unwrap_or_default()}</p>
        </Show>
    }
}

/// Error banner — renders `.err` when present, hidden when `None`.
#[component]
fn ErrNote(error: RwSignal<Option<String>>) -> impl IntoView {
    view! {
        <Show when=move || error.get().is_some()>
            <p class="err">{move || error.get().unwrap_or_default()}</p>
        </Show>
    }
}

/// Pipeline/onboard step list shared by session and device cards.
#[component]
fn StepList(
    steps: RwSignal<Vec<StepInfo>>,
    #[prop(default = "")] extra_class: &'static str,
) -> impl IntoView {
    let ul_class = format!("steps {extra_class}");
    view! {
        <ul class=ul_class>
            {move || {
                steps
                    .get()
                    .into_iter()
                    .map(|item| {
                        let StepInfo { step, ok, detail } = item;
                        let detail_text = detail.unwrap_or_default();
                        let has_detail = !detail_text.is_empty();
                        view! {
                            <li class=move || if ok { "step-ok" } else { "step-bad" }>
                                {if ok { "✔ " } else { "✘ " }}
                                <code>{step}</code>
                                <Show when=move || has_detail>
                                    <span class="muted">" — " {detail_text.clone()}</span>
                                </Show>
                            </li>
                        }
                    })
                    .collect_view()
            }}
        </ul>
    }
}

/// Dispatches a one-click pipeline (`run` / `stop-pipeline`): on 409 or
/// `confirm_required`, prompts via `window.confirm` and retries with `{"confirm": true}`.
fn run_pipeline(
    key: String,
    suffix: &'static str,
    busy: RwSignal<bool>,
    card_error: RwSignal<Option<String>>,
    steps_out: RwSignal<Vec<StepInfo>>,
    fleet: RwSignal<Option<FleetData>>,
    fleet_error: RwSignal<Option<String>>,
) {
    busy.set(true);
    card_error.set(None);
    steps_out.set(Vec::new());
    spawn_local(async move {
        let path = format!("/api/fleet/{key}/{suffix}");
        let mut outcome = post_status(&path, "{}".to_owned()).await;

        if let Ok((status, value)) = &outcome {
            let needs_confirm = *status == 409
                || value.get("confirm_required").and_then(Value::as_bool) == Some(true);
            if needs_confirm {
                let message = value
                    .get("error")
                    .map(cell)
                    .unwrap_or_else(|| "This action needs confirmation — continue?".to_owned());
                let confirmed = web_sys::window()
                    .map(|window| {
                        window
                            .confirm_with_message(&format!("{message}\n\nContinue?"))
                            .unwrap_or(false)
                    })
                    .unwrap_or(false);
                if !confirmed {
                    busy.set(false);
                    return;
                }
                outcome = post_status(&path, json!({"confirm": true}).to_string()).await;
            }
        }

        busy.set(false);
        match outcome {
            Ok((status, value)) => {
                let parsed: PipelineResult =
                    serde_json::from_value(value.clone()).unwrap_or_default();
                steps_out.set(parsed.steps);
                if (200..300).contains(&status) {
                    if parsed.ok == Some(false) {
                        card_error.set(Some(
                            parsed
                                .error
                                .or_else(|| error_text(&value))
                                .unwrap_or_else(|| "Pipeline did not succeed".to_owned()),
                        ));
                    } else {
                        card_error.set(None);
                    }
                    refresh_fleet(fleet, fleet_error);
                } else {
                    card_error.set(Some(
                        parsed
                            .error
                            .or_else(|| error_text(&value))
                            .unwrap_or_else(|| format!("HTTP {status}")),
                    ));
                }
            }
            Err(e) => card_error.set(Some(e)),
        }
    });
}

fn fetch_device_log(
    key: String,
    busy: RwSignal<bool>,
    log: RwSignal<Option<DeviceLog>>,
    error: RwSignal<Option<String>>,
) {
    busy.set(true);
    error.set(None);
    spawn_local(async move {
        match get_value(&format!("/api/fleet/{key}/device-log?lines=40")).await {
            Ok(value) => match serde_json::from_value::<DeviceLog>(value) {
                Ok(parsed) => log.set(Some(parsed)),
                Err(e) => error.set(Some(format!("Failed to parse device-log response: {e}"))),
            },
            Err(e) => error.set(Some(e)),
        }
        busy.set(false);
    });
}

// ---------- Leaflet JS bridge (map.js) ----------

/// Retrieves `globalThis.RunstMap` mounted by `map.js`.
fn map_api() -> Result<JsValue, String> {
    let api = js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("RunstMap"))
        .map_err(|e| format!("Failed to read RunstMap: {e:?}"))?;
    if api.is_undefined() || api.is_null() {
        return Err("map.js not loaded (window.RunstMap missing)".to_owned());
    }
    Ok(api)
}

fn map_function(name: &str) -> Result<(JsValue, js_sys::Function), String> {
    let api = map_api()?;
    let value = js_sys::Reflect::get(&api, &JsValue::from_str(name))
        .map_err(|e| format!("Failed to read RunstMap.{name}: {e:?}"))?;
    let function = value
        .dyn_into::<js_sys::Function>()
        .map_err(|_| format!("RunstMap.{name} is not a function"))?;
    Ok((api, function))
}

fn map_call(name: &str, args: &[JsValue]) -> Result<JsValue, String> {
    let (api, function) = map_function(name)?;
    let array = js_sys::Array::new();
    for arg in args {
        array.push(arg);
    }
    function
        .apply(&api, &array)
        .map_err(|e| format!("RunstMap.{name} call failed: {e:?}"))
}

fn map_set_route(points: &[PointData]) -> Result<(), String> {
    map_set_route_inner(points, false)
}

/// Renders route points and fits map bounds (used on init, import, and session switch; edits preserve viewport).
fn map_set_route_fit(points: &[PointData]) -> Result<(), String> {
    map_set_route_inner(points, true)
}

fn map_set_route_inner(points: &[PointData], fit: bool) -> Result<(), String> {
    let encoded =
        serde_json::to_string(points).map_err(|e| format!("Failed to serialize route: {e}"))?;
    map_call(
        "setRoute",
        &[JsValue::from_str(&encoded), JsValue::from_bool(fit)],
    )?;
    Ok(())
}

fn map_set_playback(lat: f64, lng: f64) {
    let _ = map_call(
        "setPlayback",
        &[JsValue::from_f64(lat), JsValue::from_f64(lng)],
    );
}

fn map_set_view(lat: f64, lng: f64, zoom: f64) {
    let _ = map_call(
        "setView",
        &[
            JsValue::from_f64(lat),
            JsValue::from_f64(lng),
            JsValue::from_f64(zoom),
        ],
    );
}

fn map_set_mode(editing: bool) {
    let _ = map_call(
        "setMode",
        &[JsValue::from_str(if editing { "edit" } else { "view" })],
    );
}

fn map_clear_playback() {
    let _ = map_call("clearPlayback", &[]);
}
fn snapshot_route(points: RwSignal<Vec<PointData>>, history: RwSignal<Vec<Vec<PointData>>>) {
    let current = points.get_untracked();
    history.update(|stack| {
        stack.push(current);
        if stack.len() > 200 {
            stack.remove(0);
        }
    });
}

/// Polls up to 120 frames for the map container to mount, then calls `RunstMap.init`.
/// JS callbacks are intentionally leaked for the page lifetime via `into_js_value`
/// since the map persists for the entire app session and initializes once.
#[allow(clippy::too_many_arguments)] // Signal handles plus retry counter.
fn init_map_when_ready(
    div_id: String,
    points: RwSignal<Vec<PointData>>,
    history: RwSignal<Vec<Vec<PointData>>>,
    map_error: RwSignal<Option<String>>,
    tile_note: RwSignal<Option<String>>,
    online: RwSignal<bool>,
    editing: RwSignal<bool>,
    attempt: u32,
) {
    let Some(window) = web_sys::window() else {
        map_error.set(Some("No window — cannot init map".to_owned()));
        return;
    };
    let Some(document) = window.document() else {
        map_error.set(Some("No document — cannot init map".to_owned()));
        return;
    };
    if document.get_element_by_id(&div_id).is_none() {
        if attempt >= 120 {
            map_error.set(Some(
                "Map container not mounted — refresh and retry".to_owned(),
            ));
            return;
        }
        let retry_id = div_id.clone();
        let callback = Closure::once_into_js(move || {
            init_map_when_ready(
                retry_id,
                points,
                history,
                map_error,
                tile_note,
                online,
                editing,
                attempt + 1,
            );
        });
        let function: &js_sys::Function = callback.unchecked_ref();
        let _ = window.set_timeout_with_callback_and_timeout_and_arguments_0(function, 16);
        return;
    }

    let click = Closure::<dyn Fn(f64, f64)>::new(move |lat: f64, lng: f64| {
        if !lat.is_finite() || !lng.is_finite() {
            return;
        }
        if points.with_untracked(|route| route.len() >= MAX_DRAFT_POINTS) {
            return;
        }
        snapshot_route(points, history);
        points.update(|route| route.push(PointData { lat, lng }));
        let _ = map_set_route(&points.get_untracked());
    })
    .into_js_value();

    let drag = Closure::<dyn Fn(f64, f64, f64)>::new(move |index: f64, lat: f64, lng: f64| {
        if !lat.is_finite() || !lng.is_finite() {
            return;
        }
        let index = index.max(0.0) as usize;
        if !points.with_untracked(|route| index < route.len()) {
            return;
        }
        snapshot_route(points, history);
        points.update(|route| {
            if let Some(point) = route.get_mut(index) {
                point.lat = lat;
                point.lng = lng;
            }
        });
        let _ = map_set_route(&points.get_untracked());
    })
    .into_js_value();

    let right = Closure::<dyn Fn(f64)>::new(move |index: f64| {
        let index = index.max(0.0) as usize;
        if !points.with_untracked(|route| index < route.len()) {
            return;
        }
        snapshot_route(points, history);
        points.update(|route| {
            if index < route.len() {
                route.remove(index);
            }
        });
        let _ = map_set_route(&points.get_untracked());
    })
    .into_js_value();

    let tile_error = Closure::<dyn Fn(String)>::new(move |message: String| {
        if message.is_empty() {
            tile_note.set(None);
        } else {
            tile_note.set(Some(message));
        }
    })
    .into_js_value();

    let tile_fallback = Closure::<dyn Fn(String)>::new(move |_theme: String| {
        tile_note.set(Some(
            "Dark basemap unavailable — fell back to light OSM".to_owned(),
        ));
    })
    .into_js_value();

    let connectivity = Closure::<dyn Fn(bool)>::new(move |is_online: bool| {
        online.set(is_online);
    })
    .into_js_value();

    let callbacks = js_sys::Object::new();
    for (name, value) in [
        ("onClick", &click),
        ("onDragEnd", &drag),
        ("onRightClick", &right),
        ("onTileError", &tile_error),
        ("onTileFallback", &tile_fallback),
        ("onConnectivity", &connectivity),
    ] {
        let _ = js_sys::Reflect::set(&callbacks, &JsValue::from_str(name), value);
    }

    let args = js_sys::Array::new();
    args.push(&JsValue::from_str(&div_id));
    args.push(&callbacks);

    match map_function("init") {
        Ok((api, init)) => match init.apply(&api, &args) {
            Ok(value) if value.as_bool() == Some(false) => {
                map_error.set(Some("Map container not found".to_owned()));
            }
            Ok(_) => {
                map_error.set(None);
                // `editing` may flip before deferred init completes; re-sync mode
                // immediately so `map.js` does not ignore subsequent point clicks.
                map_set_mode(editing.get_untracked());
                // Fit initial/switched route into view; later edits keep camera steady.
                let _ = map_set_route_fit(&points.get_untracked());
            }
            Err(e) => map_error.set(Some(format!(
                "Failed to initialize map: {e:?} (is Leaflet loaded?)"
            ))),
        },
        Err(e) => map_error.set(Some(e)),
    }
}

fn main() {
    console_error_panic_hook::set_once();
    mount_to_body(App);
}

// ---------- Top-level view ----------

/// Reads persisted theme (`joyrunst-theme`, falling back to legacy `runst-theme`); defaults to dark.
fn read_theme() -> String {
    web_sys::window()
        .and_then(|window| window.local_storage().ok().flatten())
        .and_then(|storage| {
            storage
                .get_item("joyrunst-theme")
                .ok()
                .flatten()
                .or_else(|| storage.get_item("runst-theme").ok().flatten())
        })
        .filter(|value| value == "light")
        .unwrap_or_else(|| "dark".to_owned())
}

#[component]
fn App() -> impl IntoView {
    provide_meta_context();

    let fleet = RwSignal::new(None::<FleetData>);
    let fleet_error = RwSignal::new(None::<String>);

    // Sync light/dark theme to `<html data-theme>` and localStorage (dual-write keeps legacy readers compatible).
    let theme = RwSignal::new(read_theme());
    Effect::new(move |_| {
        let value = theme.get();
        if let Some(root) = web_sys::window()
            .and_then(|window| window.document())
            .and_then(|document| document.document_element())
        {
            let _ = root.set_attribute("data-theme", &value);
        }
        if let Some(storage) =
            web_sys::window().and_then(|window| window.local_storage().ok().flatten())
        {
            let _ = storage.set_item("joyrunst-theme", &value);
            let _ = storage.set_item("runst-theme", &value);
        }
    });

    // Initial fetch plus 2s poll; errors surface in the banner without clearing stale data.
    refresh_fleet(fleet, fleet_error);
    set_interval(
        move || refresh_fleet(fleet, fleet_error),
        Duration::from_secs(2),
    );

    // Selected session shared by map and detail panel; falls back to `active` or first session on removal.
    let selected_key = RwSignal::new(None::<String>);
    Effect::new(move |_| {
        let keys: Vec<String> = fleet.with(|f| {
            f.as_ref()
                .map(|f| f.sessions.iter().map(|s| s.key.clone()).collect())
                .unwrap_or_default()
        });
        if selected_key
            .get_untracked()
            .as_ref()
            .is_some_and(|key| keys.iter().any(|candidate| candidate == key))
        {
            return;
        }
        let active = fleet.with(|f| f.as_ref().and_then(|f| f.active.clone()));
        let next = active
            .filter(|key| keys.iter().any(|candidate| candidate == key))
            .or_else(|| keys.first().cloned());
        selected_key.set(next);
    });

    let registry_open = RwSignal::new(false);
    // Shared map edit-mode flag toggled by both the map toolbar and SessionCard "Edit on map".
    let map_editing = RwSignal::new(false);

    let active_text = Signal::derive(move || {
        fleet.with(|f| {
            f.as_ref()
                .and_then(|f| f.active.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "no active session".to_owned())
        })
    });
    let active_present = Signal::derive(move || {
        fleet.with(|f| {
            f.as_ref()
                .and_then(|f| f.active.as_ref())
                .is_some_and(|s| !s.is_empty())
        })
    });
    let session_count =
        Signal::derive(move || fleet.with(|f| f.as_ref().map(|f| f.sessions.len()).unwrap_or(0)));
    let session_keys = move || {
        fleet.with(|f| {
            f.as_ref()
                .map(|f| {
                    f.sessions
                        .iter()
                        .map(|s| s.key.clone())
                        .collect::<Vec<String>>()
                })
                .unwrap_or_default()
        })
    };
    let discovered_empty =
        Signal::derive(move || fleet.with(|f| dedupe_devices(f.as_ref()).is_empty()));

    view! {
        <main class="app-shell">
            <Title text="joyrunst — fleet console" />

            <header class="topbar">
                <div class="brand" data-testid="brand">
                    <img
                        class="brand-wordmark brand-wordmark-dark"
                        src="/brand-dark.png"
                        alt="joyrunst"
                    />
                    <img
                        class="brand-wordmark brand-wordmark-light"
                        src="/brand-light.png"
                        alt=""
                    />
                    <span class="sub">"fleet"</span>
                </div>
                <div class="topbar-status">
                    <span class="status-dot" class:online=move || active_present.get()></span>
                    <span class="muted">"active: " {move || active_text.get()}</span>
                    <span class="muted small">
                        {move || format!("{} sessions · 2s refresh", session_count.get())}
                    </span>
                </div>
                <div class="topbar-actions">
                    <button
                        class="secondary theme-toggle"
                        data-testid="theme-toggle"
                        on:click=move |_| {
                            theme
                                .update(|value| {
                                    *value = if value == "dark" {
                                        "light".to_owned()
                                    } else {
                                        "dark".to_owned()
                                    };
                                })
                        }
                    >
                        <Show
                            when=move || theme.get() == "dark"
                            fallback=move || view! {
                                <svg class="ui-ico" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                                    <path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z" />
                                </svg>
                                <span>"Dark"</span>
                            }
                        >
                            <svg class="ui-ico" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                                <circle cx="12" cy="12" r="4" />
                                <path d="M12 2v2M12 20v2M4.93 4.93l1.41 1.41M17.66 17.66l1.41 1.41M2 12h2M20 12h2M6.34 17.66l-1.41 1.41M19.07 4.93l-1.41 1.41" />
                            </svg>
                            <span>"Light"</span>
                        </Show>
                    </button>
                    <button
                        class="secondary"
                        data-testid="open-registry"
                        on:click=move |_| registry_open.set(true)
                    >
                        "Registry"
                    </button>
                </div>
            </header>

            <Show when=move || fleet_error.get().is_some()>
                <p class="banner err" data-testid="fleet-error">
                    "Backend unreachable: " {move || fleet_error.get().unwrap_or_default()}
                    " — showing last data, retrying every 2s"
                </p>
            </Show>
            <Show when=move || fleet.with(|f| f.as_ref().is_some_and(|data| !data.adb.available))>
                <p class="banner err" data-testid="adb-missing">
                    {move || {
                        fleet
                            .with(|f| {
                                f.as_ref()
                                    .and_then(|data| data.adb.message.clone())
                                    .unwrap_or_else(|| {
                                        "ADB not found — device actions are unavailable.".to_owned()
                                    })
                            })
                    }}
                </p>
            </Show>
            <Show when=move || fleet.get().is_none() && fleet_error.get().is_none()>
                <p class="muted" data-testid="loading">"Loading fleet…"</p>
            </Show>

            <div class="workspace">
                <aside class="rail">
                    <section class="rail-section">
                        <div class="rail-head">
                            <h2>"Sessions"</h2>
                            <span class="rail-count">{move || session_count.get()}</span>
                        </div>
                        <Show when=move || session_count.get() == 0>
                            <p class="rail-empty muted small" data-testid="no-session">
                                "No sessions — connect a device below"
                            </p>
                        </Show>
                        <div class="session-list">
                            <For
                                each=session_keys
                                key=|k| k.clone()
                                children=move |k| view! {
                                    <SessionTile
                                        session_key=k
                                        fleet=fleet
                                        selected_key=selected_key
                                    />
                                }
                            />
                        </div>
                    </section>

                    <section class="rail-section">
                        <div class="rail-head">
                            <h2>"Discovered devices"</h2>
                            <span class="rail-count">
                                {move || fleet.with(|f| dedupe_devices(f.as_ref()).len())}
                            </span>
                        </div>
                        <Show when=move || discovered_empty.get()>
                            <p class="rail-empty muted small">"No devices found (check adb / backend discovery)"</p>
                        </Show>
                        <div class="device-list">
                            <For
                                each=move || {
                                    fleet.with(|f| dedupe_devices(f.as_ref()))
                                }
                                key=|d| format!("{}|{}", d.platform, d.udid)
                                children=move |d| view! {
                                    <DeviceCard device=d fleet=fleet fleet_error=fleet_error />
                                }
                            />
                        </div>
                    </section>

                    <section class="rail-section">
                        <div class="rail-head">
                            <h2>"WiFi debugging"</h2>
                            <span class="rail-count">
                                {move || fleet.with(|f| dedupe_wifi(f.as_ref()).len())}
                            </span>
                        </div>
                        <Show
                            when=move || fleet.with(|f| f.as_ref().map(|f| !f.wifi.is_empty()).unwrap_or(false))
                            fallback=move || view! {
                                <p class="rail-empty muted small">
                                    "No pairing/direct services — direct-connect lives in the device list above"
                                </p>
                            }
                        >
                            <div class="device-list">
                                <For
                                    each=move || fleet.with(|f| dedupe_wifi(f.as_ref()))
                                    key=|w| format!("{}|{}", w.kind, w.address)
                                    children=move |w| view! {
                                        <WifiCard service=w fleet=fleet fleet_error=fleet_error />
                                    }
                                />
                            </div>
                        </Show>
                    </section>
                </aside>

                <div class="workbench">
                    <MapPanel
                        fleet=fleet
                        fleet_error=fleet_error
                        selected_key=selected_key
                        editing=map_editing
                    />

                    {move || {
                        selected_key
                            .get()
                            .map(|key| {
                                view! {
                                    <SessionCard
                                        session_key=key
                                        fleet=fleet
                                        fleet_error=fleet_error
                                        map_editing=map_editing
                                    />
                                }
                            })
                    }}
                    <Show when=move || selected_key.get().is_none()>
                        <div class="card detail-empty" data-testid="detail-empty">
                            <p class="muted">
                                "No session selected — connect a device on the left, or start editing a route draft on the map."
                            </p>
                        </div>
                    </Show>
                </div>
            </div>

            <Show when=move || registry_open.get()>
                <div
                    class="modal-overlay"
                    data-testid="registry-overlay"
                    on:click=move |_| registry_open.set(false)
                >
                    <div class="modal" on:click=|ev: leptos::ev::MouseEvent| ev.stop_propagation()>
                        <div class="modal-head">
                            <h2>"Device registry"</h2>
                            <button
                                class="secondary"
                                data-testid="close-registry"
                                on:click=move |_| registry_open.set(false)
                            >
                                "Close"
                            </button>
                        </div>
                        <RegistryEditor fleet=fleet fleet_error=fleet_error />
                    </div>
                </div>
            </Show>

            <footer class="muted small">
                "Data source: 127.0.0.1:8820/api/fleet"
            </footer>
        </main>
    }
}

/// Left-rail session tile — clicking selects this session for the map and detail card.
#[component]
fn SessionTile(
    session_key: String,
    fleet: RwSignal<Option<FleetData>>,
    selected_key: RwSignal<Option<String>>,
) -> impl IntoView {
    let key_for_state = session_key.clone();
    let key_for_conn = session_key.clone();
    let key_for_metrics = session_key.clone();
    let key_for_selected = session_key.clone();
    let key_for_click = session_key.clone();

    let state = Signal::derive(move || {
        fleet.with(|data| {
            find_session(data, &key_for_state)
                .map(|session| session.status.state.clone())
                .unwrap_or_else(|| "unknown".to_owned())
        })
    });
    let connected = Signal::derive(move || {
        fleet.with(|data| {
            find_session(data, &key_for_conn)
                .map(|session| session.status.connected)
                .unwrap_or(false)
        })
    });
    let playing = Signal::derive(move || state.get() == "playing");
    let paused = Signal::derive(move || state.get() == "paused");
    let selected =
        Signal::derive(move || selected_key.get().as_deref() == Some(key_for_selected.as_str()));
    let metrics = Signal::derive(move || {
        fleet.with(|data| {
            let Some(session) = find_session(data, &key_for_metrics) else {
                return "-".to_owned();
            };
            let route_name = session
                .status
                .route
                .as_ref()
                .map(|r| r.name.trim())
                .filter(|name| !name.is_empty());
            match route_name {
                Some(name) => format!("{:.0} m · {name}", session.status.distance_m),
                None => format!("{:.0} m", session.status.distance_m),
            }
        })
    });

    view! {
        <button
            type="button"
            class="session-tile"
            class:selected=move || selected.get()
            data-testid="session-tile"
            data-key=session_key.clone()
            on:click=move |_| selected_key.set(Some(key_for_click.clone()))
        >
            <span
                class="status-dot"
                class:online=move || connected.get() && !playing.get() && !paused.get()
                class:playing=move || playing.get()
                class:paused=move || paused.get()
            ></span>
            <span class="session-tile-main">
                <span class="session-key mono">{session_key.clone()}</span>
                <span class="session-tile-meta muted small">{move || metrics.get()}</span>
            </span>
            <span
                class="badge"
                class:playing=move || playing.get()
                class:paused=move || paused.get()
            >
                {move || state.get()}
            </span>
        </button>
    }
}

// ---------- Session card ----------

#[component]
fn SessionCard(
    session_key: String,
    fleet: RwSignal<Option<FleetData>>,
    fleet_error: RwSignal<Option<String>>,
    map_editing: RwSignal<bool>,
) -> impl IntoView {
    let card_error = RwSignal::new(None::<String>);
    let card_note = RwSignal::new(None::<String>);
    let face_filename = RwSignal::new(None::<String>);
    let face_preview = RwSignal::new(None::<String>);
    let face_size_text = RwSignal::new(None::<String>);
    let face_modal_open = RwSignal::new(false);
    let face_input_ref = NodeRef::<leptos::html::Input>::new();
    let busy = RwSignal::new(false);
    let pipeline_steps = RwSignal::new(Vec::<StepInfo>::new());
    let log_open = RwSignal::new(false);
    let log_busy = RwSignal::new(false);
    let device_log = RwSignal::new(None::<DeviceLog>);
    let log_error = RwSignal::new(None::<String>);
    // `StoredValue` is `Copy`, allowing `<Show>` and handler closures to capture the key.
    let key_sv = StoredValue::new(session_key.clone());

    let state = Signal::derive({
        let key = session_key.clone();
        move || {
            fleet.with(|f| {
                find_session(f, &key)
                    .map(|s| s.status.state.clone())
                    .unwrap_or_default()
            })
        }
    });
    let connected = Signal::derive({
        let key = session_key.clone();
        move || fleet.with(|f| find_session(f, &key).is_some_and(|s| s.status.connected))
    });
    let is_playing = Signal::derive(move || state.get() == "playing");
    let is_paused = Signal::derive(move || state.get() == "paused");
    let is_bad = Signal::derive(move || matches!(state.get().as_str(), "error" | "stopped"));
    // Run parameters in counter-native units: pace = s/km, interval & sway = tenths.
    let initial_settings = fleet.with_untracked(|data| {
        find_session(data, &session_key)
            .map(|session| session.status.settings.clone().normalized())
            .unwrap_or_default()
            .normalized()
    });
    let pace_seconds = RwSignal::new(
        ((3600.0 / initial_settings.speed_kmh).round().max(1.0) as u64).clamp(61, 3600),
    );
    let interval_tenths =
        RwSignal::new(((initial_settings.interval * 10.0).round() as u64).clamp(1, 100));
    let variation_pct =
        RwSignal::new((initial_settings.speed_variation_pct.round() as u64).clamp(0, 80));
    let lateral_tenths =
        RwSignal::new(((initial_settings.lateral_variation_m * 10.0).round() as u64).clamp(0, 200));
    let period_s = RwSignal::new((initial_settings.variation_period.round() as u64).clamp(2, 120));
    let seed = RwSignal::new(initial_settings.random_seed.min(2_147_483_647));
    let loop_route = RwSignal::new(initial_settings.loop_);
    let height_cm = RwSignal::new(
        stored_height()
            .parse::<u64>()
            .unwrap_or(175)
            .clamp(100, 250),
    );
    // Persist body height immediately on change.
    Effect::new(move |_| store_height(&height_cm.get().to_string()));
    // Derived cadence estimate using pace and lateral sway directly as a single source of truth.
    let cadence_calc = Memo::new(move |_| {
        let speed_kmh = 3600.0 / pace_seconds.get() as f64;
        let lateral = lateral_tenths.get() as f64 / 10.0;
        let height = height_cm.get() as f64;
        if !(speed_kmh.is_finite() && speed_kmh > 0.0)
            || !lateral.is_finite()
            || !height.is_finite()
            || lateral < 0.0
            || height <= 0.0
        {
            return None;
        }
        let raw = speed_kmh * 1000.0 / 60.0 / (height / 100.0) * (1.0 + lateral / 50.0);
        if !raw.is_finite() {
            return None;
        }
        let cadence = raw.round().clamp(80.0, 220.0);
        let stride = speed_kmh * 1000.0 / 60.0 / cadence;
        Some((cadence as u32, stride))
    });
    let (manual_cadence, set_manual_cadence) = signal(String::new());
    let settings_applying = RwSignal::new(false);
    let udid_text = Signal::derive({
        let key = session_key.clone();
        move || {
            fleet.with(|f| {
                find_session(f, &key)
                    .and_then(|s| s.status.udid.clone())
                    .unwrap_or_else(|| "-".to_owned())
            })
        }
    });
    let pos_text = Signal::derive({
        let key = session_key.clone();
        move || {
            fleet.with(|f| {
                find_session(f, &key)
                    .and_then(|s| s.status.current.as_ref())
                    .map(|p| format!("{:.6}, {:.6}", p.lat, p.lng))
                    .unwrap_or_else(|| "-".to_owned())
            })
        }
    });
    let dist_text = Signal::derive({
        let key = session_key.clone();
        move || {
            fleet.with(|f| match find_session(f, &key) {
                Some(s) => format!("{:.0} / {:.0} m", s.status.distance_m, s.status.total_m),
                None => "-".to_owned(),
            })
        }
    });
    let time_text = Signal::derive({
        let key = session_key.clone();
        move || {
            fleet.with(|f| {
                find_session(f, &key)
                    .map(|s| fmt_elapsed(s.status.elapsed_s))
                    .unwrap_or_else(|| "-".to_owned())
            })
        }
    });
    let laps_text = Signal::derive({
        let key = session_key.clone();
        move || {
            fleet.with(|f| {
                find_session(f, &key)
                    .map(|s| s.status.laps.to_string())
                    .unwrap_or_else(|| "-".to_owned())
            })
        }
    });
    let speed_text = Signal::derive({
        let key = session_key.clone();
        move || {
            fleet.with(|f| {
                find_session(f, &key)
                    .map(|s| format!("{:.2} km/h", s.status.speed_kmh))
                    .unwrap_or_else(|| "-".to_owned())
            })
        }
    });
    let route_text = Signal::derive({
        let key = session_key.clone();
        move || fleet.with(|f| session_route(f, &key))
    });
    let session_error = Signal::derive({
        let key = session_key.clone();
        move || fleet.with(|f| find_session(f, &key).and_then(|s| s.status.error.clone()))
    });
    let do_pause = {
        let key = session_key.clone();
        move |_| {
            run_session_action(
                key.clone(),
                "pause",
                "Paused — adjust parameters, then resume",
                busy,
                card_error,
                card_note,
                fleet,
                fleet_error,
            )
        }
    };
    let do_disconnect = {
        let key = session_key.clone();
        move |_| {
            run_session_action(
                key.clone(),
                "disconnect",
                "Disconnected — injection cleaned up",
                busy,
                card_error,
                card_note,
                fleet,
                fleet_error,
            )
        }
    };

    let do_pipeline_run = {
        let key = session_key.clone();
        move |_| {
            run_pipeline(
                key.clone(),
                "run",
                busy,
                card_error,
                pipeline_steps,
                fleet,
                fleet_error,
            )
        }
    };
    let do_pipeline_stop = {
        let key = session_key.clone();
        move |_| {
            run_pipeline(
                key.clone(),
                "stop-pipeline",
                busy,
                card_error,
                pipeline_steps,
                fleet,
                fleet_error,
            )
        }
    };
    let toggle_log = move |_| {
        if log_open.get_untracked() {
            log_open.set(false);
            return;
        }
        log_open.set(true);
        if device_log.get_untracked().is_none() {
            fetch_device_log(key_sv.get_value(), log_busy, device_log, log_error);
        }
    };
    let refresh_log = move |_| {
        fetch_device_log(key_sv.get_value(), log_busy, device_log, log_error);
    };

    // Apply full settings bundle via POST /settings. Because the backend rejects
    // setting changes while playing, wrap live updates in pause -> settings -> start.
    let do_apply_settings = {
        let key = session_key.clone();
        move |_| {
            let was_playing = is_playing.get_untracked();
            let seconds_per_km = pace_seconds.get_untracked() as f64;
            let speed_kmh = 3600.0 / seconds_per_km;
            if !(1.0..=45.0).contains(&speed_kmh) {
                card_error.set(Some(
                    "Pace out of range (1-45 km/h, i.e. 4:00..60:00 per km)".to_owned(),
                ));
                return;
            }
            let interval = interval_tenths.get_untracked() as f64 / 10.0;
            let variation_value = variation_pct.get_untracked() as f64;
            let lateral_m = lateral_tenths.get_untracked() as f64 / 10.0;
            let period_value = period_s.get_untracked() as f64;
            let seed_value = seed.get_untracked();
            let loop_value = loop_route.get_untracked();
            let body = json!({
                "speed_kmh": speed_kmh,
                "interval": interval,
                "speed_variation_pct": variation_value,
                "lateral_variation_m": lateral_m,
                "variation_period": period_value,
                "loop": loop_value,
                "random_seed": seed_value,
            })
            .to_string();
            let display = format!(
                "{}:{:02}",
                seconds_per_km as u64 / 60,
                seconds_per_km as u64 % 60
            );
            let key = key.clone();
            settings_applying.set(true);
            card_error.set(None);
            card_note.set(None);
            spawn_local(async move {
                if was_playing
                    && let Err(error) =
                        post_value(&format!("/api/fleet/{key}/pause"), "{}".to_owned()).await
                {
                    settings_applying.set(false);
                    card_error.set(Some(format!(
                        "Pause failed — settings not applied: {error}"
                    )));
                    return;
                }
                let result = post_value(&format!("/api/fleet/{key}/settings"), body).await;
                match result {
                    Ok(_) => {
                        let mut message =
                            format!("Settings applied: pace {display}/km ({speed_kmh:.2} km/h)");
                        if was_playing {
                            match post_value(&format!("/api/fleet/{key}/start"), "{}".to_owned())
                                .await
                            {
                                Ok(_) => message.push_str(", resumed run"),
                                Err(error) => {
                                    message.push_str(", failed to resume");
                                    card_error.set(Some(format!(
                                        "Settings applied, but resume failed: {error}"
                                    )));
                                }
                            }
                        }
                        settings_applying.set(false);
                        card_note.set(Some(message));
                        refresh_fleet(fleet, fleet_error);
                    }
                    Err(error) => {
                        // Best-effort resume on failure so an active run is not left paused.
                        if was_playing {
                            let _ = post_value(&format!("/api/fleet/{key}/start"), "{}".to_owned())
                                .await;
                        }
                        settings_applying.set(false);
                        card_error.set(Some(error));
                        refresh_fleet(fleet, fleet_error);
                    }
                }
            });
        }
    };

    // Apply cadence via POST /step-cadence (independent of /settings); prefers manual override over estimate.
    let do_apply_cadence = {
        let key = session_key.clone();
        move |_| {
            let manual_text = manual_cadence.get_untracked().trim().to_owned();
            let cadence_body = if let Ok(value) = manual_text.parse::<i64>() {
                Some(json!({ "cadence": value }).to_string())
            } else if let Ok(value) = manual_text.parse::<f64>() {
                Some(json!({ "cadence": value }).to_string())
            } else {
                cadence_calc
                    .get_untracked()
                    .map(|(cadence, _)| json!({ "cadence": cadence }).to_string())
            };
            let Some(body) = cadence_body else {
                card_error.set(Some("Cadence must be a number".to_owned()));
                return;
            };
            let display = if manual_text.is_empty() {
                cadence_calc
                    .get_untracked()
                    .map(|(cadence, _)| cadence.to_string())
                    .unwrap_or_default()
            } else {
                manual_text
            };
            let key = key.clone();
            busy.set(true);
            card_error.set(None);
            spawn_local(async move {
                match post_value(&format!("/api/fleet/{key}/step-cadence"), body).await {
                    Ok(_) => {
                        busy.set(false);
                        card_error.set(None);
                        card_note.set(Some(format!("Cadence applied: {display} steps/min")));
                        refresh_fleet(fleet, fleet_error);
                    }
                    Err(e) => {
                        busy.set(false);
                        card_error.set(Some(e));
                    }
                }
            });
        }
    };

    let on_face = {
        let key = session_key.clone();
        move |ev: leptos::ev::Event| {
            let Some(input) = ev
                .target()
                .and_then(|t| t.dyn_into::<web_sys::HtmlInputElement>().ok())
            else {
                return;
            };
            let Some(file) = input.files().and_then(|files| files.item(0)) else {
                return;
            };
            let file_name = file.name();
            let file_mime = {
                let raw = file.type_();
                if raw.starts_with("image/") {
                    raw
                } else if file_name.to_ascii_lowercase().ends_with(".jpg")
                    || file_name.to_ascii_lowercase().ends_with(".jpeg")
                {
                    "image/jpeg".to_owned()
                } else {
                    "image/png".to_owned()
                }
            };
            // Reset native file input so re-selecting the same file still fires `change`;
            // selected filename and thumbnail are tracked in signals.
            input.set_value("");
            face_filename.set(Some(file_name.clone()));
            let note_name = file_name.clone();
            let key = key.clone();
            busy.set(true);
            card_error.set(None);
            card_note.set(None);
            spawn_local(async move {
                let outcome: Result<String, String> = async {
                    let buffer = JsFuture::from(file.array_buffer())
                        .await
                        .map_err(|e| format!("Failed to read image: {e:?}"))?;
                    let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
                    let size_label = if bytes.len() >= 1024 * 1024 {
                        format!("{:.1} MB", bytes.len() as f64 / (1024.0 * 1024.0))
                    } else {
                        format!("{} KB", (bytes.len() / 1024).max(1))
                    };
                    let encoded = b64(&bytes);
                    face_preview.set(Some(format!("data:{file_mime};base64,{encoded}")));
                    face_size_text.set(Some(size_label));
                    let body = json!({"filename": file_name, "data_b64": encoded}).to_string();
                    let value = post_value(&format!("/api/fleet/{key}/face"), body).await?;
                    let linked = value.get("registry_linked").and_then(Value::as_bool);
                    Ok(match linked {
                        Some(false) => "Pushed to device (applies to this run); registry not linked — re-onboard and upload again to persist".to_owned(),
                        _ => format!("Uploaded face image {note_name}"),
                    })
                }
                .await;
                busy.set(false);
                match outcome {
                    Ok(note) => {
                        card_error.set(None);
                        card_note.set(Some(note));
                        refresh_fleet(fleet, fleet_error);
                    }
                    Err(e) => card_error.set(Some(e)),
                }
            });
        }
    };

    view! {
        <article class="card" data-testid="session-detail" data-key=session_key.clone()>
            <div class="card-head">
                <strong class="mono">{session_key.clone()}</strong>
                <span
                    class="badge"
                    class:playing=move || is_playing.get()
                    class:paused=move || is_paused.get()
                    class:bad=move || is_bad.get()
                >
                    {move || {
                        let s = state.get();
                        if s.is_empty() { "unknown".to_owned() } else { s }
                    }}
                </span>
                <span class="muted">
                    {move || if connected.get() { "Connected" } else { "Offline" }}
                </span>
                <span class="muted card-head-meta">"udid: " {move || udid_text.get()}</span>
            </div>

            <div class="stats-row">
                <div class="stat">
                    <span class="stat-label">"Pos"</span>
                    <span class="stat-value mono">{move || pos_text.get()}</span>
                </div>
                <div class="stat">
                    <span class="stat-label">"Dist"</span>
                    <span class="stat-value mono">{move || dist_text.get()}</span>
                </div>
                <div class="stat">
                    <span class="stat-label">"Time"</span>
                    <span class="stat-value mono">{move || time_text.get()}</span>
                </div>
                <div class="stat">
                    <span class="stat-label">"Laps"</span>
                    <span class="stat-value mono">{move || laps_text.get()}</span>
                </div>
                <div class="stat">
                    <span class="stat-label">"Speed"</span>
                    <span class="stat-value mono">{move || speed_text.get()}</span>
                </div>
            </div>

            <p class="muted">{move || route_text.get()}</p>

            <Show when=move || session_error.get().is_some()>
                <p class="err">"Session error: " {move || session_error.get().unwrap_or_default()}</p>
            </Show>

            <div class="controls">
                <div class="controls-group">
                    <button
                        class="primary"
                        data-testid="btn-run"
                        on:click=do_pipeline_run
                        disabled=move || busy.get()
                        title="POST /api/fleet/{key}/run (asks for confirmation on 409)"
                    >
                        <svg class="ui-ico" width="12" height="12" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
                            <polygon points="6 3 20 12 6 21 6 3" />
                        </svg>
                        <span>"Run"</span>
                    </button>
                    <button
                        data-testid="btn-pause"
                        on:click=do_pause
                        disabled=move || busy.get() || !is_playing.get()
                    >
                        "Pause"
                    </button>
                    <button
                        class="danger"
                        data-testid="btn-stop-pipeline"
                        on:click=do_pipeline_stop
                        disabled=move || busy.get()
                        title="POST /api/fleet/{key}/stop-pipeline (asks for confirmation on 409)"
                    >
                        <svg class="ui-ico" width="11" height="11" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true">
                            <rect x="4" y="4" width="16" height="16" rx="2.5" />
                        </svg>
                        <span>"Stop"</span>
                    </button>
                    <button
                        class="danger"
                        data-testid="btn-disconnect"
                        on:click=do_disconnect
                        disabled=move || busy.get()
                    >
                        "Disconnect"
                    </button>
                    <Show when=move || busy.get()>
                        <span class="muted small">"Working…"</span>
                    </Show>
                </div>
                <div class="controls-group controls-util">
                    <button
                        class="secondary"
                        data-testid="edit-in-map"
                        on:click=move |_| {
                            map_editing.set(true);
                            if let Some(element) = web_sys::window()
                                .and_then(|window| window.document())
                                .and_then(|document| document.get_element_by_id("runst-map-main"))
                            {
                                element.scroll_into_view();
                            }
                        }
                        disabled=move || busy.get()
                    >
                        "Edit on map"
                    </button>
                    <button
                        class="secondary"
                        data-testid="btn-log"
                        on:click=toggle_log
                        disabled=move || busy.get()
                    >
                        "View log"
                    </button>
                    <label class="file-button" data-testid="face-label">
                        <svg class="ui-ico" width="14" height="14" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                            <rect width="18" height="18" x="3" y="3" rx="2" ry="2" />
                            <circle cx="9" cy="9" r="2" />
                            <path d="m21 15-3.086-3.086a2 2 0 0 0-2.828 0L6 21" />
                        </svg>
                        <span>"Upload face image"</span>
                        <input
                            class="visually-hidden"
                            node_ref=face_input_ref
                            data-testid="face-input"
                            type="file"
                            accept="image/png,image/jpeg"
                            on:click=move |ev: leptos::ev::MouseEvent| {
                                if let Some(input) = ev
                                    .target()
                                    .and_then(|target| target.dyn_into::<web_sys::HtmlInputElement>().ok())
                                {
                                    input.set_value("");
                                }
                            }
                            on:change=on_face
                        />
                    </label>
                    <Show when=move || face_filename.get().is_some()>
                        <div class="face-chip-wrap">
                            <button
                                type="button"
                                class="face-preview-chip"
                                data-testid="face-preview-trigger"
                                title="Preview uploaded face image"
                                on:click=move |_| {
                                    if face_preview.get_untracked().is_some() {
                                        face_modal_open.set(true);
                                    }
                                }
                            >
                                <Show when=move || face_preview.get().is_some()>
                                    <img
                                        class="face-thumb"
                                        src=move || face_preview.get().unwrap_or_default()
                                        alt="Face thumbnail"
                                    />
                                </Show>
                                <span class="file-name muted small" data-testid="face-file-name">
                                    {move || face_filename.get().unwrap_or_default()}
                                </span>
                            </button>
                            <Show when=move || face_preview.get().is_some() && !face_modal_open.get()>
                                <div class="face-hover-card" aria-hidden="true">
                                    <img
                                        class="face-hover-img"
                                        src=move || face_preview.get().unwrap_or_default()
                                        alt=""
                                    />
                                    <div class="face-hover-meta">
                                        <span class="face-hover-name">
                                            {move || face_filename.get().unwrap_or_default()}
                                        </span>
                                        <span class="muted small">
                                            {move || face_size_text.get().unwrap_or_else(|| "Click to enlarge".to_owned())}
                                        </span>
                                    </div>
                                </div>
                            </Show>
                        </div>
                    </Show>
                </div>
            </div>

            <Show when=move || face_modal_open.get() && face_preview.get().is_some()>
                <div
                    class="modal-overlay"
                    data-testid="face-preview-modal"
                    on:click=move |_| face_modal_open.set(false)
                >
                    <div
                        class="modal face-modal"
                        on:click=|ev: leptos::ev::MouseEvent| ev.stop_propagation()
                    >
                        <div class="modal-head">
                            <div class="face-modal-title">
                                <h2>"Face image preview"</h2>
                                <span class="muted small mono">
                                    {move || {
                                        let name = face_filename.get().unwrap_or_default();
                                        match face_size_text.get() {
                                            Some(sz) => format!("{name} · {sz}"),
                                            None => name,
                                        }
                                    }}
                                </span>
                            </div>
                            <button
                                type="button"
                                class="secondary"
                                data-testid="face-preview-close"
                                on:click=move |_| face_modal_open.set(false)
                            >
                                "Close"
                            </button>
                        </div>
                        <div class="face-modal-stage">
                            <img
                                class="face-modal-img"
                                src=move || face_preview.get().unwrap_or_default()
                                alt="Uploaded face image preview"
                            />
                        </div>
                        <div class="row face-modal-foot">
                            <button
                                type="button"
                                class="secondary"
                                on:click=move |_| {
                                    face_modal_open.set(false);
                                    if let Some(el) = face_input_ref.get() {
                                        el.click();
                                    }
                                }
                            >
                                "Replace image"
                            </button>
                            <button
                                type="button"
                                class="primary"
                                on:click=move |_| face_modal_open.set(false)
                            >
                                "Done"
                            </button>
                        </div>
                    </div>
                </div>
            </Show>

            <Show when=move || !pipeline_steps.get().is_empty()>
                <div class="steps-box">
                    <div class="steps-box-head">
                        <span class="steps-box-title">
                            {move || {
                                let list = pipeline_steps.get();
                                let ok = list.iter().filter(|s| s.ok).count();
                                format!("Pipeline · {ok}/{} ok", list.len())
                            }}
                        </span>
                        <button
                            type="button"
                            class="secondary steps-dismiss"
                            on:click=move |_| pipeline_steps.set(Vec::new())
                        >
                            "Hide"
                        </button>
                    </div>
                    <StepList steps=pipeline_steps extra_class="pipeline-steps" />
                </div>
            </Show>

            <Show when=move || log_open.get()>
                <div class="subcard">
                    <div class="subcard-head">
                        <strong>"Device log"</strong>
                        <span class="muted small">
                            {move || device_log.get().map(|l| cell(&l.channel)).unwrap_or_default()}
                        </span>
                        <button class="secondary" on:click=refresh_log disabled=move || log_busy.get()>
                            "Refresh"
                        </button>
                        <button class="secondary" on:click=move |_| log_open.set(false)>
                            "Close"
                        </button>
                    </div>
                    <Show when=move || log_busy.get()>
                        <p class="muted small">"Reading log…"</p>
                    </Show>
                    <Show when=move || log_error.get().is_some()>
                        <p class="err">{move || log_error.get().unwrap_or_default()}</p>
                    </Show>
                    <Show when=move || device_log.get().is_some()>
                        <pre class="log">
                            {move || device_log.get().map(|l| l.log).unwrap_or_default()}
                        </pre>
                    </Show>
                </div>
            </Show>

            <div class="subcard" data-testid="settings-panel">
                <div class="subcard-head">
                    <strong>"Run parameters"</strong>
                    <span class="muted small">"Pace, interval, sway, cadence — everything in one place"</span>
                    <label class="check">
                        <LiquidToggle
                            checked=Signal::derive(move || loop_route.get())
                            on_change=move |on| loop_route.set(on)
                            testid="loop-toggle"
                            label="Loop route"
                        />
                        "Loop"
                    </label>
                </div>
                <div class="field-grid">
                    <span class="field">
                        <span class="field-label">"Pace min:sec"</span>
                        <RollingCounter
                            value=pace_seconds
                            min=61
                            max=3600
                            cols=pace_cols()
                            sep=":"
                            sep_at=2
                            step=1
                            hold_step=10
                            testid="quick-pace"
                            label="Pace in minutes:seconds per km"
                        />
                    </span>
                    <span class="field">
                        <span class="field-label">"Interval s"</span>
                        <RollingCounter
                            value=interval_tenths
                            min=1
                            max=100
                            cols=decimal_cols(2)
                            sep="."
                            sep_at=2
                            step=1
                            hold_step=10
                            testid="interval-counter"
                            label="Send interval in seconds"
                        />
                    </span>
                    <span class="field">
                        <span class="field-label">"Period s"</span>
                        <RollingCounter
                            value=period_s
                            min=2
                            max=120
                            cols=int_cols(3)
                            step=1
                            hold_step=10
                            testid="period-counter"
                            label="Variation period in seconds"
                        />
                    </span>
                    <span class="field">
                        <span class="field-label">"Sway m"</span>
                        <RollingCounter
                            value=lateral_tenths
                            min=0
                            max=200
                            cols=decimal_cols(2)
                            sep="."
                            sep_at=2
                            step=1
                            hold_step=10
                            testid="sway-counter"
                            label="Lateral sway in meters"
                        />
                    </span>
                    <span class="field">
                        <span class="field-label">"Seed"</span>
                        <RollingCounter
                            value=seed
                            min=0
                            max=2_147_483_647
                            cols=int_cols(10)
                            step=1
                            hold_step=10
                            testid="seed-counter"
                            label="Random seed"
                        />
                    </span>
                    <span class="field">
                        <span class="field-label">"Height cm"</span>
                        <RollingCounter
                            value=height_cm
                            min=100
                            max=250
                            cols=int_cols(3)
                            step=1
                            hold_step=10
                            testid="height-counter"
                            label="Body height in centimeters"
                        />
                    </span>
                    <span class="field field-slider">
                        <span class="field-label">"Variation %"</span>
                        <WakeSlider
                            value=variation_pct
                            min=0
                            max=80
                            bars=28
                            wake=60
                            unit="%"
                            testid="wake-slider"
                            label="Speed variation percent"
                        />
                    </span>
                </div>
                <div class="row settings-footer">
                    <div class="cadence-group">
                        <span class="calc-result">
                            {move || match cadence_calc.get() {
                                Some((cadence, stride)) => {
                                    format!("Estimate {cadence} steps/min · stride {stride:.2} m")
                                }
                                None => "—".to_owned(),
                            }}
                        </span>
                        <input
                            type="text"
                            class="cadence-input"
                            placeholder="custom steps/min"
                            data-testid="manual-cadence"
                            bind:value=(manual_cadence, set_manual_cadence)
                        />
                        <button
                            class="secondary"
                            data-testid="apply-cadence"
                            on:click=do_apply_cadence
                            disabled=move || busy.get()
                        >
                            "Apply cadence"
                        </button>
                        <Show when=move || busy.get()>
                            <span class="muted small">"Writing…"</span>
                        </Show>
                    </div>
                    <div class="settings-apply-group">
                        <Show when=move || is_playing.get()>
                            <span class="muted small">"Applying while playing pauses and resumes automatically"</span>
                        </Show>
                        <button
                            class="primary"
                            data-testid="apply-settings"
                            on:click=do_apply_settings
                            disabled=move || busy.get() || settings_applying.get()
                        >
                            {move || if settings_applying.get() { "Applying…" } else { "Apply settings" }}
                        </button>
                    </div>
                </div>
            </div>

            <NoteOk note=card_note />
            <ErrNote error=card_error />
        </article>
    }
}

// ---------- Route editor ----------

const MAX_DRAFT_POINTS: usize = 10_000;

fn draft_key(device_key: &str) -> String {
    format!("runst-draft-v1:{device_key}")
}

/// Loads and validates a persisted route draft: `points` must be a JSON array
/// with <= 10,000 finite coordinates within `|lat| <= 85` and `|lng| <= 180`.
fn read_draft(device_key: &str) -> Option<(Vec<PointData>, String)> {
    let storage = web_sys::window()?.local_storage().ok()??;
    let raw = storage.get_item(&draft_key(device_key)).ok()??;
    let value: Value = serde_json::from_str(&raw).ok()?;
    let entries = value.get("points")?.as_array()?;
    if entries.len() > MAX_DRAFT_POINTS {
        return None;
    }
    let mut points = Vec::with_capacity(entries.len());
    for entry in entries {
        let lat = entry.get("lat")?.as_f64()?;
        let lng = entry.get("lng")?.as_f64()?;
        if !lat.is_finite() || !lng.is_finite() {
            return None;
        }
        if lat.abs() > 85.0 || lng.abs() > 180.0 {
            return None;
        }
        points.push(PointData { lat, lng });
    }
    let name = value
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    Some((points, name))
}

/// Persists route draft to localStorage, silently ignoring quota/privacy-mode errors.
fn save_draft(device_key: &str, points: &[PointData], name: &str) {
    let Some(storage) = web_sys::window().and_then(|window| window.local_storage().ok().flatten())
    else {
        return;
    };
    let payload = json!({"points": points, "name": name});
    if let Ok(text) = serde_json::to_string(&payload) {
        let _ = storage.set_item(&draft_key(device_key), &text);
    }
}

fn safe_filename(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.trim().chars() {
        if ch.is_alphanumeric() || matches!(ch, '-' | '_' | '.') {
            out.push(ch);
        } else if ch.is_whitespace() {
            out.push('_');
        }
    }
    if out.is_empty() {
        "route".to_owned()
    } else {
        out
    }
}

fn gpx_escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// Serializes route coordinates into a minimal GPX 1.1 track (backend parser reads lat/lon only).
fn gpx_text(name: &str, points: &[PointData]) -> String {
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(
        "<gpx version=\"1.1\" creator=\"joyrunst\" xmlns=\"http://www.topografix.com/GPX/1/1\">\n",
    );
    out.push_str(&format!(
        "  <trk><name>{}</name><trkseg>\n",
        gpx_escape(name)
    ));
    for point in points {
        out.push_str(&format!(
            "    <trkpt lat=\"{:.8}\" lon=\"{:.8}\"></trkpt>\n",
            point.lat, point.lng
        ));
    }
    out.push_str("  </trkseg></trk>\n</gpx>\n");
    out
}

fn download_text(filename: &str, mime: &str, text: &str) -> Result<(), String> {
    let window = web_sys::window().ok_or_else(|| "No window available".to_owned())?;
    let document = window
        .document()
        .ok_or_else(|| "No document available".to_owned())?;
    let parts = js_sys::Array::new();
    parts.push(&JsValue::from_str(text));
    let bag = web_sys::BlobPropertyBag::new();
    bag.set_type(mime);
    let blob = web_sys::Blob::new_with_str_sequence_and_options(parts.as_ref(), &bag)
        .map_err(|e| format!("Failed to create Blob: {e:?}"))?;
    let url = web_sys::Url::create_object_url_with_blob(&blob)
        .map_err(|e| format!("Failed to create download URL: {e:?}"))?;
    let anchor = document
        .create_element("a")
        .map_err(|e| format!("Failed to create download link: {e:?}"))?
        .dyn_into::<web_sys::HtmlAnchorElement>()
        .map_err(|_| "Unexpected download anchor element type".to_owned())?;
    anchor.set_href(&url);
    anchor.set_download(filename);
    anchor.click();
    let _ = web_sys::Url::revoke_object_url(&url);
    Ok(())
}

/// Outcome of attempting a native desktop file save before falling back to browser download.
enum SaveOutcome {
    /// Written to the returned filesystem path (Tauri desktop).
    Saved(String),
    /// User dismissed the native save dialog.
    Cancelled,
    /// Not running under Tauri; caller should fall back to `<a download>`.
    Unavailable,
}

/// Invokes the Tauri native save-as command. WebKitGTK ignores `a[download]`
/// blob URLs when wry has no download handler, so desktop exports write via IPC.
async fn save_via_tauri(filename: &str, content: &str) -> Result<SaveOutcome, String> {
    let Some(window) = web_sys::window() else {
        return Ok(SaveOutcome::Unavailable);
    };
    let tauri = js_sys::Reflect::get(&window, &JsValue::from_str("__TAURI__"))
        .map_err(|e| format!("Failed to read __TAURI__: {e:?}"))?;
    if tauri.is_undefined() || tauri.is_null() {
        return Ok(SaveOutcome::Unavailable);
    }
    let core = js_sys::Reflect::get(&tauri, &JsValue::from_str("core"))
        .map_err(|e| format!("Failed to read __TAURI__.core: {e:?}"))?;
    let invoke = js_sys::Reflect::get(&core, &JsValue::from_str("invoke"))
        .map_err(|e| format!("Failed to read invoke: {e:?}"))?;
    let invoke: js_sys::Function = invoke
        .dyn_into()
        .map_err(|_| "__TAURI__.core.invoke is not a function".to_owned())?;
    let args = js_sys::Object::new();
    for (key, value) in [("defaultName", filename), ("content", content)] {
        let _ = js_sys::Reflect::set(&args, &JsValue::from_str(key), &JsValue::from_str(value));
    }
    let promise = invoke
        .call2(&core, &JsValue::from_str("save_text_file"), args.as_ref())
        .map_err(|e| format!("Failed to invoke save command: {e:?}"))?;
    let promise: js_sys::Promise = promise
        .dyn_into()
        .map_err(|_| "Save command did not return a Promise".to_owned())?;
    let result = JsFuture::from(promise)
        .await
        .map_err(|e| format!("Save failed: {e:?}"))?;
    if let Some(path) = result.as_string() {
        Ok(SaveOutcome::Saved(path))
    } else {
        Ok(SaveOutcome::Cancelled)
    }
}

/// Draft storage key used when no session is selected, enabling offline/unbound editing.
const UNBOUND_DRAFT_KEY: &str = "__unbound__";

#[component]
fn MapPanel(
    fleet: RwSignal<Option<FleetData>>,
    fleet_error: RwSignal<Option<String>>,
    selected_key: RwSignal<Option<String>>,
    editing: RwSignal<bool>,
) -> impl IntoView {
    let div_id = "runst-map-main".to_owned();
    let points = RwSignal::new(Vec::<PointData>::new());
    let history = RwSignal::new(Vec::<Vec<PointData>>::new());
    let (name, set_name) = signal(String::new());
    let busy = RwSignal::new(false);
    let editor_error = RwSignal::new(None::<String>);
    let editor_note = RwSignal::new(None::<String>);
    let import_filename = RwSignal::new(None::<String>);
    let map_error = RwSignal::new(None::<String>);
    let tile_note = RwSignal::new(None::<String>);
    let online = RwSignal::new(true);
    let loading = RwSignal::new(false);

    // User-resized map height persisted in localStorage; 0 defers to CSS default.
    let map_height = RwSignal::new(read_map_height());
    let resize_handle_ref = NodeRef::<leptos::html::Div>::new();
    let resize_drag: RwSignal<Option<(f64, f64)>> = RwSignal::new(None); // (start_y, start_h)
    let on_resize_down = move |ev: leptos::ev::PointerEvent| {
        if let Some(el) = resize_handle_ref.get() {
            let _ = el.set_pointer_capture(ev.pointer_id());
        }
        let start_h = web_sys::window()
            .and_then(|window| window.document())
            .and_then(|document| document.get_element_by_id("runst-map-main"))
            .map(|el| el.get_bounding_client_rect().height())
            .unwrap_or(360.0);
        resize_drag.set(Some((f64::from(ev.client_y()), start_h)));
    };
    let on_resize_move = move |ev: leptos::ev::PointerEvent| {
        let Some((start_y, start_h)) = resize_drag.get_untracked() else {
            return;
        };
        let dy = f64::from(ev.client_y()) - start_y;
        let max_h = web_sys::window()
            .and_then(|window| window.inner_height().ok())
            .and_then(|viewport| viewport.as_f64())
            .map(|height| height * 0.7)
            .unwrap_or(800.0);
        let next = (start_h + dy).clamp(220.0, max_h.max(260.0));
        map_height.set(next as u32);
        // Notify Leaflet to recompute tile layout after container resize.
        let _ = map_call("invalidateSize", &[]);
    };
    let on_resize_up = move |ev: leptos::ev::PointerEvent| {
        if resize_drag.get_untracked().is_none() {
            return;
        }
        resize_drag.set(None);
        if let Some(el) = resize_handle_ref.get() {
            let _ = el.release_pointer_capture(ev.pointer_id());
        }
        store_map_height(map_height.get_untracked());
        let _ = map_call("invalidateSize", &[]);
    };

    // One-time map initialization; retries per frame until the container mounts.
    let init_id = div_id.clone();
    Effect::new(move |_| {
        init_map_when_ready(
            init_id.clone(),
            points,
            history,
            map_error,
            tile_note,
            online,
            editing,
            0,
        );
    });

    // Propagate edit/view mode from the shared App signal to map.js.
    Effect::new(move |_| map_set_mode(editing.get()));

    // Route hydration on session/mode switch: tracks `selected_key` and `editing`
    // while reading `fleet` untracked so 2s polling never clobbers an active draft.
    // View mode prefers the live session route over any stale local draft.
    Effect::new(move |_| {
        let key = selected_key.get();
        let editing = editing.get();
        let session_route = fleet.with_untracked(|data| {
            key.as_ref()
                .and_then(|key| find_session(data, key))
                .and_then(|session| session.status.route.clone())
        });
        let draft_key = key.clone().unwrap_or_else(|| UNBOUND_DRAFT_KEY.to_owned());
        let draft = read_draft(&draft_key);
        let (next_points, next_name) = match session_route {
            Some(route) if !editing => (route.points, route.name),
            _ => draft.unwrap_or_else(|| {
                // Keep canvas points intact on disconnect (`key -> None`) when no
                // unbound draft exists, so in-progress edits are not lost.
                if key.is_none() {
                    (points.get_untracked(), name.get_untracked())
                } else {
                    (Vec::new(), String::new())
                }
            }),
        };
        loading.set(true);
        points.set(next_points);
        set_name.set(next_name);
        history.set(Vec::new());
        loading.set(false);
        let _ = map_set_route_fit(&points.get_untracked());
    });

    // Sync live playback marker on every 2s fleet poll; clear when idle.
    Effect::new(move |_| {
        let key = selected_key.get();
        let current = fleet.with(|data| {
            key.as_ref()
                .and_then(|key| find_session(data, key))
                .and_then(|session| session.status.current.clone())
        });
        if let Some(point) = current {
            map_set_playback(point.lat, point.lng);
        } else {
            map_clear_playback();
        }
    });

    // Auto-save draft on point/name edits; suppressed during hydration to avoid
    // writing the previous session's points under the newly selected key.
    Effect::new(move |_| {
        let draft_points = points.get();
        let draft_name = name.get();
        if loading.get() {
            return;
        }
        let draft_key = selected_key
            .get_untracked()
            .unwrap_or_else(|| UNBOUND_DRAFT_KEY.to_owned());
        save_draft(&draft_key, &draft_points, &draft_name);
    });

    // Place search: pans viewport via `setView` without mutating route points.
    let (search_query, set_search_query) = signal(String::new());
    let search_busy = RwSignal::new(false);
    let search_error = RwSignal::new(None::<String>);
    let search_note = RwSignal::new(None::<String>);
    let search_results = RwSignal::new(Vec::<SearchResult>::new());
    let selected_result = RwSignal::new(None::<usize>);
    let position_busy = RwSignal::new(false);
    let position_note = RwSignal::new(None::<String>);

    let do_search = move || {
        if search_busy.get_untracked() {
            return;
        }
        let query = search_query.get_untracked().trim().to_owned();
        if query.is_empty() || query.chars().count() > 200 {
            search_error.set(Some("Enter a valid place".to_owned()));
            return;
        }
        search_busy.set(true);
        search_error.set(None);
        search_note.set(None);
        position_note.set(None);
        search_results.set(Vec::new());
        selected_result.set(None);
        spawn_local(async move {
            match post_value("/api/search", json!({"query": query}).to_string()).await {
                Ok(value) => {
                    search_busy.set(false);
                    let results: Vec<SearchResult> = value
                        .get("results")
                        .and_then(Value::as_array)
                        .map(|items| {
                            items
                                .iter()
                                .filter_map(|item| {
                                    serde_json::from_value::<SearchResult>(item.clone()).ok()
                                })
                                .filter(|result| {
                                    result.lat.is_finite()
                                        && result.lng.is_finite()
                                        && result.lat.abs() <= 90.0
                                        && result.lng.abs() <= 180.0
                                })
                                .take(5)
                                .collect()
                        })
                        .unwrap_or_default();
                    if results.is_empty() {
                        search_note.set(Some("No matching place.".to_owned()));
                    } else {
                        if let Some(first) = results.first() {
                            map_set_view(first.lat, first.lng, 16.0);
                        }
                        selected_result.set(Some(0));
                        search_results.set(results);
                    }
                }
                Err(e) => {
                    search_busy.set(false);
                    search_error.set(Some(e));
                }
            }
        });
    };

    let select_result = move |index: usize| {
        selected_result.set(Some(index));
        if let Some(result) = search_results.with_untracked(|results| results.get(index).cloned()) {
            map_set_view(result.lat, result.lng, 16.0);
        }
    };

    let do_position = move || {
        if position_busy.get_untracked() {
            return;
        }
        let Some(result) = selected_result
            .get_untracked()
            .and_then(|index| search_results.with_untracked(|results| results.get(index).cloned()))
        else {
            search_error.set(Some("Search and pick a place first".to_owned()));
            return;
        };
        let Some(key) = selected_key.get_untracked() else {
            search_error.set(Some("Connect/select a session first".to_owned()));
            return;
        };
        position_busy.set(true);
        search_error.set(None);
        position_note.set(None);
        spawn_local(async move {
            match post_value(
                &format!("/api/fleet/{key}/position"),
                json!({"lat": result.lat, "lng": result.lng}).to_string(),
            )
            .await
            {
                Ok(_) => {
                    position_busy.set(false);
                    position_note.set(Some(format!("Located to {}", result.name)));
                    refresh_fleet(fleet, fleet_error);
                }
                Err(e) => {
                    position_busy.set(false);
                    search_error.set(Some(e));
                }
            }
        });
    };

    let do_undo = move |_| {
        let mut previous = None;
        history.update(|stack| previous = stack.pop());
        if let Some(previous) = previous {
            points.set(previous);
            if let Err(e) = map_set_route(&points.get_untracked()) {
                editor_error.set(Some(e));
            }
            editor_note.set(None);
        }
    };

    let do_clear = move |_| {
        if !points.with_untracked(|route| route.is_empty()) {
            snapshot_route(points, history);
        }
        points.set(Vec::new());
        if let Err(e) = map_set_route(&[]) {
            editor_error.set(Some(e));
        }
        editor_note.set(None);
    };

    let do_save = move |_| {
        let route = points.get_untracked();
        if route.len() < 2 {
            editor_error.set(Some("Saving a route needs at least 2 points".to_owned()));
            return;
        }
        let Some(key) = selected_key.get_untracked() else {
            editor_error.set(Some("Connect/select a session first, then save".to_owned()));
            return;
        };
        let route_name = name.get_untracked();
        busy.set(true);
        editor_error.set(None);
        editor_note.set(None);
        spawn_local(async move {
            let body = json!({"points": route, "name": route_name}).to_string();
            match post_value(&format!("/api/fleet/{key}/route"), body).await {
                Ok(_) => {
                    busy.set(false);
                    editor_note.set(Some(format!("Saved to session {key}")));
                    refresh_fleet(fleet, fleet_error);
                }
                Err(e) => {
                    busy.set(false);
                    editor_error.set(Some(e));
                }
            }
        });
    };

    let do_export = move |_| {
        let route = points.get_untracked();
        if route.is_empty() {
            editor_error.set(Some("No points to export".to_owned()));
            return;
        }
        let route_name = name.get_untracked();
        // Avoid doubling `.gpx` when the route name came from an imported filename.
        let stem = safe_filename(&route_name);
        let stem = stem
            .strip_suffix(".gpx")
            .or_else(|| stem.strip_suffix(".GPX"))
            .unwrap_or(&stem);
        let filename = format!("{stem}.gpx");
        let document = gpx_text(&route_name, &route);
        // Prefer Tauri native Save-As on desktop (WebKitGTK drops blob downloads);
        // fall back to an anchor download in browser dev mode.
        spawn_local(async move {
            match save_via_tauri(&filename, &document).await {
                Ok(SaveOutcome::Saved(path)) => {
                    editor_error.set(None);
                    editor_note.set(Some(format!("Exported to {path}")));
                }
                Ok(SaveOutcome::Cancelled) => {
                    editor_error.set(None);
                    editor_note.set(Some("Export cancelled".to_owned()));
                }
                Ok(SaveOutcome::Unavailable) => {
                    match download_text(&filename, "application/gpx+xml", &document) {
                        Ok(()) => {
                            editor_error.set(None);
                            editor_note.set(Some(format!("Exported {filename}")));
                        }
                        Err(e) => editor_error.set(Some(e)),
                    }
                }
                Err(e) => editor_error.set(Some(e)),
            }
        });
    };

    let on_import = move |ev: leptos::ev::Event| {
        let Some(input) = ev
            .target()
            .and_then(|target| target.dyn_into::<web_sys::HtmlInputElement>().ok())
        else {
            return;
        };
        let Some(file) = input.files().and_then(|files| files.item(0)) else {
            return;
        };
        let file_name = file.name();
        // Reset native input so re-importing the same file still fires `change`.
        input.set_value("");
        import_filename.set(Some(file_name.clone()));
        let note_name = file_name.clone();
        busy.set(true);
        editor_error.set(None);
        editor_note.set(None);
        spawn_local(async move {
            let outcome: Result<ImportedRoute, String> = async {
                let text = match JsFuture::from(file.text()).await {
                    Ok(value) => value.as_string().unwrap_or_default(),
                    Err(e) => return Err(format!("Failed to read file: {e:?}")),
                };
                // Stateless GPX parse: works without an active session; saving pushes to the selected session.
                let value = post_value(
                    "/api/import",
                    json!({"gpx": text, "name": file_name}).to_string(),
                )
                .await?;
                serde_json::from_value(value)
                    .map_err(|e| format!("Failed to parse import response: {e}"))
            }
            .await;
            busy.set(false);
            match outcome {
                Ok(imported) => {
                    let imported_points: Vec<PointData> = imported
                        .points
                        .into_iter()
                        .map(|point| PointData {
                            lat: point.lat,
                            lng: point.lng,
                        })
                        .collect();
                    let count = imported_points.len();
                    snapshot_route(points, history);
                    points.set(imported_points);
                    set_name.set(imported.name);
                    if let Err(e) = map_set_route_fit(&points.get_untracked()) {
                        editor_error.set(Some(e));
                    } else {
                        editor_note.set(Some(format!(
                            "Loaded GPX ({note_name}, {count} pts) — save to push it to the session"
                        )));
                    }
                }
                Err(e) => editor_error.set(Some(e)),
            }
        });
    };

    view! {
        <section class="map-panel route-editor" data-testid="map-panel">
            <div class="row map-toolbar">
                <strong>"Route"</strong>
                <span class="muted small" data-testid="route-count">
                    {move || format!("{} pts", points.get().len())}
                </span>
                <span class="muted small">{move || format!("history {}", history.get().len())}</span>
                <Show when=move || selected_key.get().is_none()>
                    <span class="muted small">"unbound"</span>
                </Show>
                <span class="muted small map-hint map-toolbar-hint">
                    {move || {
                        if editing.get() {
                            "Edit mode: click to add · drag dots to move · right-click to remove"
                        } else {
                            "Read-only — click Edit route to add or drag points"
                        }
                    }}
                </span>
                <button
                    class="secondary map-toolbar-edit"
                    data-testid="map-edit"
                    on:click=move |_| editing.update(|value| *value = !*value)
                >
                    {move || if editing.get() { "Done editing" } else { "Edit route" }}
                </button>
            </div>

            <div
                class="map"
                id=div_id.clone()
                data-testid="map-canvas"
                style=move || {
                    let height = map_height.get();
                    (height > 0).then(|| format!("height:{height}px"))
                }
            ></div>

            <div
                class="map-resize-handle"
                node_ref=resize_handle_ref
                data-testid="map-resize-handle"
                title="Drag to resize the map"
                on:pointerdown=on_resize_down
                on:pointermove=on_resize_move
                on:pointerup=on_resize_up
                on:pointercancel=on_resize_up
            >
                <span class="grip"></span>
            </div>

            <Show when=move || map_error.get().is_some()>
                <p class="err small" data-testid="map-error">
                    {move || map_error.get().unwrap_or_default()}
                </p>
            </Show>
            <Show when=move || tile_note.get().is_some()>
                <p class="muted small" data-testid="tile-note">
                    {move || tile_note.get().unwrap_or_default()}
                </p>
            </Show>
            <Show when=move || !online.get()>
                <p class="warn small" data-testid="offline-note">
                    "Offline — showing loaded route; basemap may be missing"
                </p>
            </Show>

            <div class="row map-footer-bar">
                <div class="search-row">
                    <input
                        class="search-input"
                        data-testid="map-search"
                        type="text"
                        placeholder="Search place (Enter)"
                        bind:value=(search_query, set_search_query)
                        on:keydown=move |ev: leptos::ev::KeyboardEvent| {
                            if ev.key() == "Enter" {
                                do_search();
                            }
                        }
                    />
                    <button
                        class="secondary"
                        data-testid="map-search-button"
                        on:click=move |_| do_search()
                        disabled=move || search_busy.get()
                    >
                        {move || if search_busy.get() { "Searching…" } else { "Search" }}
                    </button>
                </div>
                <div class="map-route-actions">
                    <label>
                        "Route name "
                        <input
                            type="text"
                            placeholder="route"
                            data-testid="route-name"
                            bind:value=(name, set_name)
                        />
                    </label>
                    <button
                        class="primary"
                        data-testid="map-save"
                        on:click=do_save
                        disabled=move || {
                            busy.get() || points.get().len() < 2 || selected_key.get().is_none()
                        }
                    >
                        "Save to session"
                    </button>
                    <button
                        class="secondary"
                        data-testid="map-undo"
                        on:click=do_undo
                        disabled=move || history.get().is_empty()
                    >
                        "Undo"
                    </button>
                    <button
                        class="secondary"
                        data-testid="map-clear"
                        on:click=do_clear
                        disabled=move || points.get().is_empty()
                    >
                        "Clear"
                    </button>
                    <button
                        class="secondary"
                        data-testid="map-export"
                        on:click=do_export
                        disabled=move || points.get().is_empty()
                    >
                        "Export GPX"
                    </button>
                    <label class="file-button" data-testid="map-import-label">
                        "Import GPX"
                        <input
                            class="visually-hidden"
                            data-testid="map-import"
                            type="file"
                            accept=".gpx"
                            on:click=move |ev: leptos::ev::MouseEvent| {
                                if let Some(input) = ev
                                    .target()
                                    .and_then(|target| target.dyn_into::<web_sys::HtmlInputElement>().ok())
                                {
                                    input.set_value("");
                                }
                            }
                            on:change=on_import
                        />
                    </label>
                    <Show when=move || import_filename.get().is_some()>
                        <span class="file-name muted small" data-testid="map-file-name">
                            {move || import_filename.get().unwrap_or_default()}
                        </span>
                    </Show>
                </div>
            </div>
            <Show when=move || search_error.get().is_some()>
                <p class="err small">{move || search_error.get().unwrap_or_default()}</p>
            </Show>
            <Show when=move || search_note.get().is_some()>
                <p class="muted small">{move || search_note.get().unwrap_or_default()}</p>
            </Show>
            <Show when=move || !search_results.get().is_empty()>
                <div class="search-results-wrap">
                    <div class="row">
                        <span class="muted small">
                            {move || format!("Results ({})", search_results.get().len())}
                        </span>
                        <button
                            class="secondary"
                            data-testid="map-position"
                            on:click=move |_| do_position()
                            disabled=move || position_busy.get()
                        >
                            "Locate here"
                        </button>
                        <Show when=move || position_busy.get()>
                            <span class="muted small">"Locating…"</span>
                        </Show>
                    </div>
                    <ul class="search-results" data-testid="map-results">
                        {move || {
                            search_results
                                .get()
                                .into_iter()
                                .enumerate()
                                .map(|(index, result)| {
                                    view! {
                                        <li>
                                            <button
                                                class="search-item"
                                                class:selected=move || {
                                                    selected_result.get() == Some(index)
                                                }
                                                on:click=move |_| select_result(index)
                                            >
                                                {result.name.clone()}
                                            </button>
                                        </li>
                                    }
                                })
                                .collect_view()
                        }}
                    </ul>
                </div>
            </Show>
            <NoteOk note=position_note />

            <Show when=move || busy.get()>
                <span class="muted small">"Working…"</span>
            </Show>
            <Show when=move || editor_error.get().is_some()>
                <p class="err" data-testid="map-error-text">
                    {move || editor_error.get().unwrap_or_default()}
                </p>
            </Show>
            <Show when=move || selected_key.get().is_none()>
                <p class="muted small" data-testid="unbound-hint">
                    "No session selected — editing an unbound draft; connect/select a session to save"
                </p>
            </Show>
            <Show when=move || editor_note.get().is_some()>
                <p class="note-ok" data-testid="map-note">
                    {move || editor_note.get().unwrap_or_default()}
                </p>
            </Show>
        </section>
    }
}

// ---------- Device deduplication & persistence helpers ----------

/// Returns true if `udid` is a LAN TCP endpoint (`IPv4:port`).
fn is_wifi_udid(udid: &str) -> bool {
    udid.contains(':')
}

/// Looks up the registered LAN WiFi endpoint for a USB serial, if present.
fn serial_wifi(data: Option<&FleetData>, serial: &str) -> Option<String> {
    data.and_then(|data| {
        data.registry
            .iter()
            .find(|row| row.serial == serial && !row.wifi.is_empty())
            .map(|row| row.wifi.clone())
    })
}

/// Extracts hardware serial from an mDNS UDID such as `adb-<serial>-<suffix>._adb-tls-connect._tcp`.
fn mdns_serial(udid: &str) -> Option<String> {
    let rest = udid.strip_prefix("adb-")?;
    let body = rest.split("._adb").next()?;
    let dash = body.rfind('-')?;
    let serial = &body[..dash];
    (!serial.is_empty()).then(|| serial.to_owned())
}

/// Resolves an mDNS UDID to its discovered `adb mdns services` address by service name.
fn mdns_address(data: Option<&FleetData>, udid: &str) -> Option<String> {
    data.and_then(|data| {
        data.wifi
            .iter()
            .find(|service| service.name == udid)
            .map(|service| service.address.clone())
    })
}

/// Resolves a device's LAN address: direct IP UDID, registry lookup by USB serial,
/// or reverse lookup from mDNS service announcements.
fn device_ip(data: Option<&FleetData>, udid: &str) -> Option<String> {
    if is_wifi_udid(udid) {
        return Some(udid.to_owned());
    }
    if let Some(wifi) = serial_wifi(data, udid) {
        return Some(wifi);
    }
    mdns_address(data, udid)
}

/// Deduplicates discovered devices so one physical handset (USB + WiFi + mDNS)
/// renders a single card, preferring the LAN `IPv4:port` transport when available.
fn dedupe_devices(data: Option<&FleetData>) -> Vec<DiscoveredDevice> {
    let Some(data) = data else {
        return Vec::new();
    };
    let mut chosen: std::collections::BTreeMap<String, DiscoveredDevice> =
        std::collections::BTreeMap::new();
    for device in &data.discovered {
        // One handset can surface simultaneously as IP, mDNS, and USB UDIDs;
        // the `get-serialno` physical serial is the canonical merge key.
        let canonical = if let Some(serial) = device
            .serial
            .as_deref()
            .map(str::trim)
            .filter(|serial| !serial.is_empty())
        {
            format!("phys:{serial}")
        } else {
            match device_ip(Some(data), &device.udid) {
                Some(ip) => format!("ip:{ip}"),
                None => match mdns_serial(&device.udid) {
                    Some(serial) => format!("serial:{serial}"),
                    None => format!("serial:{}", device.udid),
                },
            }
        };
        let entry = chosen.entry(canonical).or_insert_with(|| device.clone());
        // Prefer the LAN IPv4:port card as the canonical representation.
        if !is_wifi_udid(&entry.udid) && is_wifi_udid(&device.udid) {
            *entry = device.clone();
        }
    }
    chosen.into_values().collect()
}

/// Deduplicates wireless debugging services per address (`connect` > `legacy` > other).
/// Suppresses connect services already present in `discovered`; keeps pairing entries.
fn dedupe_wifi(data: Option<&FleetData>) -> Vec<WifiService> {
    let Some(data) = data else {
        return Vec::new();
    };
    let device_ips: Vec<String> = data
        .discovered
        .iter()
        .filter(|device| is_wifi_udid(&device.udid))
        .map(|device| device.udid.clone())
        .collect();
    let rank = |kind: &str| if kind == "connect" { 0 } else { 1 };
    let mut out: Vec<WifiService> = Vec::new();
    for service in &data.wifi {
        if service.kind != "pairing" {
            if device_ips.contains(&service.address) {
                continue;
            }
            if let Some(existing) = out.iter_mut().find(|s| s.address == service.address) {
                if rank(&service.kind) < rank(&existing.kind) {
                    *existing = service.clone();
                }
                continue;
            }
        }
        out.push(service.clone());
    }
    out
}

/// Reads persisted map panel height in px (`joyrunst-map-h`, falling back to legacy
/// `runst-map-h`); 0 defers to the CSS default (45vh).
fn read_map_height() -> u32 {
    web_sys::window()
        .and_then(|window| window.local_storage().ok().flatten())
        .and_then(|storage| {
            storage
                .get_item("joyrunst-map-h")
                .ok()
                .flatten()
                .or_else(|| storage.get_item("runst-map-h").ok().flatten())
        })
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|height| (220..=2000).contains(height))
        .unwrap_or(0)
}

fn store_map_height(height: u32) {
    if let Some(storage) =
        web_sys::window().and_then(|window| window.local_storage().ok().flatten())
    {
        let _ = storage.set_item("joyrunst-map-h", &height.to_string());
    }
}

fn stored_height() -> String {
    web_sys::window()
        .and_then(|window| window.local_storage().ok().flatten())
        .and_then(|storage| storage.get_item("runst_height_cm").ok().flatten())
        .filter(|value| value.parse::<f64>().is_ok_and(|height| height > 0.0))
        .unwrap_or_else(|| "175".to_owned())
}

fn store_height(value: &str) {
    if value.parse::<f64>().is_ok_and(|height| height > 0.0)
        && let Some(storage) =
            web_sys::window().and_then(|window| window.local_storage().ok().flatten())
    {
        let _ = storage.set_item("runst_height_cm", value);
    }
}

/// Converts speed (km/h) to `m:ss` pace text (e.g. `"5:30"` = 5m30s per km).
#[cfg(test)]
fn pace_from_speed(speed_kmh: f64) -> String {
    if !speed_kmh.is_finite() || speed_kmh <= 0.0 {
        return String::new();
    }
    let seconds = (3600.0 / speed_kmh).round().max(1.0) as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// Parses pace text into seconds/km; accepts `5:30`, `5'30"`, or decimal minutes (`5.5`).
#[cfg(test)]
fn parse_pace(text: &str) -> Option<f64> {
    let normalized = text.trim().replace(['\'', '"'], ":");
    let normalized = normalized.trim_matches(':');
    let parts: Vec<&str> = normalized.split(':').collect();
    match parts.as_slice() {
        [minutes] => minutes
            .parse::<f64>()
            .ok()
            .filter(|value| value.is_finite() && *value > 0.0)
            .map(|minutes| minutes * 60.0),
        [minutes, seconds] => {
            let minutes = minutes.parse::<f64>().ok()?;
            let seconds = seconds.parse::<f64>().ok()?;
            let total = minutes * 60.0 + seconds;
            (total.is_finite() && total > 0.0).then_some(total)
        }
        _ => None,
    }
}

// ---------- Registry editor ----------

fn update_registry_field(
    event: leptos::ev::Event,
    id: u64,
    dirty: RwSignal<bool>,
    rows: RwSignal<Vec<RegistryEditRow>>,
    field: fn(&mut RegistryEditRow) -> &mut String,
) {
    let value = event_target_value(&event);
    dirty.set(true);
    rows.update(|rows| {
        if let Some(row) = rows.iter_mut().find(|row| row.id == id) {
            *field(row) = value;
        }
    });
}

#[component]
fn RegistryEditor(
    fleet: RwSignal<Option<FleetData>>,
    fleet_error: RwSignal<Option<String>>,
) -> impl IntoView {
    let edit_rows = RwSignal::new(Vec::<RegistryEditRow>::new());
    let dirty = RwSignal::new(false);
    let loaded = RwSignal::new(false);
    let next_id = RwSignal::new(1u64);
    let saving = RwSignal::new(false);
    let save_error = RwSignal::new(None::<String>);
    let save_note = RwSignal::new(None::<String>);

    let alloc_id = move || {
        let id = next_id.get_untracked();
        next_id.set(id + 1);
        id
    };

    // Hydrate once on initial fleet load so polling never overwrites edits; saves rebuild the buffer.
    Effect::new(move |_| {
        if loaded.get() {
            return;
        }
        let Some(rows) = fleet.with(|data| data.as_ref().map(|data| data.registry.clone())) else {
            return;
        };
        let mut built = Vec::with_capacity(rows.len());
        for row in &rows {
            built.push(RegistryEditRow::from_source(row, alloc_id()));
        }
        edit_rows.set(built);
        loaded.set(true);
    });

    let do_add = move |_| {
        let max_port = edit_rows.with_untracked(|rows| {
            rows.iter()
                .filter_map(|row| row.port.trim().parse::<u16>().ok())
                .max()
                .unwrap_or(8763)
        });
        let port = max_port.saturating_add(1).max(8764);
        let id = next_id.get_untracked();
        next_id.set(id + 1);
        edit_rows.update(|rows| rows.push(RegistryEditRow::new_row(id, port)));
        dirty.set(true);
        save_note.set(None);
    };

    let remove_row = move |id: u64| {
        edit_rows.update(|rows| rows.retain(|row| row.id != id));
        dirty.set(true);
        save_note.set(None);
    };

    let do_save = move |_| {
        let rows = edit_rows.get_untracked();
        let mut devices = serde_json::Map::new();
        let mut seen: HashSet<String> = HashSet::new();
        for (index, row) in rows.iter().enumerate() {
            let line = index + 1;
            let alias = row.alias.trim();
            if alias.is_empty() {
                save_error.set(Some(format!("row {line}: alias is empty")));
                return;
            }
            if alias.starts_with('_') {
                save_error.set(Some(format!(
                    "row {line}: alias cannot start with _ (reserved)"
                )));
                return;
            }
            if !seen.insert(alias.to_owned()) {
                save_error.set(Some(format!("duplicate alias: {alias}")));
                return;
            }
            let port: u16 = match row.port.trim().parse() {
                Ok(port) if port > 0 => port,
                _ => {
                    save_error.set(Some(format!("row {line}: invalid port (1..65535)")));
                    return;
                }
            };
            let cadence: u32 = match row.cadence.trim().parse() {
                Ok(cadence) => cadence,
                Err(_) => {
                    save_error.set(Some(format!("row {line}: invalid cadence")));
                    return;
                }
            };
            let speed_kmh: f64 = match row.speed_kmh.trim().parse::<f64>() {
                Ok(speed) if speed.is_finite() && speed > 0.0 => speed,
                _ => {
                    save_error.set(Some(format!("row {line}: invalid speed_kmh")));
                    return;
                }
            };
            let mode = row.mode.trim();
            if !matches!(mode, "testprovider" | "settings" | "auto") {
                save_error.set(Some(format!("row {line}: invalid mode")));
                return;
            }
            devices.insert(
                alias.to_owned(),
                json!({
                    "serial": row.serial.trim(),
                    "wifi": row.wifi.trim(),
                    "port": port,
                    "mode": mode,
                    "cadence": cadence,
                    "speed_kmh": speed_kmh,
                    "face": row.face.trim(),
                    "jrdevice": row.jrdevice.trim(),
                }),
            );
        }

        let body = json!({"devices": Value::Object(devices)}).to_string();
        saving.set(true);
        save_error.set(None);
        save_note.set(None);
        spawn_local(async move {
            match post_value("/api/registry", body).await {
                Ok(value) => {
                    saving.set(false);
                    // Rebuild buffer immediately from server-normalized devices without waiting for next poll.
                    if let Some(devices) = value.get("devices").and_then(Value::as_object) {
                        let mut built: Vec<RegistryEditRow> = Vec::with_capacity(devices.len());
                        for (alias, entry) in devices {
                            let Ok(mut row) = serde_json::from_value::<RegistryRow>(entry.clone())
                            else {
                                continue;
                            };
                            row.alias = alias.clone();
                            let id = next_id.get_untracked();
                            next_id.set(id + 1);
                            built.push(RegistryEditRow::from_source(&row, id));
                        }
                        edit_rows.set(built);
                    }
                    dirty.set(false);
                    save_note.set(Some("Registry saved (backend keeps a backup)".to_owned()));
                    refresh_fleet(fleet, fleet_error);
                }
                Err(e) => {
                    saving.set(false);
                    save_error.set(Some(e));
                }
            }
        });
    };

    view! {
        <div class="table-scroll">
            <table class="reg-table">
                <thead>
                    <tr>
                        <th>"alias"</th>
                        <th>"serial"</th>
                        <th>"wifi"</th>
                        <th>"port"</th>
                        <th>"mode"</th>
                        <th>"cadence"</th>
                        <th>"speed_kmh"</th>
                        <th>"face"</th>
                        <th>"jrdevice"</th>
                        <th>"Actions"</th>
                    </tr>
                </thead>
                <tbody>
                    <For
                        each=move || edit_rows.get()
                        key=|row| row.id
                        children=move |row| {
                            let id = row.id;
                            let alias_editable = row.is_new;
                            let mode = row.mode.clone();
                            let selected_tp = mode == "testprovider";
                            let selected_settings = mode == "settings";
                            let selected_auto = mode == "auto";
                            view! {
                                <tr>
                                    <td>
                                        {if alias_editable {
                                            view! {
                                                <input
                                                    class="reg-input mono"
                                                    value=row.alias.clone()
                                                    on:input=move |ev| update_registry_field(
                                                        ev, id, dirty, edit_rows, |row| &mut row.alias,
                                                    )
                                                />
                                            }
                                                .into_any()
                                        } else {
                                            view! { <span class="mono">{row.alias.clone()}</span> }
                                                .into_any()
                                        }}
                                    </td>
                                    <td>
                                        <input
                                            class="reg-input mono"
                                            value=row.serial.clone()
                                            on:input=move |ev| update_registry_field(
                                                ev, id, dirty, edit_rows, |row| &mut row.serial,
                                            )
                                        />
                                    </td>
                                    <td>
                                        <input
                                            class="reg-input mono"
                                            value=row.wifi.clone()
                                            on:input=move |ev| update_registry_field(
                                                ev, id, dirty, edit_rows, |row| &mut row.wifi,
                                            )
                                        />
                                    </td>
                                    <td>
                                        <input
                                            type="number"
                                            value=row.port.clone()
                                            on:input=move |ev| update_registry_field(
                                                ev, id, dirty, edit_rows, |row| &mut row.port,
                                            )
                                        />
                                    </td>
                                    <td>
                                        <select on:change=move |ev| update_registry_field(
                                            ev, id, dirty, edit_rows, |row| &mut row.mode,
                                        )>
                                            <option value="testprovider" selected=selected_tp>
                                                "testprovider"
                                            </option>
                                            <option value="settings" selected=selected_settings>
                                                "settings"
                                            </option>
                                            <option value="auto" selected=selected_auto>
                                                "auto"
                                            </option>
                                        </select>
                                    </td>
                                    <td>
                                        <input
                                            type="number"
                                            value=row.cadence.clone()
                                            on:input=move |ev| update_registry_field(
                                                ev, id, dirty, edit_rows, |row| &mut row.cadence,
                                            )
                                        />
                                    </td>
                                    <td>
                                        <input
                                            type="number"
                                            step="0.01"
                                            value=row.speed_kmh.clone()
                                            on:input=move |ev| update_registry_field(
                                                ev, id, dirty, edit_rows, |row| &mut row.speed_kmh,
                                            )
                                        />
                                    </td>
                                    <td>
                                        <input
                                            class="reg-input mono"
                                            value=row.face.clone()
                                            on:input=move |ev| update_registry_field(
                                                ev, id, dirty, edit_rows, |row| &mut row.face,
                                            )
                                        />
                                    </td>
                                    <td>
                                        <input
                                            class="reg-input mono"
                                            value=row.jrdevice.clone()
                                            on:input=move |ev| update_registry_field(
                                                ev, id, dirty, edit_rows, |row| &mut row.jrdevice,
                                            )
                                        />
                                    </td>
                                    <td class="actions">
                                        <button
                                            class="danger"
                                            on:click=move |_| remove_row(id)
                                        >
                                            "Delete"
                                        </button>
                                    </td>
                                </tr>
                            }
                        }
                    />
                </tbody>
            </table>
        </div>

        <div class="controls">
            <button class="secondary" on:click=do_add disabled=move || saving.get()>
                "Add row"
            </button>
            <button on:click=do_save disabled=move || saving.get()>
                "Save registry"
            </button>
            <Show when=move || saving.get()>
                <span class="muted small">"Saving…"</span>
            </Show>
            <Show when=move || dirty.get()>
                <span class="muted small">"Unsaved changes"</span>
            </Show>
            <span class="muted small">{move || format!("{} rows", edit_rows.get().len())}</span>
        </div>

        <ErrNote error=save_error />
        <NoteOk note=save_note />
    }
}

// ---------- Discovered device cards ----------

/// Wireless ADB card — renders pairing-code input for `pairing` and direct connect for `connect`/`legacy`.
#[component]
fn WifiCard(
    service: WifiService,
    fleet: RwSignal<Option<FleetData>>,
    fleet_error: RwSignal<Option<String>>,
) -> impl IntoView {
    let kind = service.kind.clone();
    let name = service.name.clone();
    let address = service.address.clone();
    // Both `connect` (_adb-tls-connect) and `legacy` (_adb) accept direct `adb connect`.
    let is_pairing = kind == "pairing";
    let is_connect = kind == "connect" || kind == "legacy";
    // `StoredValue` is `Copy`, allowing `<Show>` children closures (`Fn`) to capture `address`.
    let addr_sv = StoredValue::new(address);

    let (code, set_code) = signal(String::new());
    let busy = RwSignal::new(false);
    let card_error = RwSignal::new(None::<String>);
    let card_note = RwSignal::new(None::<String>);

    let do_connect = move |_| {
        let body = json!({"platform": "android", "address": addr_sv.get_value()}).to_string();
        busy.set(true);
        card_error.set(None);
        card_note.set(None);
        spawn_local(async move {
            let result = post_value("/api/fleet/connect", body).await;
            busy.set(false);
            match result {
                Ok(_) => {
                    card_error.set(None);
                    card_note.set(Some("Connected ✓ — session created".to_owned()));
                    refresh_fleet(fleet, fleet_error);
                }
                Err(e) => card_error.set(Some(e)),
            }
        });
    };

    let do_pair = move |_| {
        let body =
            json!({"address": addr_sv.get_value(), "code": code.get_untracked()}).to_string();
        busy.set(true);
        card_error.set(None);
        card_note.set(None);
        spawn_local(async move {
            let result = post_value("/api/fleet/pair", body).await;
            busy.set(false);
            match result {
                Ok(_) => {
                    card_error.set(None);
                    card_note.set(Some(
                        "Paired ✓ — onboard the device above to connect".to_owned(),
                    ));
                    refresh_fleet(fleet, fleet_error);
                }
                Err(e) => card_error.set(Some(e)),
            }
        });
    };

    view! {
        <article class="card">
            <div class="card-head">
                <strong class="mono">{name}</strong>
                <span class="badge">{kind}</span>
                <span class="muted mono">{addr_sv.get_value()}</span>
            </div>
            <Show when=move || is_pairing>
                <div class="controls">
                    <input
                        placeholder="6-digit pairing code"
                        prop:value=move || code.get()
                        on:input=move |ev| set_code.set(event_target_value(&ev))
                    />
                    <button on:click=do_pair disabled=move || busy.get()>"Pair"</button>
                </div>
            </Show>
            <Show when=move || is_connect>
                <div class="controls">
                    <button on:click=do_connect disabled=move || busy.get()>"Connect"</button>
                </div>
            </Show>
            <NoteOk note=card_note />
            <ErrNote error=card_error />
        </article>
    }
}

#[component]
fn DeviceCard(
    device: DiscoveredDevice,
    fleet: RwSignal<Option<FleetData>>,
    fleet_error: RwSignal<Option<String>>,
) -> impl IntoView {
    let udid = device.udid;
    let platform = if device.platform.is_empty() {
        "android".to_owned()
    } else {
        device.platform
    };
    let kind = device.kind;
    let device_serial = device.serial.clone();

    let device_error = RwSignal::new(None::<String>);
    let device_note = RwSignal::new(None::<String>);
    let steps = RwSignal::new(Vec::<StepInfo>::new());
    let manual = RwSignal::new(Vec::<String>::new());
    let done = RwSignal::new(false);
    let busy = RwSignal::new(false);

    // Prefer LAN IPv4:port as display title (direct IP UDID, registry WiFi, or mDNS reverse lookup).
    let display = Signal::derive({
        let udid = udid.clone();
        move || fleet.with(|data| device_ip(data.as_ref(), &udid).unwrap_or_else(|| udid.clone()))
    });

    // Single onboarding entrypoint runs the full check/install/grant/register/connect pipeline.
    // Subtitle shows the physical serial (for IP/mDNS cards) or raw UDID when display resolved to an IP.
    let subtitle = Signal::derive({
        let udid = udid.clone();
        move || {
            let serial = device_serial
                .as_deref()
                .map(str::trim)
                .filter(|serial| !serial.is_empty());
            match serial {
                Some(serial) if serial != udid => Some(serial.to_owned()),
                _ => {
                    let display = display.get_untracked();
                    (display != udid).then(|| udid.clone())
                }
            }
        }
    });

    let do_onboard = {
        let udid = udid.clone();
        move |_| {
            let body = json!({"serial": udid.clone()}).to_string();
            busy.set(true);
            device_error.set(None);
            device_note.set(None);
            steps.set(Vec::new());
            manual.set(Vec::new());
            done.set(false);
            spawn_local(async move {
                let result = post_value("/api/fleet/onboard", body).await;
                busy.set(false);
                match result {
                    Ok(v) => {
                        match serde_json::from_value::<OnboardResult>(v) {
                            Ok(r) => {
                                steps.set(r.steps);
                                manual.set(r.manual.unwrap_or_default());
                                done.set(r.done);
                                device_note.set(Some(if r.done {
                                    "Onboarded ✓ — session created".to_owned()
                                } else {
                                    "Onboarded — manual steps below".to_owned()
                                }));
                            }
                            Err(e) => device_error
                                .set(Some(format!("Failed to parse onboard response: {e}"))),
                        }
                        refresh_fleet(fleet, fleet_error);
                    }
                    Err(e) => device_error.set(Some(e)),
                }
            });
        }
    };

    view! {
        <article class="card device-card">
            <div class="device-card-head">
                <code class="mono device-card-id">{move || display.get()}</code>
                <span class="badge">{kind.clone()}</span>
            </div>
            <div class="device-card-meta muted small">
                <span>{platform.clone()}</span>
                <Show when=move || subtitle.get().is_some()>
                    <span class="mono">{" · "}{move || subtitle.get().unwrap_or_default()}</span>
                </Show>
            </div>

            <div class="device-card-actions">
                <button class="primary device-onboard-btn" on:click=do_onboard disabled=move || busy.get()>
                    <svg class="ui-ico" width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round" aria-hidden="true">
                        <path d="M12 22v-5" />
                        <path d="M9 8V2" />
                        <path d="M15 8V2" />
                        <path d="M18 8v5a4 4 0 0 1-4 4h-4a4 4 0 0 1-4-4V8Z" />
                    </svg>
                    <span>"Onboard"</span>
                </button>
                <Show when=move || busy.get()>
                    <span class="muted small">"Working…"</span>
                </Show>
            </div>

            <NoteOk note=device_note />

            <Show when=move || !steps.get().is_empty() || done.get()>
                <div class="steps-box steps-box-rail">
                    <div class="steps-box-head">
                        <span class="steps-box-title">
                            {move || {
                                let list = steps.get();
                                let ok = list.iter().filter(|s| s.ok).count();
                                if list.is_empty() {
                                    "Onboard complete".to_owned()
                                } else {
                                    format!("Onboard · {ok}/{} ok", list.len())
                                }
                            }}
                        </span>
                        <button
                            type="button"
                            class="secondary steps-dismiss"
                            on:click=move |_| {
                                steps.set(Vec::new());
                                manual.set(Vec::new());
                                done.set(false);
                                device_note.set(None);
                            }
                        >
                            "Hide"
                        </button>
                    </div>
                    <StepList steps=steps />
                </div>
            </Show>

            <Show when=move || !manual.get().is_empty()>
                <div class="warn">
                    <strong>"Manual steps:"</strong>
                    <ul>
                        {move || {
                            manual
                                .get()
                                .into_iter()
                                .map(|m| view! { <li>{m}</li> })
                                .collect_view()
                        }}
                    </ul>
                </div>
            </Show>

            <ErrNote error=device_error />
        </article>
    }
}

#[cfg(test)]
mod pace_tests {
    use super::{pace_from_speed, parse_pace};

    #[test]
    fn pace_round_trips_common_formats() {
        assert_eq!(pace_from_speed(5.0), "12:00");
        assert_eq!(pace_from_speed(3600.0 / 330.0), "5:30");
        assert_eq!(parse_pace("5:30"), Some(330.0));
        assert_eq!(parse_pace("5'30\""), Some(330.0));
        assert_eq!(parse_pace("5.5"), Some(330.0));
        assert_eq!(parse_pace("12:00"), Some(720.0));
    }

    #[test]
    fn pace_rejects_invalid_input() {
        assert_eq!(parse_pace(""), None);
        assert_eq!(parse_pace("abc"), None);
        assert_eq!(parse_pace("0:00"), None);
        assert_eq!(parse_pace("1:2:3"), None);
    }
}
