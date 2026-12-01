//! Multi-device fleet API integration tests (`MockSpawner` + nonexistent ADB, no real device).
//!
//! Covers fleet aggregation, duplicate connect rejection, active-session binding, prepare
//! conflict, registry CRUD, import/route, face guards, and missing-magick error path.

use std::{path::PathBuf, sync::Arc};

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use base64::Engine as _;
use http_body_util::BodyExt;
use jr_engine::{ChannelMode, ChannelSpawner, Fleet, WatchdogPolicy, mock::MockSpawner};
use serde_json::{Value, json};
use tower::ServiceExt;

/// Default `Host` header (`security_layer` allows only `localhost` / `127.0.0.1`).
const HOST: &str = "127.0.0.1:8765";

/// Valid two-point route (spacing > 0.1 m).
const VALID_ROUTE: &str = r#"{"points":[{"lat":31.0,"lng":121.0},{"lat":31.01,"lng":121.01}]}"#;

/// Test fixture pairing the router with a temp dir for registry, face images, and sessions.
struct TestApp {
    router: axum::Router,
    dir: tempfile::TempDir,
}

impl std::ops::Deref for TestApp {
    type Target = axum::Router;

    fn deref(&self) -> &Self::Target {
        &self.router
    }
}

impl TestApp {
    fn dir(&self) -> &std::path::Path {
        self.dir.path()
    }

    fn registry_path(&self) -> PathBuf {
        self.dir().join("devices.json")
    }
}

fn app() -> TestApp {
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
        dir,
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

#[tokio::test]
async fn fleet_lists_two_sessions_and_discovery_mapping() {
    let app = app();
    connect(&app, "dev-a").await;
    connect(&app, "dev-b").await;

    let (status, body) = get_json(&app, "/api/fleet").await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    let sessions = body["sessions"].as_array().expect("sessions");
    assert_eq!(sessions.len(), 2);
    let keys: Vec<&str> = sessions
        .iter()
        .map(|session| session["key"].as_str().expect("key"))
        .collect();
    assert!(keys.contains(&"dev-a"), "keys: {keys:?}");
    assert!(keys.contains(&"dev-b"), "keys: {keys:?}");
    for session in sessions {
        assert_eq!(session["status"]["state"], "ready");
        assert_eq!(session["status"]["connected"], true);
    }
    assert_eq!(body["active"], "dev-b");
    // Nonexistent ADB yields an empty `discovered` array in the RS device list shape.
    assert!(
        body["discovered"]
            .as_array()
            .expect("discovered array")
            .is_empty()
    );
    assert!(
        body["registry"]
            .as_array()
            .expect("registry array")
            .is_empty()
    );
    assert!(
        body["guards"]
            .as_object()
            .expect("guards object")
            .is_empty()
    );
}

#[tokio::test]
async fn duplicate_connect_is_rejected() {
    let app = app();
    connect(&app, "dev-dup").await;

    let body = json!({ "platform": "android", "udid": "dev-dup" }).to_string();
    let (status, value) = post_json(&app, "/api/fleet/connect", &body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {value}");
    assert_eq!(
        value["error"],
        "device dev-dup already has an active session"
    );
}

#[tokio::test]
async fn status_follows_active_session() {
    let app = app();
    let (status, body) = get_json(&app, "/api/status").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"], "no active device");

    let (status, body) = post_json(
        &app,
        "/api/connect",
        r#"{"platform":"android","udid":"m1-device"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["state"], "ready");

    let (status, body) = get_json(&app, "/api/status").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["udid"], "m1-device");
}

#[tokio::test]
async fn prepare_conflicts_with_playing_session() {
    let app = app();
    connect(&app, "dev-play").await;
    let (status, body) = post_json(&app, "/api/fleet/dev-play/route", VALID_ROUTE).await;
    assert_eq!(status, StatusCode::OK, "route: {body}");
    let (status, body) = post_json(&app, "/api/fleet/dev-play/start", "{}").await;
    assert_eq!(status, StatusCode::OK, "start: {body}");
    assert_eq!(body["state"], "playing");

    let (status, body) = post_json(&app, "/api/fleet/prepare", r#"{"serial":"dev-play"}"#).await;
    assert_eq!(status, StatusCode::CONFLICT, "body: {body}");
    assert!(
        body["error"].as_str().expect("error text").contains("播放"),
        "body: {body}"
    );
}

#[tokio::test]
async fn registry_get_shape_and_invalid_alias_rejected() {
    let app = app();
    let entry = json!({
        "serial": "SERIAL-1",
        "wifi": "192.168.1.20:5555",
        "port": 8765,
        "mode": "auto",
        "cadence": 131,
        "speed_kmh": 13.33,
        "face": "",
        "jrdevice": ""
    });
    let doc = json!({ "dev_a": entry }).to_string();
    std::fs::write(app.registry_path(), doc).expect("write registry");

    let (status, body) = get_json(&app, "/api/registry").await;
    assert_eq!(status, StatusCode::OK, "body: {body}");
    assert_eq!(body["devices"]["dev_a"]["serial"], "SERIAL-1");
    assert_eq!(body["devices"]["dev_a"]["port"], 8765);
    assert_eq!(body["devices"]["dev_a"]["mode"], "auto");

    let invalid = json!({
        "devices": {
            "Bad-Alias": {
                "serial": "SERIAL-2",
                "port": 8766,
                "mode": "testprovider"
            }
        }
    })
    .to_string();
    let (status, body) = post_json(&app, "/api/registry", &invalid).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert!(
        body["error"]
            .as_str()
            .expect("error text")
            .contains("ascii snake_case"),
        "body: {body}"
    );
}

#[tokio::test]
async fn fleet_import_and_route_round_trip() {
    let app = app();
    connect(&app, "dev-route").await;

    let gpx = r#"<gpx><trk><trkseg><trkpt lat="31.0" lon="121.0"/><trkpt lat="31.01" lon="121.01"/></trkseg></trk></gpx>"#;
    let payload = json!({ "gpx": gpx }).to_string();
    let (status, body) = post_json(&app, "/api/fleet/dev-route/import", &payload).await;
    assert_eq!(status, StatusCode::OK, "import: {body}");
    assert_eq!(body["name"], "Route");
    let points = body["points"].as_array().expect("points");
    assert_eq!(points.len(), 2);
    assert_eq!(points[0]["lat"], 31.0);
    assert_eq!(points[0]["lng"], 121.0);

    let (status, body) = post_json(&app, "/api/fleet/dev-route/route", VALID_ROUTE).await;
    assert_eq!(status, StatusCode::OK, "route: {body}");
    assert_eq!(body["route"]["name"], "Route");
    assert_eq!(body["route"]["points"].as_array().expect("points").len(), 2);
}

#[tokio::test]
async fn guard_start_reports_running_then_stops() {
    let app = app();
    connect(&app, "dev-guard").await;

    let (status, body) = post_json(&app, "/api/fleet/dev-guard/guard-start", "{}").await;
    assert_eq!(status, StatusCode::OK, "guard-start: {body}");
    assert_eq!(body["report"]["running"], true);

    let (status, body) = get_json(&app, "/api/fleet").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["guards"]["dev-guard"]["running"], true);

    let (status, body) = post_json(&app, "/api/fleet/dev-guard/guard-stop", "{}").await;
    assert_eq!(status, StatusCode::OK, "guard-stop: {body}");
    assert_eq!(body["ok"], true);

    let (status, body) = get_json(&app, "/api/fleet").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        body["guards"]
            .as_object()
            .expect("guards object")
            .get("dev-guard")
            .is_none()
    );
}

#[tokio::test]
async fn face_without_magick_reports_magick_error() {
    let app = app();
    connect(&app, "dev-face").await;

    // Filename validation runs before magick lookup or disk write (`main.py:112-117`).
    let bad_name = json!({ "filename": "../evil.png", "data_b64": "" }).to_string();
    let (status, body) = post_json(&app, "/api/fleet/dev-face/face", &bad_name).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert!(
        body["error"]
            .as_str()
            .expect("error text")
            .contains("文件名"),
        "body: {body}"
    );

    // Skip missing-magick assertion when ImageMagick is installed on the host.
    if magick_available() {
        eprintln!("skip: magick installed, face error path not exercisable");
        return;
    }
    let png = vec![0x89_u8; 1_100];
    let payload = json!({
        "filename": "face_upload.png",
        "data_b64": base64::engine::general_purpose::STANDARD.encode(png),
    })
    .to_string();
    let (status, body) = post_json(&app, "/api/fleet/dev-face/face", &payload).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "body: {body}");
    assert!(
        body["error"]
            .as_str()
            .expect("error text")
            .to_ascii_lowercase()
            .contains("magick"),
        "body: {body}"
    );
}

/// Mirrors the handler's ImageMagick lookup chain (`RUNST_MAGICK` -> `PATH` -> `/usr/bin/magick`).
fn magick_available() -> bool {
    if let Some(configured) = std::env::var_os("RUNST_MAGICK")
        && PathBuf::from(configured).is_file()
    {
        return true;
    }
    if let Some(paths) = std::env::var_os("PATH")
        && std::env::split_paths(&paths)
            .map(|dir| dir.join("magick"))
            .any(|candidate| candidate.is_file())
    {
        return true;
    }
    PathBuf::from("/usr/bin/magick").is_file()
}

#[tokio::test]
async fn pair_rejects_bad_code() {
    let app = app();
    let (status, body) = post_json(
        &app,
        "/api/fleet/pair",
        r#"{"address":"192.168.1.9:40000","code":"12"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(body.to_string().contains("six digits"), "body: {body}");
}

#[tokio::test]
async fn fleet_settings_apply_and_lock_while_playing() {
    let app = app();
    connect(&app, "dev-s").await;

    // Unknown session returns 400 (regression guard for per-key settings routing).
    let body = r#"{"speed_kmh":10.5,"interval":1.0,"speed_variation_pct":0.0,"lateral_variation_m":0.0,"variation_period":10.0,"loop":true,"random_seed":7}"#;
    let (status, value) = post_json(&app, "/api/fleet/nope/settings", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "unknown: {value}");
    assert_eq!(value["error"], "no such session: nope");

    // Ready state: full 7-field settings payload takes effect and returns session status.
    let (status, value) = post_json(&app, "/api/fleet/dev-s/settings", body).await;
    assert_eq!(status, StatusCode::OK, "settings: {value}");
    assert_eq!(value["state"], "ready");
    assert_eq!(value["settings"]["speed_kmh"], 10.5);
    assert_eq!(value["settings"]["random_seed"], 7);

    // Locked while playing (RS error text).
    let (status, value) = post_json(&app, "/api/fleet/dev-s/route", VALID_ROUTE).await;
    assert_eq!(status, StatusCode::OK, "route: {value}");
    let (status, value) = post_json(&app, "/api/fleet/dev-s/start", "{}").await;
    assert_eq!(status, StatusCode::OK, "start: {value}");
    let (status, value) = post_json(&app, "/api/fleet/dev-s/settings", body).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "playing lock: {value}");
    assert_eq!(value["error"], "Pause before changing parameters");
}

#[tokio::test]
async fn offline_adb_unavailable_preserves_ledger_and_gates_adb_routes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let state_dir = dir.path().join("state");
    std::fs::create_dir_all(&state_dir).expect("state dir");
    let fleet_file = state_dir.join("fleet.json");
    let original_ledger = r#"{"sessions":[{"key":"dev-saved","target":{"kind":"udid","value":"dev-saved"},"guard":true,"playing":false}]}"#;
    std::fs::write(&fleet_file, original_ledger).expect("seed fleet.json");

    let adb = Arc::new(jr_adb::Adb::unavailable());
    let spawner: Arc<dyn ChannelSpawner> = Arc::new(MockSpawner::new(ChannelMode::Settings));
    let fleet = Fleet::new_offline(spawner, Arc::clone(&adb), WatchdogPolicy::default());
    let state = jr_server::AppState::new(
        fleet,
        adb,
        dir.path().join("devices.json"),
        dir.path().join("face"),
    );
    let router = jr_server::router(state);

    let (status, value) = get_json(&router, "/api/fleet").await;
    assert_eq!(status, StatusCode::OK, "fleet offline: {value}");
    assert_eq!(value["adb"]["available"], false);
    assert!(
        value["adb"]["message"]
            .as_str()
            .is_some_and(|m| m.contains("ADB not found")),
        "missing adb message: {value}"
    );
    assert_eq!(value["discovered"], json!([]));

    let (status, value) = get_json(&router, "/api/health").await;
    assert_eq!(status, StatusCode::OK, "health offline: {value}");

    let (status, value) = post_json(
        &router,
        "/api/fleet/connect",
        r#"{"platform":"android","udid":"dev-1"}"#,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "connect: {value}");
    assert!(
        value["error"]
            .as_str()
            .is_some_and(|m| m.contains("ADB not found")),
        "connect error: {value}"
    );

    let (status, value) = post_json(&router, "/api/fleet/onboard", r#"{"serial":"dev-1"}"#).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "onboard: {value}");

    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    let after_ledger = std::fs::read_to_string(&fleet_file).expect("read seeded fleet.json");
    assert_eq!(
        after_ledger, original_ledger,
        "offline mode must preserve fleet.json"
    );
}
