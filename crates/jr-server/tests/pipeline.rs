//! One-click pipeline, device ops, and startup recovery integration tests
//! (`MockSpawner` + nonexistent ADB, no real device).

use std::{path::PathBuf, sync::Arc, time::Duration};

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use http_body_util::BodyExt;
use jr_engine::{ChannelMode, ChannelSpawner, Fleet, WatchdogPolicy, mock::MockSpawner};
use serde_json::{Value, json};
use tower::ServiceExt;

/// Default `Host` header (`security_layer` allows only `localhost` / `127.0.0.1`).
const HOST: &str = "127.0.0.1:8765";

/// Valid two-point route (spacing > 0.1 m).
const VALID_ROUTE: &str = r#"{"points":[{"lat":31.0,"lng":121.0},{"lat":31.01,"lng":121.01}]}"#;

/// Test fixture pairing the router with a temp state dir.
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

/// Standard test app with no recovery ledger.
fn app() -> TestApp {
    build_app(None)
}

/// Test app pre-seeded with `<state_dir>/fleet.json` for startup recovery tests.
fn app_with_fleet_json(contents: &str) -> TestApp {
    build_app(Some(contents))
}

fn build_app(recovery: Option<&str>) -> TestApp {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).expect("state dir");
    if let Some(contents) = recovery {
        std::fs::write(state_dir.join("fleet.json"), contents).expect("seed fleet.json");
    }
    let adb = Arc::new(jr_adb::Adb::from_path(PathBuf::from("/nonexistent")));
    let spawner: Arc<dyn ChannelSpawner> = Arc::new(MockSpawner::new(ChannelMode::Settings));
    let fleet = Fleet::new(
        spawner,
        Arc::clone(&adb),
        Some(state_dir),
        WatchdogPolicy::default(),
    );
    // `AppState::new` spawns startup recovery — must run inside a tokio runtime.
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

async fn get_json(app: &axum::Router, path: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .uri(path)
        .header(header::HOST, HOST)
        .body(Body::empty())
        .expect("request");
    send(app, request).await
}

async fn post_json(app: &axum::Router, path: &str, body: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::HOST, HOST)
        .header(header::CONTENT_LENGTH, body.len())
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))
        .expect("request");
    send(app, request).await
}

/// Connects a mock session via `/api/fleet/connect`.
async fn connect(app: &axum::Router, key: &str) {
    let body = json!({ "platform": "android", "udid": key }).to_string();
    let (status, value) = post_json(app, "/api/fleet/connect", &body).await;
    assert_eq!(status, StatusCode::OK, "connect {key}: {value}");
}

/// Connects a session and loads a valid route, leaving it in `ready` state.
async fn ready_with_route(app: &axum::Router, key: &str) {
    connect(app, key).await;
    let path = format!("/api/fleet/{key}/route");
    let (status, value) = post_json(app, &path, VALID_ROUTE).await;
    assert_eq!(status, StatusCode::OK, "route {key}: {value}");
}

/// Returns true if `steps` contains an entry with the given `step` name.
fn has_step(body: &Value, name: &str) -> bool {
    body["steps"]
        .as_array()
        .expect("steps array")
        .iter()
        .any(|step| step["step"] == name)
}

/// Finds the step JSON object by name (or `Value::Null` for diagnostic assertions).
fn step_state(body: &Value, name: &str) -> Value {
    body["steps"]
        .as_array()
        .expect("steps array")
        .iter()
        .find(|step| step["step"] == name)
        .cloned()
        .unwrap_or(Value::Null)
}

#[tokio::test]
async fn run_pipeline_on_ready_session_reaches_playing() {
    let app = app();
    ready_with_route(&app, "dev-run").await;

    let (status, body) = post_json(&app, "/api/fleet/dev-run/run", "{}").await;
    assert_eq!(status, StatusCode::OK, "run: {body}");
    assert!(body["ok"].as_bool().unwrap_or(false), "body: {body}");
    assert!(has_step(&body, "start"), "start step missing: {body}");
    assert!(
        step_state(&body, "start")["ok"].as_bool().unwrap_or(false),
        "start failed: {body}"
    );
    assert!(
        step_state(&body, "status")["detail"]
            .as_str()
            .expect("status detail")
            .starts_with("state=playing"),
        "final status: {body}"
    );

    let (status, body) = get_json(&app, "/api/status").await;
    assert_eq!(status, StatusCode::OK, "status: {body}");
    assert_eq!(body["state"], "playing");
}

#[tokio::test]
async fn run_pipeline_playing_requires_confirm_then_restarts() {
    let app = app();
    ready_with_route(&app, "dev-replay").await;
    let (status, body) = post_json(&app, "/api/fleet/dev-replay/start", "{}").await;
    assert_eq!(status, StatusCode::OK, "start: {body}");
    assert_eq!(body["state"], "playing");

    let (status, body) = post_json(&app, "/api/fleet/dev-replay/run", "{}").await;
    assert_eq!(status, StatusCode::CONFLICT, "body: {body}");
    assert!(
        body["confirm_required"].as_bool().unwrap_or(false),
        "body: {body}"
    );

    let (status, body) = post_json(&app, "/api/fleet/dev-replay/run", r#"{"confirm":true}"#).await;
    assert_eq!(status, StatusCode::OK, "confirm run: {body}");
    assert!(body["ok"].as_bool().unwrap_or(false), "body: {body}");
    assert!(has_step(&body, "stop"), "stop step missing: {body}");
    assert!(has_step(&body, "start"), "start step missing: {body}");

    let (status, body) = get_json(&app, "/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["state"], "playing");
}

#[tokio::test]
async fn stop_pipeline_playing_requires_confirm_then_disconnects() {
    let app = app();
    ready_with_route(&app, "dev-stop").await;
    let (status, body) = post_json(&app, "/api/fleet/dev-stop/start", "{}").await;
    assert_eq!(status, StatusCode::OK, "start: {body}");

    let (status, body) = post_json(&app, "/api/fleet/dev-stop/stop-pipeline", "{}").await;
    assert_eq!(status, StatusCode::CONFLICT, "body: {body}");
    assert!(
        body["confirm_required"].as_bool().unwrap_or(false),
        "body: {body}"
    );

    let (status, body) = post_json(
        &app,
        "/api/fleet/dev-stop/stop-pipeline",
        r#"{"confirm":true}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "stop-pipeline: {body}");
    assert!(body["ok"].as_bool().unwrap_or(false), "body: {body}");
    let disconnect = step_state(&body, "disconnect");
    assert!(
        disconnect["ok"].as_bool().unwrap_or(false),
        "disconnect step: {body}"
    );
    assert!(has_step(&body, "pause"), "pause step missing: {body}");
    assert!(has_step(&body, "stop"), "stop step missing: {body}");

    // Session is removed from the fleet after disconnect.
    let (status, body) = get_json(&app, "/api/fleet").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body["sessions"]
            .as_array()
            .expect("sessions")
            .iter()
            .all(|session| session["key"] != "dev-stop"),
        "session should be gone: {body}"
    );
}

#[tokio::test]
async fn device_log_reports_adb_failure() {
    let app = app();
    connect(&app, "dev-log").await;

    let (status, body) = get_json(&app, "/api/fleet/dev-log/device-log?lines=10").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert!(
        body["error"]
            .as_str()
            .is_some_and(|error| !error.is_empty()),
        "body: {body}"
    );
}

#[tokio::test]
async fn wifi_enable_reports_tcpip_failure() {
    let app = app();
    let (status, body) =
        post_json(&app, "/api/fleet/wifi-enable", r#"{"serial":"dev-wifi"}"#).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    let error = body["error"].as_str().expect("error text");
    assert!(error.contains("tcpip"), "body: {body}");
    assert!(
        body["detail"]
            .as_str()
            .is_some_and(|detail| !detail.is_empty()),
        "body: {body}"
    );
}

#[tokio::test]
async fn startup_restores_saved_session_and_guard() {
    let fleet_json = json!({
        "sessions": [{
            "key": "rec-dev",
            "target": { "kind": "udid", "value": "rec-dev" },
            "guard": true
        }]
    })
    .to_string();
    let app = app_with_fleet_json(&fleet_json);

    // Startup recovery runs asynchronously via `tokio::spawn` — poll up to 2 s.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        let (status, body) = get_json(&app, "/api/fleet").await;
        assert_eq!(status, StatusCode::OK, "fleet: {body}");
        let has_session = body["sessions"]
            .as_array()
            .expect("sessions")
            .iter()
            .any(|session| session["key"] == "rec-dev");
        let has_guard = body["guards"]
            .as_object()
            .expect("guards")
            .get("rec-dev")
            .is_some_and(|guard| guard["running"] == true);
        if has_session && has_guard {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "recovery timeout: {body}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}
