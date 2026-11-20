//! 请求防护 — RS `web.py:33-93` 的 Host/Origin/Content-Type/长度语义,
//! 外加 Tauri GUI 源白名单 (M1 扩展)。

use axum::{
    Json,
    body::Bytes,
    extract::Request,
    http::{HeaderMap, Method, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde::Serialize;
use serde_json::{Map, Value, json};

/// POST body 上限 — RS web.py:86-87 (2.5 MB)。
pub(crate) const MAX_BODY_BYTES: usize = 2_500_000;

/// 放行的 GUI 源 — Tauri webview 与 trunk 开发服务器
/// (RS 原语义只放行 `http://<Host>` 同源; M1 的 GUI 是跨源调用方)。
pub(crate) const GUI_ORIGINS: [&str; 4] = [
    "tauri://localhost",
    "http://tauri.localhost",
    "http://127.0.0.1:1420",
    "http://localhost:1420",
];

/// RS 统一错误响应 `{"error": "<消息>"}`。
pub(crate) struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    /// 409 冲突 — 预置会掐断正在播放的注入 (main.py:195-202)。
    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }

    fn new(status: StatusCode, message: impl Into<String>) -> Self {
        Self {
            status,
            message: message.into(),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        error_response(self.status, &self.message)
    }
}

/// RS `send_data` 固定响应头 (web.py:41-42)。
fn headers() -> [(header::HeaderName, &'static str); 2] {
    [
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ]
}

fn error_response(status: StatusCode, message: &str) -> Response {
    (status, headers(), Json(json!({ "error": message }))).into_response()
}

/// 200 JSON 响应。
pub(crate) fn json_ok<T: Serialize>(value: &T) -> Response {
    (StatusCode::OK, headers(), Json(value)).into_response()
}

/// 409 确认响应 — `{"error": "...", "confirm_required": true}`
/// (WebUI runner.py:147-156 的 confirm 语义)。
pub(crate) fn confirm_required(message: impl Into<String>) -> Response {
    let message = message.into();
    (
        StatusCode::CONFLICT,
        headers(),
        Json(json!({ "error": message, "confirm_required": true })),
    )
        .into_response()
}

/// 400 错误 + 机器可读 detail — 流水线步骤失败时附带原始错误文本。
pub(crate) fn error_with_detail(message: impl Into<String>, detail: impl Into<String>) -> Response {
    let message = message.into();
    let detail = detail.into();
    (
        StatusCode::BAD_REQUEST,
        headers(),
        Json(json!({ "error": message, "detail": detail })),
    )
        .into_response()
}

/// Host 头去端口小写后必须为 `localhost`/`127.0.0.1` (web.py:33-35)。
fn host_allowed(headers: &HeaderMap) -> bool {
    headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(|host| host.split(':').next().unwrap_or("").to_ascii_lowercase())
        .is_some_and(|host| host == "localhost" || host == "127.0.0.1")
}

/// POST Origin 校验 (web.py:80-82 + GUI 白名单):
/// 无 Origin → 放行 (脚本调用); 同源 `http://<Host>` 或 GUI 白名单 → 放行。
fn origin_allowed(headers: &HeaderMap) -> bool {
    let Some(origin) = headers
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
    else {
        return true;
    };
    if GUI_ORIGINS.contains(&origin) {
        return true;
    }
    headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|host| origin == format!("http://{host}"))
}

/// Content-Type 媒体类型必须为 `application/json` (web.py:83-84; 参数如 charset 忽略)。
fn content_type_ok(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
}

/// 人脸上传上限 — WebUI main.py:357-359 的 30MB (base64 膨胀后的 HTTP body;
/// 解码后 raw 图仍有 main.py:119 的 1KB~20MB 校验)。RS 兼容端点保持 2.5MB。
pub(crate) const MAX_FACE_BODY_BYTES: usize = 30_000_000;

/// 人脸端点判定 — `/api/fleet/<key>/face`。
fn is_face_path(path: &str) -> bool {
    path.starts_with("/api/fleet/") && path.ends_with("/face")
}

/// body 长度检查: RS 端点 1B..2.5MB (web.py:85-87); 人脸端点 1B..30MB。
/// 缺失/非法 Content-Length 按 0 处理。
fn body_length_ok(path: &str, headers: &HeaderMap) -> Result<(), &'static str> {
    let length = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let max = if is_face_path(path) {
        MAX_FACE_BODY_BYTES
    } else {
        MAX_BODY_BYTES
    };
    if length == 0 || length > max {
        if is_face_path(path) {
            Err("Request must be between 1 byte and 30 MB")
        } else {
            Err("Request must be between 1 byte and 2.5 MB")
        }
    } else {
        Ok(())
    }
}

/// 全局防护层: GET 只查 Host; POST 依次 Host → Origin → Content-Type → 长度,
/// 顺序与 RS `do_POST` (web.py:68-93) 一致。
pub(crate) async fn security_layer(request: Request, next: Next) -> Response {
    let denied = if !host_allowed(request.headers()) {
        Some(error_response(StatusCode::FORBIDDEN, "Host denied"))
    } else if request.method() == Method::POST {
        if !origin_allowed(request.headers()) {
            Some(error_response(StatusCode::FORBIDDEN, "Origin denied"))
        } else if !content_type_ok(request.headers()) {
            Some(error_response(
                StatusCode::BAD_REQUEST,
                "Content-Type must be application/json",
            ))
        } else {
            body_length_ok(request.uri().path(), request.headers())
                .err()
                .map(|message| error_response(StatusCode::BAD_REQUEST, message))
        }
    } else {
        None
    };
    match denied {
        Some(response) => response,
        None => next.run(request).await,
    }
}

/// body → JSON 对象; 解析失败回传 serde 文本, 非对象按 RS 文案 (web.py:90-91)。
pub(crate) fn parse_object(body: &Bytes) -> Result<Map<String, Value>, ApiError> {
    let value: Value =
        serde_json::from_slice(body).map_err(|error| ApiError::bad_request(error.to_string()))?;
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(ApiError::bad_request("Request must be a JSON object")),
    }
}
