//! runst 前端 (Leptos 0.8 CSR) — M1 功能骨架。
//!
//! 与桌面壳内 jr-server (127.0.0.1:8820) 的 RS `/api/*` 兼容面通信 — 与脚本共用
//! 同一 HTTP 路径 (契约: docs/background/protocol.md §1)。布局美化在 M4。

use std::time::Duration;

use gloo_net::http::Request;
use leptos::mount::mount_to_body;
use leptos::prelude::*;
use leptos_meta::{Title, provide_meta_context};
use serde::{Deserialize, Serialize};
use wasm_bindgen::JsCast;
use wasm_bindgen_futures::{JsFuture, spawn_local};

const API: &str = "http://127.0.0.1:8820";

#[derive(Debug, Clone, Deserialize, Default)]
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
struct RouteData {
    #[serde(default)]
    name: String,
    #[serde(default)]
    points: Vec<PointData>,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct DeviceRow {
    udid: String,
    #[serde(rename = "type")]
    kind: String,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
struct SettingsData {
    speed_kmh: f64,
    interval: f64,
    speed_variation_pct: f64,
    lateral_variation_m: f64,
    variation_period: f64,
    #[serde(rename = "loop")]
    loop_: bool,
    random_seed: i64,
}

#[derive(Debug, Clone, Deserialize, Default)]
struct StatusData {
    state: String,
    #[serde(default)]
    connected: bool,
    #[serde(default)]
    udid: Option<String>,
    #[serde(default)]
    devices: Vec<DeviceRow>,
    #[serde(default)]
    discovery_error: Option<String>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    route: RouteData,
    #[serde(default)]
    settings: SettingsData,
    #[serde(default)]
    current: Option<PointData>,
    #[serde(default)]
    speed_kmh: f64,
    #[serde(default)]
    distance_m: f64,
    #[serde(default)]
    elapsed_s: f64,
    #[serde(default)]
    total_m: f64,
    #[serde(default)]
    laps: u64,
}

/// GET /api/status。
async fn get_status() -> Result<StatusData, String> {
    let resp = Request::get(&format!("{API}/api/status"))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let text = resp.text().await.map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

/// POST /api/* — RS 语义: 成功返回最新 status JSON, 失败返回 {"error": ...}。
async fn post_json(path: &str, body: String) -> Result<StatusData, String> {
    let resp = Request::post(&format!("{API}{path}"))
        .header("Content-Type", "application/json")
        .body(body)
        .map_err(|e| e.to_string())?
        .send()
        .await
        .map_err(|e| e.to_string())?;
    let text = resp.text().await.map_err(|e| e.to_string())?;
    match serde_json::from_str::<StatusData>(&text) {
        Ok(status) => Ok(status),
        Err(_) => {
            #[derive(Deserialize)]
            struct ErrMsg {
                #[serde(default)]
                error: String,
            }
            let msg: ErrMsg = serde_json::from_str(&text).unwrap_or(ErrMsg {
                error: text.clone(),
            });
            Err(if msg.error.is_empty() {
                text
            } else {
                msg.error
            })
        }
    }
}

fn main() {
    console_error_panic_hook::set_once();
    mount_to_body(App);
}

#[component]
fn App() -> impl IntoView {
    provide_meta_context();

    let status = RwSignal::new(None::<StatusData>);
    let action_error = RwSignal::new(None::<String>);

    // 参数表单 (String 输入, 应用时解析)
    let (f_speed, set_speed) = signal(String::new());
    let (f_interval, set_interval_s) = signal(String::new());
    let (f_var_pct, set_var_pct) = signal(String::new());
    let (f_lateral, set_lateral) = signal(String::new());
    let (f_period, set_period) = signal(String::new());
    let (f_loop, set_loop_s) = signal(String::from("false"));
    let (f_seed, set_seed) = signal(String::new());
    let form_loaded = RwSignal::new(false);

    // 首次拉取 + 每秒轮询 (GUI 状态即可观测, 无需 WebSocket)
    spawn_local(async move {
        if let Ok(s) = get_status().await {
            let cfg = s.settings.clone();
            set_speed.set(format!("{}", cfg.speed_kmh));
            set_interval_s.set(format!("{}", cfg.interval));
            set_var_pct.set(format!("{}", cfg.speed_variation_pct));
            set_lateral.set(format!("{}", cfg.lateral_variation_m));
            set_period.set(format!("{}", cfg.variation_period));
            set_loop_s.set(cfg.loop_.to_string());
            set_seed.set(cfg.random_seed.to_string());
            form_loaded.set(true);
            status.set(Some(s));
        }
    });
    leptos::prelude::set_interval(
        move || {
            spawn_local(async move {
                if let Ok(s) = get_status().await {
                    status.set(Some(s));
                }
            });
        },
        Duration::from_secs(1),
    );

    // 动作封装: POST → 更新状态/错误
    macro_rules! action {
        ($path:expr, $body:expr) => {
            spawn_local(async move {
                match post_json($path, $body).await {
                    Ok(s) => {
                        action_error.set(None);
                        status.set(Some(s));
                    }
                    Err(e) => action_error.set(Some(e)),
                }
            });
        };
    }

    let do_start = move |_| {
        action!("/api/start", "{}".to_owned());
    };
    let do_pause = move |_| {
        action!("/api/pause", "{}".to_owned());
    };
    let do_stop = move |_| {
        action!("/api/stop", "{}".to_owned());
    };
    let do_disconnect = move |_| {
        action!("/api/disconnect", "{}".to_owned());
    };

    let do_apply_settings = move |_| {
        let body = serde_json::json!({
            "speed_kmh": f_speed.get_untracked().parse::<f64>().unwrap_or(13.33),
            "interval": f_interval.get_untracked().parse::<f64>().unwrap_or(1.0),
            "speed_variation_pct": f_var_pct.get_untracked().parse::<f64>().unwrap_or(3.0),
            "lateral_variation_m": f_lateral.get_untracked().parse::<f64>().unwrap_or(1.5),
            "variation_period": f_period.get_untracked().parse::<f64>().unwrap_or(10.0),
            "loop": f_loop.get_untracked() == "true",
            "random_seed": f_seed.get_untracked().parse::<i64>().unwrap_or(14),
        })
        .to_string();
        spawn_local(async move {
            match post_json("/api/settings", body).await {
                Ok(s) => {
                    action_error.set(None);
                    status.set(Some(s));
                }
                Err(e) => action_error.set(Some(e)),
            }
        });
    };

    // 设备连接: 序列号含 ':' 视为 WiFi 地址, 否则 USB udid
    let connect_to = move |udid: String| {
        let body = if udid.contains(':') {
            serde_json::json!({"platform": "android", "address": udid})
        } else {
            serde_json::json!({"platform": "android", "udid": udid})
        }
        .to_string();
        spawn_local(async move {
            match post_json("/api/connect", body).await {
                Ok(s) => {
                    action_error.set(None);
                    status.set(Some(s));
                }
                Err(e) => action_error.set(Some(e)),
            }
        });
    };

    // GPX 导入: <input type=file> → /api/import → /api/route
    let on_gpx_change = move |ev: leptos::ev::Event| {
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
        spawn_local(async move {
            let outcome: Result<(), String> = async {
                let text = match JsFuture::from(file.text()).await {
                    Ok(v) => v.as_string().unwrap_or_default(),
                    Err(e) => return Err(format!("读取文件失败: {e:?}")),
                };
                let import_body = serde_json::json!({"gpx": text, "name": file_name}).to_string();
                let imported = Request::post(&format!("{API}/api/import"))
                    .header("Content-Type", "application/json")
                    .body(import_body)
                    .map_err(|e| e.to_string())?
                    .send()
                    .await
                    .map_err(|e| e.to_string())?
                    .text()
                    .await
                    .map_err(|e| e.to_string())?;
                #[derive(Deserialize)]
                struct Imported {
                    points: Vec<PointOut>,
                    name: String,
                }
                let imported: Imported = serde_json::from_str(&imported)
                    .map_err(|e| format!("导入响应解析失败: {e}"))?;
                let route_body =
                    serde_json::json!({"points": imported.points, "name": imported.name})
                        .to_string();
                match post_json("/api/route", route_body).await {
                    Ok(s) => {
                        action_error.set(None);
                        status.set(Some(s));
                    }
                    Err(e) => action_error.set(Some(e)),
                }
                Ok(())
            }
            .await;
            if let Err(e) = outcome {
                action_error.set(Some(e));
            }
        });
    };

    let state_label = move || {
        status
            .get()
            .map(|s| s.state.clone())
            .unwrap_or_else(|| "连接 jr-server 失败 (127.0.0.1:8820)".to_owned())
    };
    let state = move || status.get().map(|s| s.state).unwrap_or_default();
    let is_playing = move || state() == "playing";
    let is_paused = move || state() == "paused";
    let can_start = move || matches!(state().as_str(), "ready" | "paused" | "completed");
    let connected = move || status.get().is_some_and(|s| s.connected);

    view! {
        <main>
            <Title text="runst — 校园跑控制台" />

            <h1>"runst"
                <span class="state-badge" class:playing=is_playing class:paused=is_paused>
                    {move || state_label()}
                </span>
            </h1>

            <Show when=move || status.get().is_some_and(|s| s.error.is_some())>
                <p class="err">"RS 错误: " {move || status.get().and_then(|s| s.error).unwrap_or_default()}</p>
            </Show>
            <Show when=move || action_error.get().is_some()>
                <p class="err">"操作失败: " {move || action_error.get().unwrap_or_default()}</p>
            </Show>

            <section>
                <h2>"设备"</h2>
                <Show when=connected fallback=move || view! { <p class="muted">"未连接设备"</p> }>
                    <p>"udid: " {move || status.get().and_then(|s| s.udid).unwrap_or_default()}</p>
                </Show>
                <ul>
                    <For each=move || status.get().map(|s| s.devices).unwrap_or_default()
                        key=|d| d.udid.clone()
                        children=move |d| {
                            let udid_for_btn = d.udid.clone();
                            let udid_text = d.udid.clone();
                            let kind_text = d.kind.clone();
                            view! {
                                <li>
                                    <code>{udid_text}</code>
                                    <span class="muted">" (" {kind_text} ")"</span>
                                    <button on:click=move |_| connect_to(udid_for_btn.clone())>"连接"</button>
                                </li>
                            }
                        }
                    />
                </ul>
                <Show when=move || status.get().is_some_and(|s| s.discovery_error.is_some())>
                    <p class="muted">"发现: " {move || status.get().and_then(|s| s.discovery_error).unwrap_or_default()}</p>
                </Show>
            </section>

            <section>
                <h2>"路线"</h2>
                <p>
                    {move || status.get().map(|s| s.route.name).unwrap_or_default()}
                    <span class="muted">
                        " (" {move || status.get().map(|s| s.route.points.len()).unwrap_or_default()} " 点, "
                        {move || format!("{:.0} m", status.get().map(|s| s.total_m).unwrap_or_default())} ")"
                    </span>
                </p>
                <label class="file">
                    "导入 GPX"
                    <input type="file" accept=".gpx" on:change=on_gpx_change />
                </label>
            </section>

            <section>
                <h2>"运动参数"</h2>
                <div class="grid">
                    <label>"速度 km/h" <input bind:value=(f_speed, set_speed) /></label>
                    <label>"间隔 s" <input bind:value=(f_interval, set_interval_s) /></label>
                    <label>"变速 %" <input bind:value=(f_var_pct, set_var_pct) /></label>
                    <label>"横摆 m" <input bind:value=(f_lateral, set_lateral) /></label>
                    <label>"周期 s" <input bind:value=(f_period, set_period) /></label>
                    <label>"循环" <input bind:value=(f_loop, set_loop_s) /></label>
                    <label>"种子" <input bind:value=(f_seed, set_seed) /></label>
                </div>
                <button on:click=do_apply_settings>"应用参数 (7 字段整包)"</button>
                <p class="muted">"实测锚点: 13.33 km/h, 变速 3%, 横摆 1.5, 周期 10, 循环, 种子 14"</p>
            </section>

            <section>
                <h2>"控制"</h2>
                <div class="controls">
                    <button on:click=do_start disabled=move || !can_start()>"开始"</button>
                    <button on:click=do_pause disabled=move || !is_playing()>"暂停"</button>
                    <button on:click=do_stop disabled=move || !connected()>"停止"</button>
                    <button on:click=do_disconnect disabled=move || !connected()>"断开"</button>
                </div>
            </section>

            <section>
                <h2>"实时"</h2>
                <p>
                    "当前位置: "
                    {move || {
                        status.get()
                            .and_then(|s| s.current)
                            .map(|p| format!("{:.6}, {:.6}", p.lat, p.lng))
                            .unwrap_or_else(|| "-".to_owned())
                    }}
                    " · 里程 "
                    {move || format!("{:.0} m", status.get().map(|s| s.distance_m).unwrap_or_default())}
                    " / 用时 "
                    {move || {
                        let e = status.get().map(|s| s.elapsed_s).unwrap_or_default();
                        format!("{:02}:{:02}:{:02}", (e / 3600.0) as u32, ((e / 60.0) as u32) % 60, (e as u32) % 60)
                    }}
                    " · 圈数 "
                    {move || status.get().map(|s| s.laps).unwrap_or_default()}
                    " · 速度 "
                    {move || format!("{:.2} km/h", status.get().map(|s| s.speed_kmh).unwrap_or_default())}
                </p>
                <p class="muted">"参数未载入时为默认值; 表单修改后点「应用参数」生效 (playing 时 RS 会拒绝)。"</p>
            </section>
        </main>
    }
}
