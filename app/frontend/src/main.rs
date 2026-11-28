//! runst 前端 (Leptos 0.8 CSR) — M2 多设备 fleet 视图。
//!
//! 数据面: 每 2s 轮询 `GET /api/fleet`; 控制面: `POST /api/fleet/*`。
//! 失败语义沿用 M1: 响应含顶层 `error` 键即失败。后端不可达时保留上次数据,
//! 顶部横幅提示并继续重试。布局美化留 M4。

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

// ---------- 契约类型 (宽松解析: 未知字段忽略, 缺省字段回落) ----------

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
    /// 物理序列号 (`get-serialno`; 未解析完成前为空)。
    #[serde(default)]
    serial: Option<String>,
}

/// 登记表行 — 与 jr-registry `DeviceEntry` 对齐 (M3 起可编辑)。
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

/// 登记表编辑缓冲行: 全部字段用 String 承接 input 内容, `id` 作为稳定 key
/// (每次整表重载分配新 id, 触发输入框以新初值重建)。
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

/// 一键流水线响应 — 200 `{ok, steps}` / 409 `{error, confirm_required}`。
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct PipelineResult {
    ok: Option<bool>,
    steps: Vec<StepInfo>,
    error: Option<String>,
    confirm_required: Option<bool>,
}

/// `GET /api/fleet/{key}/device-log` 响应。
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

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct FleetData {
    active: Option<String>,
    sessions: Vec<SessionInfo>,
    discovered: Vec<DiscoveredDevice>,
    wifi: Vec<WifiService>,
    registry: Vec<RegistryRow>,
    guards: HashMap<String, GuardInfo>,
}

/// 无线调试 mDNS 服务 (adb mdns services)。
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

/// `POST /api/search` 结果项 (最多 5 条, name ≤300 字符)。
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct SearchResult {
    name: String,
    lat: f64,
    lng: f64,
}

// ---------- 查询辅助 ----------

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

#[allow(dead_code)] // guard-start/stop API 仍在, UI 已移除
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

// ---------- HTTP: 契约语义 ----------

fn error_text(v: &Value) -> Option<String> {
    match v.get("error") {
        // RS status DTO 的 error 字段无错时为 null — 不是错误。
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

/// POST → JSON。顶层含 `error` 键即失败 (M1 post_json 语义)。
/// 手写 base64 (wasm 侧无第三方依赖; 人脸上传需要)。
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

/// POST → (status, JSON)。网络/解析失败视为 Err; 非 2xx 但 body 是 JSON 时
/// 仍返回 status 供流水线识别 409 `confirm_required`。顶层 `error` 不在这里裁决。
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

/// GET → JSON (顶层 `error` 键即失败)。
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
        format!("响应解析失败: {e} (body: {snippet})")
    })?;
    if let Some(e) = error_text(&value) {
        return Err(e);
    }
    Ok(value)
}

/// POST → JSON。顶层含 `error` 键即失败 (M1 post_json 语义)。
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

#[allow(clippy::too_many_arguments)] // 信号组参数展开比打包 struct 更直观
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

#[allow(dead_code, clippy::too_many_arguments)] // guard-start/stop API 仍在, UI 已移除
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

/// 成功提示条 — 统一 note-ok 样式与空态隐藏 (全站 ~8 处共用)。
#[component]
fn NoteOk(note: RwSignal<Option<String>>) -> impl IntoView {
    view! {
        <Show when=move || note.get().is_some()>
            <p class="note-ok">{move || note.get().unwrap_or_default()}</p>
        </Show>
    }
}

/// 失败提示条 — 统一 err 样式与空态隐藏。
#[component]
fn ErrNote(error: RwSignal<Option<String>>) -> impl IntoView {
    view! {
        <Show when=move || error.get().is_some()>
            <p class="err">{move || error.get().unwrap_or_default()}</p>
        </Show>
    }
}

/// 流水线/预检步骤列表 — pipeline 与设备卡共用同一渲染 (✔/✘ + mono + detail)。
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

/// 一键流水线 (run / stop-pipeline): 409 或 confirm_required → window.confirm
/// 后带 `{confirm:true}` 重试; 结果 steps 原样展示。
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

// ---------- Leaflet JS 桥 (map.js) ----------

/// 取 globalThis.RunstMap (map.js 挂载)。
fn map_api() -> Result<JsValue, String> {
    let api = js_sys::Reflect::get(&js_sys::global(), &JsValue::from_str("RunstMap"))
        .map_err(|e| format!("读取 RunstMap 失败: {e:?}"))?;
    if api.is_undefined() || api.is_null() {
        return Err("map.js 未加载 (window.RunstMap 不存在)".to_owned());
    }
    Ok(api)
}

fn map_function(name: &str) -> Result<(JsValue, js_sys::Function), String> {
    let api = map_api()?;
    let value = js_sys::Reflect::get(&api, &JsValue::from_str(name))
        .map_err(|e| format!("读取 RunstMap.{name} 失败: {e:?}"))?;
    let function = value
        .dyn_into::<js_sys::Function>()
        .map_err(|_| format!("RunstMap.{name} 不是函数"))?;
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
        .map_err(|e| format!("RunstMap.{name} 调用失败: {e:?}"))
}

fn map_set_route(points: &[PointData]) -> Result<(), String> {
    map_set_route_inner(points, false)
}

/// 渲染路线并缩放到可见范围 (初始化/导入/打开编辑器时用; 编辑动作不缩放)。
fn map_set_route_fit(points: &[PointData]) -> Result<(), String> {
    map_set_route_inner(points, true)
}

fn map_set_route_inner(points: &[PointData], fit: bool) -> Result<(), String> {
    let encoded = serde_json::to_string(points).map_err(|e| format!("路线序列化失败: {e}"))?;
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

/// 等待容器挂载后调用 RunstMap.init; 回调通过 Closure::into_js_value 交给 JS
/// (泄漏到页面生命周期, 地图常驻页面, init 只发生一次)。最多重试 120 帧。
#[allow(clippy::too_many_arguments)] // 信号组 + 重试计数, 打包 struct 反而绕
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
            map_error.set(Some("Map container not mounted — refresh and retry".to_owned()));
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
        tile_note.set(Some("Dark basemap unavailable — fell back to light OSM".to_owned()));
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
                // 编辑模式可能在 init 完成前就被置位 (Effect 先于延迟 init 重试),
                // init 成功后按当前信号补一次, 否则点击加点会被 map.js 忽略。
                map_set_mode(editing.get_untracked());
                // 首屏/会话切换缩放到整条路线; 之后的编辑动作不打断视角。
                let _ = map_set_route_fit(&points.get_untracked());
            }
            Err(e) => map_error.set(Some(format!("初始化地图失败: {e:?} (Leaflet 是否已加载?)"))),
        },
        Err(e) => map_error.set(Some(e)),
    }
}

fn main() {
    console_error_panic_hook::set_once();
    mount_to_body(App);
}

// ---------- 顶层视图 ----------

/// 读取持久化主题; 缺省 dark (品牌默认)。
fn read_theme() -> String {
    web_sys::window()
        .and_then(|window| window.local_storage().ok().flatten())
        .and_then(|storage| storage.get_item("runst-theme").ok().flatten())
        .filter(|value| value == "light")
        .unwrap_or_else(|| "dark".to_owned())
}

#[component]
fn App() -> impl IntoView {
    provide_meta_context();

    let fleet = RwSignal::new(None::<FleetData>);
    let fleet_error = RwSignal::new(None::<String>);

    // 明/暗主题 (品牌艺术字两套配色), 持久化到 localStorage; 同时写到 <html data-theme>。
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
            let _ = storage.set_item("runst-theme", &value);
        }
    });

    // 首拉 + 每 2s 轮询; 失败只记录横幅错误, 不清空旧数据。
    refresh_fleet(fleet, fleet_error);
    set_interval(
        move || refresh_fleet(fleet, fleet_error),
        Duration::from_secs(2),
    );

    // 当前选中会话 (地图/详情共用)。active 只作初始默认值, 会话消失时回退。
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
    // 地图编辑模式 — 地图工具条与会话卡「在地图中编辑」共享。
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
            <Title text="runst — fleet console" />

            <header class="topbar">
                <div class="brand" data-testid="brand">
                    <img
                        class="brand-wordmark brand-wordmark-dark"
                        src="/brand-dark.png"
                        alt="runst"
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

/// 左栏会话条目 — 点击切换地图/详情。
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

// ---------- 会话卡片 ----------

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
    // StoredValue 是 Copy — 供 Show/条件渲染闭包捕获会话 key。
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
    // 运行参数 — 计数器持有内部单位: 配速=秒/km, 间隔/摆动=十分之一。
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
    let height_cm = RwSignal::new(stored_height().parse::<u64>().unwrap_or(175).clamp(100, 250));
    // 身高变化即持久化 (原 CadenceCalculator 的 on:change 语义)。
    Effect::new(move |_| store_height(&height_cm.get().to_string()));
    // 步频估算: 速度来自配速、摆动来自参数区 — 单一数据源, 不再有第二份 sway/speed。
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

    // 运行参数: 配速(秒/km)+波动/循环/种子, 整包 POST /settings。
    // 后端在 playing 时锁定改参；播放中应用时由 UI 自动 pause → settings → start。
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
            let display = format!("{}:{:02}", seconds_per_km as u64 / 60, seconds_per_km as u64 % 60);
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
                    card_error.set(Some(format!("Pause failed — settings not applied: {error}")));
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
                                    card_error
                                        .set(Some(format!("Settings applied, but resume failed: {error}")));
                                }
                            }
                        }
                        settings_applying.set(false);
                        card_note.set(Some(message));
                        refresh_fleet(fleet, fleet_error);
                    }
                    Err(error) => {
                        // 改参失败也要把播放恢复回去，避免用户跑步被动中断。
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

    // 步频应用: 手动值优先, 否则用估算 — POST /step-cadence (独立于整包 settings)。
    let do_apply_cadence = {
        let key = session_key.clone();
        move |_| {
            let manual_text = manual_cadence.get_untracked().trim().to_owned();
            let cadence_body = if let Ok(value) = manual_text.parse::<i64>() {
                Some(json!({ "cadence": value }).to_string())
            } else if let Ok(value) = manual_text.parse::<f64>() {
                Some(json!({ "cadence": value }).to_string())
            } else {
                cadence_calc.get_untracked().map(|(cadence, _)| json!({ "cadence": cadence }).to_string())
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
            // 清空原生 input 允许重复选择同一文件; 已选文件名与缩略图由预览胶囊展示。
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

// ---------- 路线编辑器 (任务 A) ----------

const MAX_DRAFT_POINTS: usize = 10_000;

fn draft_key(device_key: &str) -> String {
    format!("runst-draft-v1:{device_key}")
}

/// 读取并校验草稿: points 必须是数组, ≤10000 点, lat/lng 有限且
/// |lat|≤85 / |lng|≤180; 任一不合法返回 None (RS app.js:275-279 同款)。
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

/// 草稿写入失败 (隐私模式/localStorage 不可用) 静默忽略。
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

/// 客户端拼 GPX 1.1 track (不含时间/高程; 后端 parse_gpx 只取坐标)。
fn gpx_text(name: &str, points: &[PointData]) -> String {
    let mut out = String::new();
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(
        "<gpx version=\"1.1\" creator=\"runst\" xmlns=\"http://www.topografix.com/GPX/1/1\">\n",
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
    let window = web_sys::window().ok_or_else(|| "无 window".to_owned())?;
    let document = window.document().ok_or_else(|| "无 document".to_owned())?;
    let parts = js_sys::Array::new();
    parts.push(&JsValue::from_str(text));
    let bag = web_sys::BlobPropertyBag::new();
    bag.set_type(mime);
    let blob = web_sys::Blob::new_with_str_sequence_and_options(parts.as_ref(), &bag)
        .map_err(|e| format!("创建 Blob 失败: {e:?}"))?;
    let url = web_sys::Url::create_object_url_with_blob(&blob)
        .map_err(|e| format!("创建下载 URL 失败: {e:?}"))?;
    let anchor = document
        .create_element("a")
        .map_err(|e| format!("创建下载链接失败: {e:?}"))?
        .dyn_into::<web_sys::HtmlAnchorElement>()
        .map_err(|_| "下载链接元素类型错误".to_owned())?;
    anchor.set_href(&url);
    anchor.set_download(filename);
    anchor.click();
    let _ = web_sys::Url::revoke_object_url(&url);
    Ok(())
}

/// 文本文件保存结果 (桌面原生对话框 vs 浏览器 anchor 下载)。
enum SaveOutcome {
    /// 已写入该路径 (桌面端)。
    Saved(String),
    /// 用户取消保存对话框。
    Cancelled,
    /// 非 Tauri 环境 (浏览器调试) — 调用方回落 anchor 下载。
    Unavailable,
}

/// 桌面端原生「另存为」: WebKitGTK 不会把 `a[download]` 的 blob 落盘
/// (wry 未注册 download handler), 所以导出必须经 Tauri command 写文件。
async fn save_via_tauri(filename: &str, content: &str) -> Result<SaveOutcome, String> {
    let Some(window) = web_sys::window() else {
        return Ok(SaveOutcome::Unavailable);
    };
    let tauri = js_sys::Reflect::get(&window, &JsValue::from_str("__TAURI__"))
        .map_err(|e| format!("读取 __TAURI__ 失败: {e:?}"))?;
    if tauri.is_undefined() || tauri.is_null() {
        return Ok(SaveOutcome::Unavailable);
    }
    let core = js_sys::Reflect::get(&tauri, &JsValue::from_str("core"))
        .map_err(|e| format!("读取 __TAURI__.core 失败: {e:?}"))?;
    let invoke = js_sys::Reflect::get(&core, &JsValue::from_str("invoke"))
        .map_err(|e| format!("读取 invoke 失败: {e:?}"))?;
    let invoke: js_sys::Function = invoke
        .dyn_into()
        .map_err(|_| "__TAURI__.core.invoke 不是函数".to_owned())?;
    let args = js_sys::Object::new();
    for (key, value) in [("defaultName", filename), ("content", content)] {
        let _ = js_sys::Reflect::set(&args, &JsValue::from_str(key), &JsValue::from_str(value));
    }
    let promise = invoke
        .call2(&core, &JsValue::from_str("save_text_file"), args.as_ref())
        .map_err(|e| format!("调用保存命令失败: {e:?}"))?;
    let promise: js_sys::Promise = promise
        .dyn_into()
        .map_err(|_| "保存命令未返回 Promise".to_owned())?;
    let result = JsFuture::from(promise)
        .await
        .map_err(|e| format!("保存失败: {e:?}"))?;
    if let Some(path) = result.as_string() {
        Ok(SaveOutcome::Saved(path))
    } else {
        Ok(SaveOutcome::Cancelled)
    }
}

/// 未绑定会话时的草稿键 (无会话也可先编辑/导入路线)。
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

    // 地图面板高度: 拖拽底边手柄调节, localStorage 持久化; 0 = CSS 默认。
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
        // Leaflet 要求容器尺寸变化后重算瓦片布局, 否则错位。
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

    // 常驻地图只初始化一次: DOM 挂载后运行; 容器未就绪时按帧重试。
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

    // 编辑/只读模式由 App 共享信号驱动 (会话卡「在地图中编辑」也会置位)。
    Effect::new(move |_| map_set_mode(editing.get()));

    // 选中会话/未绑定草稿切换 — 跟踪 selected_key 与 editing; fleet 用 untracked,
    // 否则 2s 轮询会用服务端路线覆盖正在编辑的草稿。
    // 只读模式: 优先显示会话路线 (草稿只在编辑/无会话时作为底稿,
    // 避免历史空草稿把 97 点会话路线盖成 0 点)。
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
                // 断开连接 (key→None) 时不要把画布上正在编辑的路线清空:
                // 无会话且无未绑定草稿 → 沿用当前点, 用户可继续画/导出。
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

    // 播放位置: 每次 fleet 轮询 (2s) 后刷新红色 marker; 无 current 时清除。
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

    // 草稿自动保存: points/name 任何变化都写入当前 key (或未绑定 key);
    // loading 期间跳过, 防止会话切换把旧点写进新 key。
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

    // 地点搜索: 只平移地图 (setView), 不自动加点。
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
        // 名称已以 .gpx/.GPX 结尾时不再叠加后缀 (导入文件名会带 .gpx)。
        let stem = safe_filename(&route_name);
        let stem = stem
            .strip_suffix(".gpx")
            .or_else(|| stem.strip_suffix(".GPX"))
            .unwrap_or(&stem);
        let filename = format!("{stem}.gpx");
        let document = gpx_text(&route_name, &route);
        // 桌面端走原生“另存为” (WebKitGTK 不落盘 blob 下载);
        // 浏览器调试走 anchor 下载。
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
        // 清空原生 input 允许重复选择同一文件; 已选文件名由 .file-name 展示。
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
                    Err(e) => return Err(format!("读取文件失败: {e:?}")),
                };
                // 无状态导入: 无会话也可先解析/预览 (保存时再下发到选中会话)。
                let value = post_value(
                    "/api/import",
                    json!({"gpx": text, "name": file_name}).to_string(),
                )
                .await?;
                serde_json::from_value(value).map_err(|e| format!("Failed to parse import response: {e}"))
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

// ---------- 步频计算器 (任务 C) ----------

/// udid 是否为局域网地址 (IPv4:port)。
fn is_wifi_udid(udid: &str) -> bool {
    udid.contains(':')
}

/// USB 序列号对应登记表里的局域网地址 (若有)。
fn serial_wifi(data: Option<&FleetData>, serial: &str) -> Option<String> {
    data.and_then(|data| {
        data.registry
            .iter()
            .find(|row| row.serial == serial && !row.wifi.is_empty())
            .map(|row| row.wifi.clone())
    })
}

/// `adb-<serial>-<suffix>._adb-tls-connect._tcp` 这类 mdns 设备条目 → 序列号。
fn mdns_serial(udid: &str) -> Option<String> {
    let rest = udid.strip_prefix("adb-")?;
    let body = rest.split("._adb").next()?;
    let dash = body.rfind('-')?;
    let serial = &body[..dash];
    (!serial.is_empty()).then(|| serial.to_owned())
}

/// mdns 设备条目对应 adb mdns services 里的 address (同 service name)。
fn mdns_address(data: Option<&FleetData>, udid: &str) -> Option<String> {
    data.and_then(|data| {
        data.wifi
            .iter()
            .find(|service| service.name == udid)
            .map(|service| service.address.clone())
    })
}

/// 设备条目的局域网地址: IP 型 udid 直接用; USB 序列号查登记表;
/// mdns 条目按 service name 反查 address。
fn device_ip(data: Option<&FleetData>, udid: &str) -> Option<String> {
    if is_wifi_udid(udid) {
        return Some(udid.to_owned());
    }
    if let Some(wifi) = serial_wifi(data, udid) {
        return Some(wifi);
    }
    mdns_address(data, udid)
}

/// 发现设备去重: 同一物理设备 (USB 序列号 ↔ WiFi 地址) 只显示一张卡,
/// 有局域网 IPv4:port 的代表卡优先。
fn dedupe_devices(data: Option<&FleetData>) -> Vec<DiscoveredDevice> {
    let Some(data) = data else {
        return Vec::new();
    };
    let mut chosen: std::collections::BTreeMap<String, DiscoveredDevice> =
        std::collections::BTreeMap::new();
    for device in &data.discovered {
        // 同一物理设备可能同时以 IP / mDNS / USB 三种 udid 出现;
        // get-serialno 解析出的序列号是唯一可靠的合并键。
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
        // 同一物理设备: 局域网地址代表卡优先 (显示名即 IPv4:port)。
        if !is_wifi_udid(&entry.udid) && is_wifi_udid(&device.udid) {
            *entry = device.clone();
        }
    }
    chosen.into_values().collect()
}

/// 无线调试服务去重: 同地址只留一条 (connect > legacy > 其它);
/// 已出现在设备列表的 connect 服务不再重复展示, 配对服务始终保留。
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

/// 地图面板高度 (px); 0 = 未自定义 (走 CSS 默认 45vh)。
fn read_map_height() -> u32 {
    web_sys::window()
        .and_then(|window| window.local_storage().ok().flatten())
        .and_then(|storage| storage.get_item("runst-map-h").ok().flatten())
        .and_then(|value| value.parse::<u32>().ok())
        .filter(|height| (220..=2000).contains(height))
        .unwrap_or(0)
}

fn store_map_height(height: u32) {
    if let Some(storage) =
        web_sys::window().and_then(|window| window.local_storage().ok().flatten())
    {
        let _ = storage.set_item("runst-map-h", &height.to_string());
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

/// 速度 → 配速文本 (`5:30` = 5 分 30 秒/公里)。
#[cfg(test)]
fn pace_from_speed(speed_kmh: f64) -> String {
    if !speed_kmh.is_finite() || speed_kmh <= 0.0 {
        return String::new();
    }
    let seconds = (3600.0 / speed_kmh).round().max(1.0) as u64;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// 配速文本 → 秒/公里; 支持 `5:30` / `5'30"` / 纯分钟 (`5.5`)。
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

// ---------- 登记表编辑 (任务 C) ----------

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

    // 只在首次拿到 fleet 时载入 (之后不覆盖用户编辑; 保存响应会重建缓冲)。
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
                    // 用服务端 normalize 后的 devices 重建, 避免等待下一轮轮询。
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

// ---------- 发现设备卡片 ----------

/// WiFi 无线调试卡片 — pairing 服务给配对码输入, connect 服务一键连接。
#[component]
fn WifiCard(
    service: WifiService,
    fleet: RwSignal<Option<FleetData>>,
    fleet_error: RwSignal<Option<String>>,
) -> impl IntoView {
    let kind = service.kind.clone();
    let name = service.name.clone();
    let address = service.address.clone();
    // connect (_adb-tls-connect) 与 legacy (_adb) 都可用 adb connect 直连。
    let is_pairing = kind == "pairing";
    let is_connect = kind == "connect" || kind == "legacy";
    // StoredValue 是 Copy — 让 on:click 闭包可 Copy (Show children 需要 Fn)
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
                    card_note.set(Some("Paired ✓ — onboard the device above to connect".to_owned()));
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

    // 显示名: 局域网 IPv4:port 优先 (IP udid / 登记表 wifi / mdns 反查)。
    let display = Signal::derive({
        let udid = udid.clone();
        move || fleet.with(|data| device_ip(data.as_ref(), &udid).unwrap_or_else(|| udid.clone()))
    });

    // 唯一入口: 接入 = 完整流水线 (检查/安装/授权/登记/连接), 失败给出手动清单。
    // 原 连接/预检 是它的子集, 已删 (onboard 内部含 connect 步骤)。
    // 副标题: 物理序列号 (IP/mDNS 卡) 或原始 udid (显示名是补全 IP 时)。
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
                            Err(e) => device_error.set(Some(format!("onboard 响应解析失败: {e}"))),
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
