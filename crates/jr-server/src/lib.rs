//! jr-server — RS `/api/*` 兼容面 (axum HTTP) + M2 多设备 fleet API。
//!
//! 行为基准: `reference/mockrunning/src/ios_location_controller/web.py` +
//! `playback.py` (`controller.call`) 与 `reference/webui/main.py` (多设备编排)。
//! 契约: `docs/background/protocol.md` §1 (端点与错误文本) 与 §5 (安全语义)。
//! 所有动作经 [`jr_engine::Handle`] 串行进入状态机; 成功返回最新 status 快照,
//! 失败返回 400 `{"error": "<RS 原文>"}`。
//!
//! M2 起单设备 RS 端点绑定 [`jr_engine::Fleet`] 的 `active_key()`: 无活动会话时
//! 返回 400 `{"error":"no active device"}`; `/api/health` 与无状态的
//! `/api/import` 不受影响。

mod dto;
mod fleet;
mod guard;
mod onboard;

use std::{
    collections::HashMap,
    net::Ipv4Addr,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderValue, Method, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use jr_adb::Adb;
use jr_core::{Point, RouteError, Settings, parse_gpx};
use jr_engine::{AndroidOptions, Command, EngineError, Fleet, Handle, Target};
use jr_guard::GuardHandle;
use serde_json::{Map, Value, json};

use crate::dto::{ImportDto, StatusDto};
use crate::guard::{ApiError, json_ok, parse_object};

/// 缺省路线名 (RS web.py:92)。
pub(crate) const DEFAULT_NAME: &str = "Route";
/// 名称截断字符数 (RS playback.py:50, 121)。
pub(crate) const NAME_MAX_CHARS: usize = 120;

/// 共享状态 — M2 多设备会话 + 设备登记表 + 人脸守卫 + 人脸落盘目录。
///
/// `adb` 供 `/api/fleet/prepare|onboard|face|step-cadence` 的直连 adb 步骤使用
/// (状态机自身经 `fleet` 串行)。构造时由 [`AppState::new`] 建立登记表句柄。
pub struct AppState {
    fleet: Arc<Fleet>,
    adb: Arc<Adb>,
    registry: jr_registry::Registry,
    guards: Mutex<HashMap<String, GuardHandle>>,
    face_dir: PathBuf,
}

impl AppState {
    /// 建共享状态。`registry_path` 是 `devices.json` 路径 (保存时自动备份);
    /// `face_dir` 是人脸源图落盘目录 (不存在时由 face 端点创建)。
    #[must_use]
    pub fn new(
        fleet: Arc<Fleet>,
        adb: Arc<Adb>,
        registry_path: PathBuf,
        face_dir: PathBuf,
    ) -> Self {
        Self {
            fleet,
            adb,
            registry: jr_registry::Registry::at(registry_path),
            guards: Mutex::new(HashMap::new()),
            face_dir,
        }
    }
}

/// RS 兼容路由 + M2 fleet/registry 路由 — Host/Origin/Content-Type 防护 + Tauri GUI CORS。
pub fn router(state: AppState) -> Router {
    let cors = tower_http::cors::CorsLayer::new()
        .allow_origin(guard::GUI_ORIGINS.map(HeaderValue::from_static))
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([header::CONTENT_TYPE]);
    Router::new()
        // M1 RS 兼容面
        .route("/api/status", get(get_status))
        .route("/api/health", get(get_health))
        .route("/api/import", post(post_import))
        .route("/api/route", post(post_route))
        .route("/api/clear-route", post(post_clear_route))
        .route("/api/settings", post(post_settings))
        .route("/api/connect", post(post_connect))
        .route("/api/start", post(post_start))
        .route("/api/pause", post(post_pause))
        .route("/api/stop", post(post_stop))
        .route("/api/disconnect", post(post_disconnect))
        .route("/api/position", post(post_position))
        // M2 多设备
        .route("/api/fleet", get(fleet::get_fleet))
        .route("/api/fleet/connect", post(fleet::post_fleet_connect))
        .route("/api/fleet/prepare", post(fleet::post_prepare))
        .route("/api/fleet/pair", post(fleet::post_fleet_pair))
        .route("/api/fleet/onboard", post(onboard::post_onboard))
        .route(
            "/api/fleet/{key}/disconnect",
            post(fleet::post_fleet_disconnect),
        )
        .route("/api/fleet/{key}/start", post(fleet::post_fleet_start))
        .route("/api/fleet/{key}/pause", post(fleet::post_fleet_pause))
        .route("/api/fleet/{key}/stop", post(fleet::post_fleet_stop))
        .route(
            "/api/fleet/{key}/position",
            post(fleet::post_fleet_position),
        )
        .route("/api/fleet/{key}/import", post(fleet::post_fleet_import))
        .route("/api/fleet/{key}/route", post(fleet::post_fleet_route))
        .route(
            "/api/fleet/{key}/face",
            // 人脸上传: base64 膨胀后 body 可达 ~27MB (WebUI 原限 30MB)
            post(fleet::post_fleet_face).layer(DefaultBodyLimit::max(guard::MAX_FACE_BODY_BYTES)),
        )
        .route(
            "/api/fleet/{key}/step-cadence",
            post(fleet::post_fleet_step_cadence),
        )
        .route(
            "/api/fleet/{key}/guard-start",
            post(fleet::post_fleet_guard_start),
        )
        .route(
            "/api/fleet/{key}/guard-stop",
            post(fleet::post_fleet_guard_stop),
        )
        .route(
            "/api/registry",
            get(fleet::get_registry).post(fleet::post_registry),
        )
        .layer(middleware::from_fn(guard::security_layer))
        .layer(DefaultBodyLimit::max(guard::MAX_BODY_BYTES))
        .layer(cors)
        .with_state(Arc::new(state))
}

/// 绑定 `127.0.0.1:{port}` 并常驻服务。
///
/// # Errors
/// 端口绑定失败时返回 [`std::io::Error`]。
pub async fn serve(state: AppState, port: u16) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    axum::serve(listener, router(state)).await
}

/// 取活动会话句柄; 无活动会话 → 400 `{"error":"no active device"}`。
pub(crate) fn active_handle(state: &AppState) -> Result<Handle, ApiError> {
    state
        .fleet
        .active_key()
        .and_then(|key| state.fleet.get(&key))
        .ok_or_else(no_active_device)
}

/// RS 兼容端点在无活动会话时的统一错误。
pub(crate) fn no_active_device() -> ApiError {
    ApiError::bad_request("no active device")
}

async fn get_status(State(state): State<Arc<AppState>>) -> Response {
    match active_handle(&state) {
        Ok(handle) => status_response(&handle),
        Err(error) => error.into_response(),
    }
}

async fn get_health() -> Response {
    json_ok(&json!({ "app": "ios-location-controller", "version": "2.0" }))
}

/// 动作成功 → 最新 status 快照; 失败 → 400 RS 原文 (web.py:110-111)。
pub(crate) fn finish(handle: &Handle, result: Result<(), EngineError>) -> Response {
    match result {
        Ok(()) => status_response(handle),
        Err(error) => ApiError::bad_request(error.to_string()).into_response(),
    }
}

/// 单设备 RS status 响应 (M1 DTO 形态保持不变)。
pub(crate) fn status_response(handle: &Handle) -> Response {
    json_ok(&StatusDto::new(handle.status()))
}

async fn post_import(body: Bytes) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    // RS: gpx 非 str (含缺键) → 同一文案 (web.py:20 的 isinstance 检查)
    let Some(text) = data.get("gpx").and_then(Value::as_str) else {
        return ApiError::bad_request("GPX exceeds 2 MB").into_response();
    };
    let points = match parse_gpx(text) {
        Ok(points) => points,
        Err(error) => return ApiError::bad_request(error.to_string()).into_response(),
    };
    let name = data
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_NAME)
        .chars()
        .take(NAME_MAX_CHARS)
        .collect();
    json_ok(&ImportDto::new(points, name))
}

async fn post_route(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    let points = match parse_route_points(data.get("points")) {
        Ok(points) => points,
        Err(message) => return ApiError::bad_request(message).into_response(),
    };
    let name = optional_name(&data);
    let handle = match active_handle(&state) {
        Ok(handle) => handle,
        Err(error) => return error.into_response(),
    };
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

/// RS: 所有 POST 都先过 JSON 对象解析 (web.py:89-91), 即使动作不读内容。
/// `Some(response)` = 解析失败, 直接以该响应结束。
pub(crate) fn object_parse_error(body: &Bytes) -> Option<Response> {
    parse_object(body).err().map(IntoResponse::into_response)
}

async fn post_clear_route(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    if let Some(response) = object_parse_error(&body) {
        return response;
    }
    let handle = match active_handle(&state) {
        Ok(handle) => handle,
        Err(error) => return error.into_response(),
    };
    finish(
        &handle,
        handle.call(|reply| Command::ClearRoute { reply }).await,
    )
}

async fn post_settings(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    // RS: 整包替换语义 — 全量请求对象交给 Settings::parse (motion.py:33-49)
    let settings = match Settings::parse(&Value::Object(data)) {
        Ok(settings) => settings,
        Err(error) => return ApiError::bad_request(error.to_string()).into_response(),
    };
    let handle = match active_handle(&state) {
        Ok(handle) => handle,
        Err(error) => return error.into_response(),
    };
    finish(
        &handle,
        handle
            .call(|reply| Command::Settings { settings, reply })
            .await,
    )
}

async fn post_connect(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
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
    let target = connect_target(&data);
    // M1 语义保持: 已有活动会话时把 Connect 交给该会话 (幂等/播放锁由状态机裁决);
    // 无会话时由 fleet 建新会话并成为 active。
    if let Some(handle) = state
        .fleet
        .active_key()
        .and_then(|key| state.fleet.get(&key))
    {
        return finish(
            &handle,
            handle
                .call(move |reply| Command::Connect {
                    target,
                    options,
                    reply,
                })
                .await,
        );
    }
    match state.fleet.connect(target, options).await {
        Ok((_key, handle)) => status_response(&handle),
        Err(error) => ApiError::bad_request(error.to_string()).into_response(),
    }
}

async fn post_start(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    session_action(&state, &body, Action::Start).await
}

async fn post_pause(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    session_action(&state, &body, Action::Pause).await
}

async fn post_stop(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    session_action(&state, &body, Action::Stop).await
}

/// M1 无路径参数动作: 解析 body 后绑定活动会话。
async fn session_action(state: &AppState, body: &Bytes, action: Action) -> Response {
    if let Some(response) = object_parse_error(body) {
        return response;
    }
    let handle = match active_handle(state) {
        Ok(handle) => handle,
        Err(error) => return error.into_response(),
    };
    finish(&handle, action.dispatch(&handle).await)
}

/// M1/M2 共用的状态机动作。
#[derive(Debug, Clone, Copy)]
pub(crate) enum Action {
    Start,
    Pause,
    Stop,
}

impl Action {
    /// 把动作提交给指定会话并等待结果。
    pub(crate) async fn dispatch(self, handle: &Handle) -> Result<(), EngineError> {
        match self {
            Self::Start => handle.call(|reply| Command::Start { reply }).await,
            Self::Pause => handle.call(|reply| Command::Pause { reply }).await,
            Self::Stop => handle.call(|reply| Command::Stop { reply }).await,
        }
    }
}

async fn post_disconnect(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    if let Some(response) = object_parse_error(&body) {
        return response;
    }
    let Some(key) = state.fleet.active_key() else {
        return no_active_device().into_response();
    };
    let Some(handle) = state.fleet.get(&key) else {
        return no_active_device().into_response();
    };
    // 断开设备时停掉该会话的守卫, 避免继续对已释放的通道做 uiautomator 轮询。
    if let Some(guard) = state
        .guards
        .lock()
        .expect("guards lock poisoned")
        .remove(&key)
    {
        guard.stop();
    }
    match state.fleet.disconnect(&key).await {
        // 句柄仍可读: 状态机已回到 idle (RS /api/disconnect 语义)
        Ok(()) => status_response(&handle),
        Err(error) => ApiError::bad_request(error.to_string()).into_response(),
    }
}

async fn post_position(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    let point = match position_point(&data) {
        Ok(point) => point,
        Err(error) => return error.into_response(),
    };
    let handle = match active_handle(&state) {
        Ok(handle) => handle,
        Err(error) => return error.into_response(),
    };
    finish(
        &handle,
        handle
            .call(|reply| Command::Position { point, reply })
            .await,
    )
}

/// `{lat,lng}` → [`Point`]; 缺字段/非数值 → RS 坐标错误文本。
pub(crate) fn position_point(data: &Map<String, Value>) -> Result<Point, ApiError> {
    match (
        data.get("lat").and_then(Value::as_f64),
        data.get("lng").and_then(Value::as_f64),
    ) {
        (Some(lat), Some(lng)) => Ok(Point::new(lat, lng)),
        // RS float(None) 是 TypeError; 缺字段统一收敛为坐标错误文本
        _ => Err(ApiError::bad_request("Invalid coordinates")),
    }
}

/// 缺省名回落 "Route"; 截断/空名语义由引擎 `truncate_name` 负责。
pub(crate) fn optional_name(data: &Map<String, Value>) -> String {
    data.get("name")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_NAME)
        .to_owned()
}

/// connect 目标: udid 优先, 其次 address; 都缺 → `Udid("")` 自动选择
/// 唯一已授权设备 (channel::connect 语义, android.py:143-147)。
pub(crate) fn connect_target(data: &Map<String, Value>) -> Target {
    let udid = data
        .get("udid")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let address = data
        .get("address")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    match (udid, address) {
        (Some(udid), _) => Target::Udid(udid.to_owned()),
        (None, Some(address)) => Target::Address(address.to_owned()),
        (None, None) => Target::Udid(String::new()),
    }
}

/// 路线点提取 — 先按 RS motion.py:9 查条数, 再逐点取数值;
/// 范围/长度校验由引擎 `route_points` 用 RS 原文报错。
pub(crate) fn parse_route_points(value: Option<&Value>) -> Result<Vec<Point>, String> {
    let nodes = match value {
        Some(Value::Array(nodes)) => nodes,
        _ => return Err(RouteError::NodeCount.to_string()),
    };
    if !(2..=10_000).contains(&nodes.len()) {
        return Err(RouteError::NodeCount.to_string());
    }
    nodes
        .iter()
        .map(|node| {
            let lat = node.get("lat").and_then(Value::as_f64);
            let lng = node.get("lng").and_then(Value::as_f64);
            match (lat, lng) {
                (Some(lat), Some(lng)) => Ok(Point::new(lat, lng)),
                // RS 此处是 KeyError/TypeError; 统一收敛为范围错误文本
                _ => Err(RouteError::CoordinateRange.to_string()),
            }
        })
        .collect()
}
