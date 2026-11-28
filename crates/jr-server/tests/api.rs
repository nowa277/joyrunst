//! `jr-server` integration tests — RS `web.py` wire contract exercised via `tower::ServiceExt::oneshot`.
//!
//! Runs fully offline with `MockSpawner` and `Adb::from_path("/nonexistent")` (no device/adb).

use std::{path::PathBuf, sync::Arc};

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use jr_engine::{ChannelMode, ChannelSpawner, Fleet, WatchdogPolicy, mock::MockSpawner};
use serde_json::{Value, json};
use tower::ServiceExt;

/// Default `Host` header (guard layer allows only `localhost` / `127.0.0.1`).
const HOST: &str = "127.0.0.1:8765";

/// Test fixture pairing the router with a temp state dir for fleet session files.
struct TestApp {
    router: axum::Router,
    _dir: tempfile::TempDir,
}

impl std::ops::Deref for TestApp {
    type Target = axum::Router;

    fn deref(&self) -> &Self::Target {
        &self.router
    }
}

/// Builds a deviceless router backed by a `Settings`-mode `MockSpawner`.
fn router() -> TestApp {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).expect("state dir");
    let adb = Arc::new(jr_adb::Adb::from_path(PathBuf::from("/nonexistent")));
    let spawner: Arc<dyn ChannelSpawner> = Arc::new(MockSpawner::new(ChannelMode::Settings));
    let fleet = Fleet::new(
        spawner,
        Arc::clone(&adb),
        Some(state_dir),
        WatchdogPolicy::default(),
    );
    let state = jr_server::AppState::new(
        fleet,
        adb,
        dir.path().join("devices.json"),
        dir.path().join("face"),
    );
    TestApp {
        router: jr_server::router(state),
        _dir: dir,
    }
}

async fn send(app: &axum::Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(request).await.expect("oneshot");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

async fn get_json(app: &axum::Router, path: &str, host: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .uri(path)
        .header(header::HOST, host)
        .body(Body::empty())
        .expect("request");
    send(app, request).await
}

#[allow(clippy::too_many_arguments)]
async fn post_raw(
    app: &axum::Router,
    path: &str,
    host: &str,
    origin: Option<&str>,
    content_type: Option<&str>,
    body: &str,
) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::HOST, host)
        // Real HTTP clients send Content-Length for fixed bodies; oneshot does not add it automatically.
        .header(header::CONTENT_LENGTH, body.len());
    if let Some(origin) = origin {
        builder = builder.header(header::ORIGIN, origin);
    }
    if let Some(content_type) = content_type {
        builder = builder.header(header::CONTENT_TYPE, content_type);
    }
    let request = builder.body(Body::from(body.to_owned())).expect("request");
    send(app, request).await
}

/// Standard script-style POST (no `Origin`, `Content-Type: application/json`).
async fn post_json(app: &axum::Router, path: &str, body: &str) -> (StatusCode, Value) {
    post_raw(app, path, HOST, None, Some("application/json"), body).await
}

/// Valid two-point route (spacing > 0.1 m).
const VALID_ROUTE: &str = r#"{"points":[{"lat":31.0,"lng":121.0},{"lat":31.01,"lng":121.01}]}"#;

#[tokio::test]
async fn status_requires_active_session_and_matches_rs_shape() {
    let app = router();
    // Single-device endpoints return 400 when no session is active (`/api/health` exempt).
    let (status, body) = get_json(&app, "/api/status", HOST).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "no active device");

    let (status, body) = post_json(
        &app,
        "/api/connect",
        r#"{"platform":"android","udid":"mock-device"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");

    let (status, body) = get_json(&app, "/api/status", HOST).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "ready");
    assert_eq!(body["connected"], true);
    assert_eq!(body["udid"], "mock-device");
    assert_eq!(body["platform"], "android");
    assert!(!body["diagnostics"].is_null());
    assert!(body["devices"].as_array().expect("devices").is_empty());
    assert!(body["discovery_error"].is_null());
    assert!(body["error"].is_null());
    assert_eq!(body["route"]["name"], "");
    assert!(
        body["route"]["points"]
            .as_array()
            .expect("route points")
            .is_empty()
    );
    assert!(body["real_current"].is_null());
    assert!(body["wda_error"].is_null());
    let settings = body["settings"].as_object().expect("settings object");
    assert_eq!(settings.len(), 7);
    assert_eq!(body["settings"]["loop"], false);
    assert_eq!(body["settings"]["speed_kmh"], 5.0);
    assert_eq!(body["settings"]["interval"], 1.0);
    assert_eq!(body["settings"]["speed_variation_pct"], 10.0);
    assert_eq!(body["settings"]["lateral_variation_m"], 1.0);
    assert_eq!(body["settings"]["variation_period"], 12.0);
    assert_eq!(body["settings"]["random_seed"], 42);
    assert!(body["current"].is_null());
    assert_eq!(body["speed_kmh"], 0.0);
    assert_eq!(body["distance_m"], 0.0);
    assert_eq!(body["elapsed_s"], 0.0);
    assert_eq!(body["total_m"], 0.0);
    assert_eq!(body["laps"], 0);
}

#[tokio::test]
async fn connect_reaches_ready() {
    let app = router();
    let (status, body) = post_json(
        &app,
        "/api/connect",
        r#"{"platform":"android","udid":"mock-device"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["state"], "ready");
    assert_eq!(body["connected"], true);
    assert_eq!(body["udid"], "mock-device");
}

#[tokio::test]
async fn connect_auto_selects_without_target() {
    let app = router();
    let (status, body) = post_json(&app, "/api/connect", r#"{"platform":"android"}"#).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["state"], "ready");
    assert_eq!(body["connected"], true);
}

#[tokio::test]
async fn connect_rejects_non_android_platform() {
    let app = router();
    let (status, body) = post_json(&app, "/api/connect", r#"{"platform":"ios"}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Platform must be ios or android");
}

#[tokio::test]
async fn route_validation_error_texts_match_rs() {
    let app = router();
    let (status, body) = post_json(&app, "/api/route", r#"{"points":[]}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Route must contain 2 to 10000 nodes");

    // Coordinate range and zero-length validation run in the engine (requires active session).
    let (status, body) = post_json(&app, "/api/connect", r#"{"platform":"android"}"#).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");

    let (status, body) = post_json(
        &app,
        "/api/route",
        r#"{"points":[{"lat":90,"lng":0},{"lat":91,"lng":0}]}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        body["error"],
        "Coordinates out of range (latitude -85..85, longitude -180..180)"
    );

    let (status, body) = post_json(
        &app,
        "/api/route",
        r#"{"points":[{"lat":31.0,"lng":121.0},{"lat":31.0,"lng":121.0}]}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Route must have a non-zero length");
}

#[tokio::test]
async fn playing_locks_route_settings_connect() {
    let app = router();
    let (status, body) = post_json(&app, "/api/connect", r#"{"platform":"android"}"#).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let (status, body) = post_json(&app, "/api/route", VALID_ROUTE).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let (status, body) = post_json(&app, "/api/start", "{}").await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["state"], "playing");

    let (status, body) = post_json(&app, "/api/route", VALID_ROUTE).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Stop playback before replacing the route");

    let (status, body) = post_json(&app, "/api/settings", r#"{"speed_kmh":9}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Pause before changing parameters");

    let (status, body) = post_json(&app, "/api/connect", r#"{"platform":"android"}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Stop before changing the device");
}

#[tokio::test]
async fn settings_merge_defaults_and_reject_unknown_field() {
    let app = router();
    let (status, body) = post_json(&app, "/api/connect", r#"{"platform":"android"}"#).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let (status, body) = post_json(&app, "/api/settings", r#"{"speed_kmh":13.33}"#).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["settings"]["speed_kmh"], 13.33);
    // Default merging: omitted `loop` stays false.
    assert_eq!(body["settings"]["loop"], false);
    assert_eq!(body["settings"]["interval"], 1.0);
    assert_eq!(body["settings"]["random_seed"], 42);

    let (status, body) = post_json(&app, "/api/settings", r#"{"speed_kmh":13.33,"bogus":1}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Unknown settings");
}

#[tokio::test]
async fn import_valid_doctype_oversize_and_name_truncation() {
    let app = router();
    let gpx = r#"<gpx><trk><trkseg><trkpt lat="31.0" lon="121.0"/><trkpt lat="31.01" lon="121.01"/></trkseg></trk></gpx>"#;

    let (status, body) = post_json(&app, "/api/import", &json!({ "gpx": gpx }).to_string()).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let points = body["points"].as_array().expect("points");
    assert_eq!(points.len(), 2);
    assert_eq!(points[0]["lat"], 31.0);
    assert_eq!(points[0]["lng"], 121.0);
    assert_eq!(body["name"], "Route");

    let (status, body) = post_json(
        &app,
        "/api/import",
        &json!({ "gpx": "<gpx><!DOCTYPE gpx></gpx>" }).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "XML entities are not supported");

    // >2 MB GPX inside the 2.5 MB body limit triggers `GpxError::TooLarge`.
    let oversize = format!("{{\"gpx\":\"{}\"}}", "x".repeat(2_100_000));
    let (status, body) = post_json(&app, "/api/import", &oversize).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "GPX exceeds 2 MB");

    let (status, body) = post_json(
        &app,
        "/api/import",
        &json!({ "gpx": gpx, "name": "a".repeat(130) }).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "a".repeat(120));
}

#[tokio::test]
async fn position_out_of_range_rejected() {
    let app = router();
    let (status, body) = post_json(&app, "/api/connect", r#"{"platform":"android"}"#).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");

    let (status, body) = post_json(&app, "/api/position", r#"{"lat":90,"lng":0}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Invalid coordinates");
}

#[tokio::test]
async fn host_denied_origin_denied_and_tauri_origin_allowed() {
    let app = router();

    let (status, body) = get_json(&app, "/api/status", "evil.com:9999").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "Host denied");

    let (status, body) = post_raw(
        &app,
        "/api/clear-route",
        HOST,
        Some("https://evil.com"),
        Some("application/json"),
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(body["error"], "Origin denied");

    // Single-device endpoints require an active session first.
    let (status, body) = post_json(&app, "/api/connect", r#"{"platform":"android"}"#).await;
    assert_eq!(status, StatusCode::OK, "body: {body}");

    // Tauri GUI origin is allowlisted.
    let (status, body) = post_raw(
        &app,
        "/api/clear-route",
        HOST,
        Some("tauri://localhost"),
        Some("application/json"),
        "{}",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["state"], "ready");
}

#[tokio::test]
async fn content_type_body_length_and_object_guards() {
    let app = router();

    let (status, body) = post_raw(&app, "/api/clear-route", HOST, None, None, "{}").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Content-Type must be application/json");

    let (status, body) = post_raw(
        &app,
        "/api/clear-route",
        HOST,
        None,
        Some("application/json"),
        "",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "empty body case: {body}");
    assert_eq!(body["error"], "Request must be between 1 byte and 2.5 MB");

    let (status, body) = post_raw(
        &app,
        "/api/clear-route",
        HOST,
        None,
        Some("application/json"),
        "[1]",
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "Request must be a JSON object");
}

#[tokio::test]
async fn health_shape() {
    let app = router();
    let (status, body) = get_json(&app, "/api/health", HOST).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["app"], "ios-location-controller");
    assert_eq!(body["version"], "2.0");
}
