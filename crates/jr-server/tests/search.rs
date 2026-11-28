//! `/api/search` integration tests — RS `web.py:94-105` Nominatim proxy contract.
//!
//! Uses a local mock HTTP server (`127.0.0.1:0`) with no external network access;
//! verifies outbound query params, fixed User-Agent, response mapping, and error handling.

use std::{
    path::PathBuf,
    sync::{Arc, Mutex},
};

use axum::{
    Router,
    body::Body,
    extract::State as AxumState,
    http::{HeaderMap, Request, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::get,
};
use http_body_util::BodyExt;
use jr_engine::{ChannelMode, ChannelSpawner, Fleet, WatchdogPolicy, mock::MockSpawner};
use serde_json::{Value, json};
use tower::ServiceExt;

/// Default `Host` header (guard layer allows only `localhost` / `127.0.0.1`).
const HOST: &str = "127.0.0.1:8765";
/// Fixed User-Agent required by RS `web.py:100`.
const EXPECTED_UA: &str = "RouteStudio/2.0 local location test tool";

/// Request metadata captured by the mock upstream.
#[derive(Debug, Clone)]
struct Captured {
    query: Option<String>,
    user_agent: Option<String>,
}

/// Canned response state for the mock Nominatim server.
#[derive(Clone)]
struct Upstream {
    status: u16,
    body: String,
    captured: Arc<Mutex<Option<Captured>>>,
}

async fn upstream_search(
    AxumState(upstream): AxumState<Upstream>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    *upstream.captured.lock().expect("captured lock") = Some(Captured {
        query: uri.query().map(str::to_owned),
        user_agent: headers
            .get(header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned),
    });
    let status = StatusCode::from_u16(upstream.status).expect("status");
    (status, upstream.body.clone()).into_response()
}

/// Spawns a local mock upstream and returns `(base_url, captured_slot)`.
async fn spawn_upstream(status: u16, body: String) -> (String, Arc<Mutex<Option<Captured>>>) {
    let captured = Arc::new(Mutex::new(None));
    let app = Router::new()
        .route("/search", get(upstream_search))
        .with_state(Upstream {
            status,
            body,
            captured: Arc::clone(&captured),
        });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind mock upstream");
    let address = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, app)
            .await
            .expect("serve mock upstream");
    });
    (format!("http://{address}"), captured)
}

/// Test fixture pointing `search_base` at the mock upstream with a deviceless `MockSpawner`.
struct TestApp {
    router: Router,
    _dir: tempfile::TempDir,
}

impl std::ops::Deref for TestApp {
    type Target = Router;

    fn deref(&self) -> &Self::Target {
        &self.router
    }
}

fn app(search_base: &str) -> TestApp {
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
    )
    .with_search_base(search_base.to_owned());
    TestApp {
        router: jr_server::router(state),
        _dir: dir,
    }
}

async fn post_json(app: &Router, path: &str, body: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(path)
        .header(header::HOST, HOST)
        .header(header::CONTENT_LENGTH, body.len())
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_owned()))
        .expect("request");
    let response = app.clone().oneshot(request).await.expect("oneshot");
    let status = response.status();
    let bytes = response
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn search_rejects_invalid_queries() {
    let app = app("http://127.0.0.1:1");
    let too_long = json!({ "query": "地".repeat(201) }).to_string();
    for body in [
        // Missing query, empty, whitespace-only, >200 chars, or non-string (strict vs Python str()).
        r#"{}"#.to_owned(),
        json!({ "query": "" }).to_string(),
        json!({ "query": "   " }).to_string(),
        too_long,
        json!({ "query": 123 }).to_string(),
    ] {
        let (status, value) = post_json(&app, "/api/search", &body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "body={body}");
        assert_eq!(value["error"], "请输入有效地点", "body={body}");
    }
}

#[tokio::test]
async fn search_forwards_rs_request_and_maps_results() {
    let long_name = "名".repeat(350);
    let upstream_body = json!([
        { "display_name": long_name, "lat": "31.2304", "lon": "121.4737" },
        { "display_name": "Second", "lat": "-1.5", "lon": "2.5" },
        // Extra upstream fields are ignored.
        { "display_name": "Third", "lat": "0", "lon": "0", "place_id": 42 }
    ])
    .to_string();
    let (base, captured) = spawn_upstream(200, upstream_body).await;
    let app = app(&base);
    let (status, value) = post_json(
        &app,
        "/api/search",
        &json!({ "query": "  人民广场 " }).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let results = value["results"].as_array().expect("results array");
    assert_eq!(results.len(), 3);
    // Truncate `name` to 300 chars (`str(...)[:300]`).
    assert_eq!(
        results[0]["name"].as_str().expect("name").chars().count(),
        300
    );
    assert_eq!(results[0]["lat"], 31.2304);
    // Map upstream `lon` to response `lng` (`web.py:104`).
    assert_eq!(results[0]["lng"], 121.4737);
    assert_eq!(results[1]["lng"], 2.5);
    assert_eq!(results[2]["name"], "Third");

    let captured = captured.lock().expect("captured").clone().expect("hit");
    let query = captured.query.expect("query string");
    assert!(
        query.contains("q=%E4%BA%BA%E6%B0%91%E5%B9%BF%E5%9C%BA"),
        "q 应为去空白后的 UTF-8 百分号编码: {query}"
    );
    assert!(query.contains("format=jsonv2"), "{query}");
    assert!(query.contains("limit=5"), "{query}");
    assert!(query.contains("addressdetails=1"), "{query}");
    assert_eq!(captured.user_agent.as_deref(), Some(EXPECTED_UA));
}

#[tokio::test]
async fn search_upstream_http_error_is_400() {
    let (base, _captured) = spawn_upstream(500, "boom".to_owned()).await;
    let app = app(&base);
    let (status, value) = post_json(
        &app,
        "/api/search",
        &json!({ "query": "人民广场" }).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "HTTP Error 500: Internal Server Error");
}

#[tokio::test]
async fn search_invalid_coordinates_is_400() {
    let (base, _captured) = spawn_upstream(
        200,
        json!([{ "display_name": "bad", "lat": "abc", "lon": "1.0" }]).to_string(),
    )
    .await;
    let app = app(&base);
    let (status, value) = post_json(
        &app,
        "/api/search",
        &json!({ "query": "人民广场" }).to_string(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value["error"], "Invalid search result coordinates");
}
