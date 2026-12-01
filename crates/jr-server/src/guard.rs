//! Request security layer — enforces RS `web.py:33-93` Host, Origin, Content-Type,
//! and body-length invariants, plus the Tauri GUI origin allowlist.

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

/// Default POST body ceiling — RS `web.py:86-87` (2.5 MB).
pub(crate) const MAX_BODY_BYTES: usize = 2_500_000;

/// Allowed cross-origin GUI callers (Tauri webview and Trunk dev server);
/// stock RS permits only same-origin `http://<Host>`.
pub(crate) const GUI_ORIGINS: [&str; 4] = [
    "tauri://localhost",
    "http://tauri.localhost",
    "http://127.0.0.1:1420",
    "http://localhost:1420",
];

/// Uniform RS JSON error envelope: `{"error": "<message>"}`.
pub(crate) struct ApiError {
    status: StatusCode,
    message: String,
}

impl ApiError {
    pub(crate) fn bad_request(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, message)
    }

    /// 409 Conflict — returned when a preset/prepare would disrupt active playback (`main.py:195-202`).
    pub(crate) fn conflict(message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, message)
    }

    /// 503 Service Unavailable — returned when ADB is unavailable on the host.
    pub(crate) fn service_unavailable(message: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, message)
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

/// Standard security headers applied to every response (`web.py:41-42`).
fn headers() -> [(header::HeaderName, &'static str); 2] {
    [
        (header::CACHE_CONTROL, "no-store"),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ]
}

fn error_response(status: StatusCode, message: &str) -> Response {
    (status, headers(), Json(json!({ "error": message }))).into_response()
}

/// 200 OK JSON response with standard no-store/nosniff headers.
pub(crate) fn json_ok<T: Serialize>(value: &T) -> Response {
    (StatusCode::OK, headers(), Json(value)).into_response()
}

/// 409 Conflict confirmation prompt: `{"error": "...", "confirm_required": true}`
/// (`runner.py:147-156` confirmation contract).
pub(crate) fn confirm_required(message: impl Into<String>) -> Response {
    let message = message.into();
    (
        StatusCode::CONFLICT,
        headers(),
        Json(json!({ "error": message, "confirm_required": true })),
    )
        .into_response()
}

/// 400 Bad Request carrying a machine-readable `detail` field for pipeline step failures.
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

/// Requires `Host` (lowercased, port stripped) to be `localhost` or `127.0.0.1` (`web.py:33-35`).
fn host_allowed(headers: &HeaderMap) -> bool {
    headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .map(|host| host.split(':').next().unwrap_or("").to_ascii_lowercase())
        .is_some_and(|host| host == "localhost" || host == "127.0.0.1")
}

/// Validates `Origin` on POST requests (`web.py:80-82` + GUI allowlist):
/// absent Origin (CLI/script) is allowed; otherwise must match `http://<Host>` or `GUI_ORIGINS`.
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

/// Requires media type `application/json`, ignoring parameters like `charset` (`web.py:83-84`).
fn content_type_ok(headers: &HeaderMap) -> bool {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
}

/// Body ceiling for face uploads (30 MB) to cover base64 expansion;
/// decoded image bytes are still bounded to 1 KB..20 MB in the handler.
pub(crate) const MAX_FACE_BODY_BYTES: usize = 30_000_000;

/// Matches the per-device face upload route `/api/fleet/<key>/face`.
fn is_face_path(path: &str) -> bool {
    path.starts_with("/api/fleet/") && path.ends_with("/face")
}

/// Enforces `Content-Length` bounds: 1 B..2.5 MB for standard routes, 1 B..30 MB for face uploads.
/// Missing or unparseable `Content-Length` is treated as 0 (rejected).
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

/// Global guard middleware: GET checks `Host` only; POST checks `Host` -> `Origin` ->
/// `Content-Type` -> `Content-Length` in strict `web.py:68-93` order.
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

/// Parses the request body as a JSON object; surfaces serde parse errors or the RS non-object error.
pub(crate) fn parse_object(body: &Bytes) -> Result<Map<String, Value>, ApiError> {
    let value: Value =
        serde_json::from_slice(body).map_err(|error| ApiError::bad_request(error.to_string()))?;
    match value {
        Value::Object(map) => Ok(map),
        _ => Err(ApiError::bad_request("Request must be a JSON object")),
    }
}
