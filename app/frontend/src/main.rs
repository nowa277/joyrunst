//! runst 前端 (Leptos 0.8 CSR) — M2 多设备 fleet 视图。
//!
//! 数据面: 每 2s 轮询 `GET /api/fleet`; 控制面: `POST /api/fleet/*`。
//! 失败语义沿用 M1: 响应含顶层 `error` 键即失败。后端不可达时保留上次数据,
//! 顶部横幅提示并继续重试。布局美化留 M4。

use std::collections::HashMap;
use std::time::Duration;

use gloo_net::http::Request;
use leptos::mount::mount_to_body;
use leptos::prelude::*;
use leptos_meta::{Title, provide_meta_context};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::{JsFuture, spawn_local};

const API: &str = "http://127.0.0.1:8820";

// ---------- 契约类型 (宽松解析: 未知字段忽略, 缺省字段回落) ----------

#[derive(Debug, Clone, Deserialize, Default)]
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
struct SessionStatus {
    state: String,
    connected: bool,
    udid: Option<String>,
    route: Option<RouteData>,
    current: Option<PointData>,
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
}

/// 登记表行: 字段类型以 devices.json 为准但前端只读展示, 用 Value 容忍差异。
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default)]
struct RegistryRow {
    alias: Value,
    serial: Value,
    port: Value,
    mode: Value,
    cadence: Value,
    speed_kmh: Value,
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

fn session_metrics(fleet: &Option<FleetData>, key: &str) -> String {
    let Some(s) = find_session(fleet, key) else {
        return "位置 - · 里程 - · 用时 - · 圈数 - · 速度 -".to_owned();
    };
    let pos = s
        .status
        .current
        .as_ref()
        .map(|p| format!("{:.6}, {:.6}", p.lat, p.lng))
        .unwrap_or_else(|| "-".to_owned());
    format!(
        "位置 {pos} · 里程 {:.0} / {:.0} m · 用时 {} · 圈数 {} · 速度 {:.2} km/h",
        s.status.distance_m,
        s.status.total_m,
        fmt_elapsed(s.status.elapsed_s),
        s.status.laps,
        s.status.speed_kmh
    )
}

fn session_route(fleet: &Option<FleetData>, key: &str) -> String {
    match find_session(fleet, key).and_then(|s| s.status.route.as_ref()) {
        Some(r) => {
            let name = if r.name.is_empty() {
                "-"
            } else {
                r.name.as_str()
            };
            format!("路线: {name} ({} 点)", r.points.len())
        }
        None => "路线: -".to_owned(),
    }
}

fn guard_status(fleet: &Option<FleetData>, key: &str) -> String {
    match find_guard(fleet, key) {
        Some(g) => format!(
            "守卫: {} · taps {}",
            if g.running { "运行中" } else { "已停止" },
            g.taps
        ),
        None => "守卫: 未启用".to_owned(),
    }
}

/// ':' 视为 WiFi address, 否则按 USB udid。
fn connect_body(platform: &str, target: &str) -> String {
    let platform = if platform.is_empty() {
        "android"
    } else {
        platform
    };
    if target.contains(':') {
        json!({"platform": platform, "address": target}).to_string()
    } else {
        json!({"platform": platform, "udid": target}).to_string()
    }
}

// ---------- HTTP: 契约语义 ----------

fn error_text(v: &Value) -> Option<String> {
    v.get("error").map(|e| match e {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    })
}

fn http_error(text: &str, status: u16) -> String {
    if let Ok(v) = serde_json::from_str::<Value>(text) {
        if let Some(e) = error_text(&v) {
            return e;
        }
    }
    let snippet: String = text.chars().take(200).collect();
    format!("HTTP {status}: {snippet}")
}

async fn get_fleet() -> Result<FleetData, String> {
    let resp = Request::get(&format!("{API}/api/fleet"))
        .send()
        .await
        .map_err(|e| format!("连接 {API} 失败: {e}"))?;
    let status = resp.status();
    let text = resp.text().await.map_err(|e| e.to_string())?;
    if !(200..300).contains(&status) {
        return Err(http_error(&text, status));
    }
    serde_json::from_str(&text).map_err(|e| format!("解析 /api/fleet 失败: {e}"))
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
        out.push(if chunk.len() > 1 { TABLE[(((b1 & 0x0f) << 2) | (b2 >> 6)) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { TABLE[(b2 & 0x3f) as usize] as char } else { '=' });
    }
    out
}

async fn post_value(path: &str, body: String) -> Result<Value, String> {
    let resp = Request::post(&format!("{API}{path}"))
        .header("Content-Type", "application/json")
        .body(body)
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| format!("连接 {API} 失败: {e}"))?;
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

fn run_session_action(
    key: String,
    suffix: &'static str,
    busy: RwSignal<bool>,
    card_error: RwSignal<Option<String>>,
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
                refresh_fleet(fleet, fleet_error);
            }
            Err(e) => card_error.set(Some(e)),
        }
    });
}

fn run_guard_action(
    key: String,
    suffix: &'static str,
    busy: RwSignal<bool>,
    card_error: RwSignal<Option<String>>,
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
                        .unwrap_or_else(|| "守卫操作未成功".to_owned());
                    card_error.set(Some(detail));
                } else {
                    card_error.set(None);
                }
                refresh_fleet(fleet, fleet_error);
            }
            Err(e) => card_error.set(Some(e)),
        }
    });
}

fn main() {
    console_error_panic_hook::set_once();
    mount_to_body(App);
}

// ---------- 顶层视图 ----------

#[component]
fn App() -> impl IntoView {
    provide_meta_context();

    let fleet = RwSignal::new(None::<FleetData>);
    let fleet_error = RwSignal::new(None::<String>);

    // 首拉 + 每 2s 轮询; 失败只记录横幅错误, 不清空旧数据。
    refresh_fleet(fleet, fleet_error);
    set_interval(
        move || refresh_fleet(fleet, fleet_error),
        Duration::from_secs(2),
    );

    let active_text = Signal::derive(move || {
        fleet.with(|f| {
            f.as_ref()
                .and_then(|f| f.active.clone())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "无活动会话".to_owned())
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
    let discovered_devices =
        move || fleet.with(|f| f.as_ref().map(|f| f.discovered.clone()).unwrap_or_default());
    let discovered_empty = Signal::derive(move || {
        fleet.with(|f| f.as_ref().map(|f| f.discovered.is_empty()).unwrap_or(true))
    });
    let registry_rows = move || {
        let rows = fleet.with(|f| f.as_ref().map(|f| f.registry.clone()).unwrap_or_default());
        rows.into_iter()
            .map(|r| {
                view! {
                    <tr>
                        <td>{cell(&r.alias)}</td>
                        <td>{cell(&r.serial)}</td>
                        <td>{cell(&r.port)}</td>
                        <td>{cell(&r.mode)}</td>
                        <td>{cell(&r.cadence)}</td>
                        <td>{cell(&r.speed_kmh)}</td>
                    </tr>
                }
            })
            .collect_view()
    };

    view! {
        <main>
            <Title text="runst — fleet 控制台" />

            <header class="topbar">
                <h1>"runst" <span class="sub">"fleet"</span></h1>
                <span class="state-badge" class:playing=move || active_present.get()>
                    "active: " {move || active_text.get()}
                </span>
                <span class="muted">"会话 " {move || session_count.get()} " · 每 2s 刷新"</span>
            </header>

            <Show when=move || fleet_error.get().is_some()>
                <p class="banner err">
                    "后端不可达: " {move || fleet_error.get().unwrap_or_default()}
                    " — 保留上次数据, 每 2s 重试"
                </p>
            </Show>
            <Show when=move || fleet.get().is_none() && fleet_error.get().is_none()>
                <p class="muted">"加载 fleet…"</p>
            </Show>

            <section>
                <h2>"会话 (" {move || session_count.get()} ")"</h2>
                <Show when=move || session_count.get() == 0>
                    <p class="muted">"无会话 — 在下方发现设备处连接"</p>
                </Show>
                <div class="cards">
                    <For
                        each=session_keys
                        key=|k| k.clone()
                        children=move |k| view! {
                            <SessionCard session_key=k fleet=fleet fleet_error=fleet_error />
                        }
                    />
                </div>
            </section>

            <section>
                <h2>"发现设备"</h2>
                <Show when=move || discovered_empty.get()>
                    <p class="muted">"未发现设备 (检查 adb 与后端发现状态)"</p>
                </Show>
                <div class="cards">
                    <For
                        each=discovered_devices
                        key=|d| format!("{}|{}", d.platform, d.udid)
                        children=move |d| view! {
                            <DeviceCard device=d fleet=fleet fleet_error=fleet_error />
                        }
                    />
                </div>
            </section>

            <section>
                <h2>"WiFi 无线调试"</h2>
                <Show
                    when=move || fleet.with(|f| f.as_ref().map(|f| !f.wifi.is_empty()).unwrap_or(false))
                    fallback=move || view! {
                        <p class="muted">
                            "未发现无线调试服务 — 手机开发者选项 → 无线调试 开启后自动出现"
                        </p>
                    }
                >
                    <p class="muted">
                        "pairing = 待配对 (输入手机屏幕上的 6 位码); connect = 已配对可直接连接"
                    </p>
                    <div class="cards">
                        <For
                            each=move || fleet.with(|f| f.as_ref().map(|f| f.wifi.clone()).unwrap_or_default())
                            key=|w| format!("{}|{}", w.kind, w.address)
                            children=move |w| view! {
                                <WifiCard service=w fleet=fleet fleet_error=fleet_error />
                            }
                        />
                    </div>
                </Show>
            </section>

            <section>
                <h2>"登记设备"</h2>
                <table>
                    <thead>
                        <tr>
                            <th>"alias"</th>
                            <th>"serial"</th>
                            <th>"port"</th>
                            <th>"mode"</th>
                            <th>"cadence"</th>
                            <th>"speed_kmh"</th>
                        </tr>
                    </thead>
                    <tbody>{registry_rows}</tbody>
                </table>
            </section>

            <footer class="muted">
                "数据源: 127.0.0.1:8820/api/fleet · 失败判断: 顶层 error 键"
            </footer>
        </main>
    }
}

// ---------- 会话卡片 ----------

#[component]
fn SessionCard(
    session_key: String,
    fleet: RwSignal<Option<FleetData>>,
    fleet_error: RwSignal<Option<String>>,
) -> impl IntoView {
    let card_error = RwSignal::new(None::<String>);
    let busy = RwSignal::new(false);
    let (cadence, set_cadence) = signal(String::new());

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
    let can_start = Signal::derive(move || {
        connected.get() && matches!(state.get().as_str(), "ready" | "paused" | "completed")
    });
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
    let metrics_text = Signal::derive({
        let key = session_key.clone();
        move || fleet.with(|f| session_metrics(f, &key))
    });
    let route_text = Signal::derive({
        let key = session_key.clone();
        move || fleet.with(|f| session_route(f, &key))
    });
    let session_error = Signal::derive({
        let key = session_key.clone();
        move || fleet.with(|f| find_session(f, &key).and_then(|s| s.status.error.clone()))
    });
    let guard_text = Signal::derive({
        let key = session_key.clone();
        move || fleet.with(|f| guard_status(f, &key))
    });
    let guard_running = Signal::derive({
        let key = session_key.clone();
        move || fleet.with(|f| find_guard(f, &key).is_some_and(|g| g.running))
    });
    let guard_tail = Signal::derive({
        let key = session_key.clone();
        move || fleet.with(|f| find_guard(f, &key).and_then(|g| g.last_log_tail.clone()))
    });

    let do_start = {
        let key = session_key.clone();
        move |_| run_session_action(key.clone(), "start", busy, card_error, fleet, fleet_error)
    };
    let do_pause = {
        let key = session_key.clone();
        move |_| run_session_action(key.clone(), "pause", busy, card_error, fleet, fleet_error)
    };
    let do_stop = {
        let key = session_key.clone();
        move |_| run_session_action(key.clone(), "stop", busy, card_error, fleet, fleet_error)
    };
    let do_disconnect = {
        let key = session_key.clone();
        move |_| {
            run_session_action(
                key.clone(),
                "disconnect",
                busy,
                card_error,
                fleet,
                fleet_error,
            )
        }
    };
    let do_guard_start = {
        let key = session_key.clone();
        move |_| {
            run_guard_action(
                key.clone(),
                "guard-start",
                busy,
                card_error,
                fleet,
                fleet_error,
            )
        }
    };
    let do_guard_stop = {
        let key = session_key.clone();
        move |_| {
            run_guard_action(
                key.clone(),
                "guard-stop",
                busy,
                card_error,
                fleet,
                fleet_error,
            )
        }
    };

    // 步频: 整数优先, 否则小数; 非数字直接报错不发请求。
    let do_cadence = {
        let key = session_key.clone();
        move |_| {
            let raw = cadence.get_untracked();
            let body = if let Ok(i) = raw.trim().parse::<i64>() {
                json!({"cadence": i}).to_string()
            } else if let Ok(f) = raw.trim().parse::<f64>() {
                json!({"cadence": f}).to_string()
            } else {
                card_error.set(Some("步频需为数字".to_owned()));
                return;
            };
            let key = key.clone();
            busy.set(true);
            card_error.set(None);
            spawn_local(async move {
                let result = post_value(&format!("/api/fleet/{key}/step-cadence"), body).await;
                busy.set(false);
                match result {
                    Ok(_) => {
                        card_error.set(None);
                        refresh_fleet(fleet, fleet_error);
                    }
                    Err(e) => card_error.set(Some(e)),
                }
            });
        }
    };

    // GPX: 读文件 → /import → /route (都按本会话 key)。
    let on_file = {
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
            input.set_value("");
            let file_name = file.name();
            let key = key.clone();
            busy.set(true);
            card_error.set(None);
            spawn_local(async move {
                let outcome: Result<(), String> = async {
                    let text = match JsFuture::from(file.text()).await {
                        Ok(v) => v.as_string().unwrap_or_default(),
                        Err(e) => return Err(format!("读取文件失败: {e:?}")),
                    };
                    let imported = post_value(
                        &format!("/api/fleet/{key}/import"),
                        json!({"gpx": text, "name": file_name}).to_string(),
                    )
                    .await?;
                    let imported: ImportedRoute = serde_json::from_value(imported)
                        .map_err(|e| format!("导入响应解析失败: {e}"))?;
                    post_value(
                        &format!("/api/fleet/{key}/route"),
                        json!({"points": imported.points, "name": imported.name}).to_string(),
                    )
                    .await?;
                    Ok(())
                }
                .await;
                busy.set(false);
                match outcome {
                    Ok(()) => {
                        card_error.set(None);
                        refresh_fleet(fleet, fleet_error);
                    }
                    Err(e) => card_error.set(Some(e)),
                }
            });
        }
    };

    // 人脸: 读图片 → base64 → /face (本会话; 模块读设备侧 face_use.jpg)。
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
            input.set_value("");
            let file_name = file.name();
            let key = key.clone();
            busy.set(true);
            card_error.set(None);
            spawn_local(async move {
                let outcome: Result<(), String> = async {
                    let buffer = JsFuture::from(file.array_buffer())
                        .await
                        .map_err(|e| format!("读取图片失败: {e:?}"))?;
                    let bytes = js_sys::Uint8Array::new(&buffer).to_vec();
                    let body = json!({"filename": file_name, "data_b64": b64(&bytes)}).to_string();
                    post_value(&format!("/api/fleet/{key}/face"), body).await?;
                    Ok(())
                }
                .await;
                busy.set(false);
                match outcome {
                    Ok(()) => {
                        card_error.set(None);
                        refresh_fleet(fleet, fleet_error);
                    }
                    Err(e) => card_error.set(Some(e)),
                }
            });
        }
    };

    view! {
        <article class="card">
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
                    {move || if connected.get() { "已连接" } else { "未连接" }}
                </span>
                <span class="muted">"udid: " {move || udid_text.get()}</span>
            </div>

            <p>{move || metrics_text.get()}</p>
            <p class="muted">{move || route_text.get()}</p>

            <Show when=move || session_error.get().is_some()>
                <p class="err">"会话错误: " {move || session_error.get().unwrap_or_default()}</p>
            </Show>

            <div class="controls">
                <button
                    on:click=do_start
                    disabled=move || busy.get() || !can_start.get()
                >
                    "开始"
                </button>
                <button
                    on:click=do_pause
                    disabled=move || busy.get() || !is_playing.get()
                >
                    "暂停"
                </button>
                <button
                    on:click=do_stop
                    disabled=move || busy.get() || !connected.get()
                >
                    "停止"
                </button>
                <button class="danger" on:click=do_disconnect disabled=move || busy.get()>
                    "断开"
                </button>
                <Show when=move || busy.get()>
                    <span class="muted small">"处理中…"</span>
                </Show>
            </div>

            <label class="file">
                "导入 GPX (本会话)"
                <input type="file" accept=".gpx" on:change=on_file />
            </label>

            <label class="file">
                "上传人脸图 (本会话)"
                <input type="file" accept="image/png,image/jpeg" on:change=on_face />
            </label>

            <div class="subcard">
                <p class="muted">{move || guard_text.get()}</p>
                <div class="controls">
                    <button
                        class="secondary"
                        on:click=do_guard_start
                        disabled=move || busy.get() || guard_running.get()
                    >
                        "开启守卫"
                    </button>
                    <button
                        class="secondary"
                        on:click=do_guard_stop
                        disabled=move || busy.get() || !guard_running.get()
                    >
                        "停止守卫"
                    </button>
                </div>
                <Show when=move || guard_tail.get().is_some()>
                    <p class="muted small mono">{move || guard_tail.get().unwrap_or_default()}</p>
                </Show>
            </div>

            <div class="row">
                <label>
                    "步频 "
                    <input type="text" placeholder="120" bind:value=(cadence, set_cadence) />
                </label>
                <button class="secondary" on:click=do_cadence disabled=move || busy.get()>
                    "应用步频"
                </button>
            </div>

            <Show when=move || card_error.get().is_some()>
                <p class="err">{move || card_error.get().unwrap_or_default()}</p>
            </Show>
        </article>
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
    let is_pairing = kind == "pairing";
    let is_connect = kind == "connect";
    // StoredValue 是 Copy — 让 on:click 闭包可 Copy (Show children 需要 Fn)
    let addr_sv = StoredValue::new(address);

    let (code, set_code) = signal(String::new());
    let busy = RwSignal::new(false);
    let card_error = RwSignal::new(None::<String>);

    let do_connect = move |_| {
        let body = json!({"platform": "android", "address": addr_sv.get_value()}).to_string();
        busy.set(true);
        card_error.set(None);
        spawn_local(async move {
            let result = post_value("/api/fleet/connect", body).await;
            busy.set(false);
            match result {
                Ok(_) => refresh_fleet(fleet, fleet_error),
                Err(e) => card_error.set(Some(e)),
            }
        });
    };

    let do_pair = move |_| {
        let body = json!({"address": addr_sv.get_value(), "code": code.get_untracked()}).to_string();
        busy.set(true);
        card_error.set(None);
        spawn_local(async move {
            let result = post_value("/api/fleet/pair", body).await;
            busy.set(false);
            match result {
                Ok(_) => {
                    card_error.set(None);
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
                        placeholder="6 位配对码"
                        prop:value=move || code.get()
                        on:input=move |ev| set_code.set(event_target_value(&ev))
                    />
                    <button on:click=do_pair disabled=move || busy.get()>"配对"</button>
                </div>
            </Show>
            <Show when=move || is_connect>
                <div class="controls">
                    <button on:click=do_connect disabled=move || busy.get()>"连接"</button>
                </div>
            </Show>
            <Show when=move || card_error.get().is_some()>
                <p class="err">{move || card_error.get().unwrap_or_default()}</p>
            </Show>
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

    let device_error = RwSignal::new(None::<String>);
    let steps = RwSignal::new(Vec::<StepInfo>::new());
    let manual = RwSignal::new(Vec::<String>::new());
    let done = RwSignal::new(false);
    let busy = RwSignal::new(false);

    let do_connect = {
        let udid = udid.clone();
        let platform = platform.clone();
        move |_| {
            let body = connect_body(&platform, &udid);
            busy.set(true);
            device_error.set(None);
            spawn_local(async move {
                let result = post_value("/api/fleet/connect", body).await;
                busy.set(false);
                match result {
                    Ok(_) => {
                        device_error.set(None);
                        refresh_fleet(fleet, fleet_error);
                    }
                    Err(e) => device_error.set(Some(e)),
                }
            });
        }
    };

    let do_prepare = {
        let udid = udid.clone();
        move |_| {
            let body = json!({"serial": udid.clone()}).to_string();
            busy.set(true);
            device_error.set(None);
            steps.set(Vec::new());
            manual.set(Vec::new());
            done.set(false);
            spawn_local(async move {
                let result = post_value("/api/fleet/prepare", body).await;
                busy.set(false);
                match result {
                    Ok(v) => {
                        match serde_json::from_value::<OnboardResult>(v) {
                            Ok(r) => steps.set(r.steps),
                            Err(e) => device_error.set(Some(format!("prepare 响应解析失败: {e}"))),
                        }
                        refresh_fleet(fleet, fleet_error);
                    }
                    Err(e) => device_error.set(Some(e)),
                }
            });
        }
    };

    let do_onboard = {
        let udid = udid.clone();
        move |_| {
            let body = json!({"serial": udid.clone()}).to_string();
            busy.set(true);
            device_error.set(None);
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
        <article class="card">
            <div class="card-head">
                <code class="mono">{udid.clone()}</code>
                <span class="badge">{kind.clone()}</span>
                <span class="muted">"platform: " {platform.clone()}</span>
            </div>

            <div class="controls">
                <button on:click=do_connect disabled=move || busy.get()>"连接"</button>
                <button class="secondary" on:click=do_prepare disabled=move || busy.get()>
                    "预检"
                </button>
                <button class="secondary" on:click=do_onboard disabled=move || busy.get()>
                    "接入"
                </button>
                <Show when=move || busy.get()>
                    <span class="muted small">"处理中…"</span>
                </Show>
            </div>

            <Show when=move || !steps.get().is_empty() || done.get()>
                <ul class="steps">
                    {move || {
                        steps
                            .get()
                            .into_iter()
                            .map(|step| {
                                let StepInfo { step, ok, detail } = step;
                                let detail = detail.unwrap_or_default();
                                let has_detail = !detail.is_empty();
                                let detail_text = detail;
                                view! {
                                    <li class=move || if ok { "step-ok" } else { "step-bad" }>
                                        {if ok { "✓ " } else { "✗ " }}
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
                <Show when=move || done.get()>
                    <p class="ok-text">"接入完成"</p>
                </Show>
            </Show>

            <Show when=move || !manual.get().is_empty()>
                <div class="warn">
                    <strong>"需手动处理:"</strong>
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

            <Show when=move || device_error.get().is_some()>
                <p class="err">{move || device_error.get().unwrap_or_default()}</p>
            </Show>
        </article>
    }
}
