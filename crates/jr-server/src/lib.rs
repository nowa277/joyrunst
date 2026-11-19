//! jr-server — RS `/api/*` 兼容面 (axum HTTP)。
//!
//! 行为基准: `reference/mockrunning/src/ios_location_controller/web.py` +
//! `playback.py` (`controller.call`)。契约: `docs/background/protocol.md` §1
//! (端点与错误文本) 与 §5 (安全语义)。所有动作经 [`jr_engine::Handle`] 串行
//! 进入状态机; 成功返回最新 status 快照, 失败返回 400 `{"error": "<RS 原文>"}`。

mod dto;
mod guard;

use std::net::Ipv4Addr;

use axum::{
    Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State},
    http::{HeaderValue, Method, header},
    middleware,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use jr_core::{Point, RouteError, Settings, parse_gpx};
use jr_engine::{AndroidOptions, Command, EngineError, Handle, Target};
use serde_json::{Map, Value, json};

use crate::dto::{ImportDto, StatusDto};
use crate::guard::{ApiError, json_ok, parse_object};

/// 缺省路线名 (RS web.py:92)。
const DEFAULT_NAME: &str = "Route";
/// 名称截断字符数 (RS playback.py:50, 121)。
const NAME_MAX_CHARS: usize = 120;

/// RS 兼容路由 — Host/Origin/Content-Type 防护 + Tauri GUI CORS。
pub fn router(handle: Handle) -> Router {
    let cors = tower_http::cors::CorsLayer::new()
        .allow_origin(guard::GUI_ORIGINS.map(HeaderValue::from_static))
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([header::CONTENT_TYPE]);
    Router::new()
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
        .layer(middleware::from_fn(guard::security_layer))
        .layer(DefaultBodyLimit::max(guard::MAX_BODY_BYTES))
        .layer(cors)
        .with_state(handle)
}

/// 绑定 `127.0.0.1:{port}` 并常驻服务。
///
/// # Errors
/// 端口绑定失败时返回 [`std::io::Error`]。
pub async fn serve(handle: Handle, port: u16) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    axum::serve(listener, router(handle)).await
}

async fn get_status(State(handle): State<Handle>) -> Response {
    status_response(&handle)
}

async fn get_health() -> Response {
    json_ok(&json!({ "app": "ios-location-controller", "version": "2.0" }))
}

/// 动作成功 → 最新 status 快照; 失败 → 400 RS 原文 (web.py:110-111)。
fn finish(handle: &Handle, result: Result<(), EngineError>) -> Response {
    match result {
        Ok(()) => status_response(handle),
        Err(error) => ApiError::bad_request(error.to_string()).into_response(),
    }
}

fn status_response(handle: &Handle) -> Response {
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

async fn post_route(State(handle): State<Handle>, body: Bytes) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    let points = match parse_route_points(data.get("points")) {
        Ok(points) => points,
        Err(message) => return ApiError::bad_request(message).into_response(),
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

/// RS: 所有 POST 都先过 JSON 对象解析 (web.py:89-91), 即使动作不读内容。
/// `Some(response)` = 解析失败, 直接以该响应结束。
fn object_parse_error(body: &Bytes) -> Option<Response> {
    parse_object(body).err().map(IntoResponse::into_response)
}

async fn post_clear_route(State(handle): State<Handle>, body: Bytes) -> Response {
    if let Some(response) = object_parse_error(&body) {
        return response;
    }
    finish(
        &handle,
        handle.call(|reply| Command::ClearRoute { reply }).await,
    )
}

async fn post_settings(State(handle): State<Handle>, body: Bytes) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    // RS: 整包替换语义 — 全量请求对象交给 Settings::parse (motion.py:33-49)
    let settings = match Settings::parse(&Value::Object(data)) {
        Ok(settings) => settings,
        Err(error) => return ApiError::bad_request(error.to_string()).into_response(),
    };
    finish(
        &handle,
        handle
            .call(|reply| Command::Settings { settings, reply })
            .await,
    )
}

async fn post_connect(State(handle): State<Handle>, body: Bytes) -> Response {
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
    finish(
        &handle,
        handle
            .call(|reply| Command::Connect {
                target,
                options,
                reply,
            })
            .await,
    )
}

async fn post_start(State(handle): State<Handle>, body: Bytes) -> Response {
    if let Some(response) = object_parse_error(&body) {
        return response;
    }
    finish(&handle, handle.call(|reply| Command::Start { reply }).await)
}

async fn post_pause(State(handle): State<Handle>, body: Bytes) -> Response {
    if let Some(response) = object_parse_error(&body) {
        return response;
    }
    finish(&handle, handle.call(|reply| Command::Pause { reply }).await)
}

async fn post_stop(State(handle): State<Handle>, body: Bytes) -> Response {
    if let Some(response) = object_parse_error(&body) {
        return response;
    }
    finish(&handle, handle.call(|reply| Command::Stop { reply }).await)
}

async fn post_disconnect(State(handle): State<Handle>, body: Bytes) -> Response {
    if let Some(response) = object_parse_error(&body) {
        return response;
    }
    finish(
        &handle,
        handle.call(|reply| Command::Disconnect { reply }).await,
    )
}

async fn post_position(State(handle): State<Handle>, body: Bytes) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    let point = match (
        data.get("lat").and_then(Value::as_f64),
        data.get("lng").and_then(Value::as_f64),
    ) {
        (Some(lat), Some(lng)) => Point::new(lat, lng),
        // RS float(None) 是 TypeError; 缺字段统一收敛为坐标错误文本
        _ => return ApiError::bad_request("Invalid coordinates").into_response(),
    };
    finish(
        &handle,
        handle
            .call(|reply| Command::Position { point, reply })
            .await,
    )
}

/// 缺省名回落 "Route"; 截断/空名语义由引擎 `truncate_name` 负责。
fn optional_name(data: &Map<String, Value>) -> String {
    data.get("name")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_NAME)
        .to_owned()
}

/// connect 目标: udid 优先, 其次 address; 都缺 → `Udid("")` 自动选择
/// 唯一已授权设备 (channel::connect 语义, android.py:143-147)。
fn connect_target(data: &Map<String, Value>) -> Target {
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
fn parse_route_points(value: Option<&Value>) -> Result<Vec<Point>, String> {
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
