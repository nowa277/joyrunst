//! `jr-server` — joyrunst HTTP server providing the RouteStudio `/api/*` compatibility
//! surface (axum), multi-device fleet API, one-click pipelines, device onboarding, and
//! startup session recovery.
//!
//! Behavioral baseline: `reference/mockrunning/src/ios_location_controller/web.py` +
//! `playback.py` (`controller.call`) and `reference/webui/main.py`.
//! Wire contracts: `docs/background/protocol.md` §1 (endpoints/errors) and §5 (guards).
//! All state transitions serialize through [`jr_engine::Handle`]; success returns the
//! latest status snapshot, failure returns 400 `{"error": "<message>"}`.
//!
//! Single-device RS endpoints bind to [`jr_engine::Fleet::active_key`]: when no session
//! is active they return 400 `{"error":"no active device"}`. Stateless `/api/health`
//! and `/api/import` remain available without an active session.

mod dto;
mod fleet;
mod guard;
mod onboard;
mod pipeline;
mod search;

use std::{
    collections::{HashMap, HashSet},
    net::Ipv4Addr,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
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

/// Default route name when omitted (`web.py:92`).
pub(crate) const DEFAULT_NAME: &str = "Route";
/// Maximum route name length in characters (`playback.py:50, 121`).
pub(crate) const NAME_MAX_CHARS: usize = 120;

/// Shared server state holding the multi-device fleet, ADB handle, device registry,
/// active face-guard tasks, and per-device pipeline exclusion set.
///
/// Direct ADB steps (`prepare`, `onboard`, `face`, `step-cadence`) use `adb` directly,
/// while state-machine operations serialize through `fleet`.
pub struct AppState {
    fleet: Arc<Fleet>,
    adb: Arc<Adb>,
    registry: jr_registry::Registry,
    guards: Arc<Mutex<HashMap<String, GuardHandle>>>,
    face_dir: PathBuf,
    /// Geocoding upstream base URL (defaults to public Nominatim; overridable in tests).
    search_base: String,
    /// Per-device pipeline exclusion set (at most one active pipeline per device key).
    pipeline_busy: Arc<Mutex<HashSet<String>>>,
}

/// Guard polling interval used when restoring guards on startup (`--interval 1.5`).
const RECOVERY_GUARD_INTERVAL: Duration = Duration::from_millis(1_500);

impl AppState {
    /// Builds shared server state. `registry_path` points to `devices.json` (auto-backed up
    /// on save); `face_dir` stores uploaded face source images (created on demand).
    ///
    /// Spawns a best-effort startup recovery task that drains `<state_dir>/fleet.json`
    /// candidates loaded by `Fleet`, reconnects each session, and restarts 1.5 s face
    /// guards where previously active. Recovery failures are logged and never block startup.
    ///
    /// # Panics
    /// Must be called inside a tokio runtime (`spawn_recovery` calls `tokio::spawn`).
    #[must_use]
    pub fn new(
        fleet: Arc<Fleet>,
        adb: Arc<Adb>,
        registry_path: PathBuf,
        face_dir: PathBuf,
    ) -> Self {
        let guards = Arc::new(Mutex::new(HashMap::new()));
        spawn_recovery(Arc::clone(&fleet), Arc::clone(&adb), Arc::clone(&guards));
        Self {
            fleet,
            adb,
            registry: jr_registry::Registry::at(registry_path),
            guards,
            face_dir,
            search_base: search::NOMINATIM_BASE.to_owned(),
            pipeline_busy: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    /// Attempts to claim the exclusive pipeline slot for `key`; returns `None` if busy.
    pub(crate) fn try_pipeline_slot(&self, key: &str) -> Option<pipeline::PipelineSlot> {
        pipeline::PipelineSlot::acquire(&self.pipeline_busy, key)
    }

    /// Overrides the geocoding upstream base URL (e.g. local mock server in tests).
    #[must_use]
    pub fn with_search_base(mut self, base: impl Into<String>) -> Self {
        self.search_base = base.into();
        self
    }
}

/// Best-effort startup recovery: reconnects saved ledger sessions and restores guards.
fn spawn_recovery(
    fleet: Arc<Fleet>,
    adb: Arc<Adb>,
    guards: Arc<Mutex<HashMap<String, GuardHandle>>>,
) {
    tokio::spawn(async move {
        for candidate in fleet.take_recovery_candidates() {
            let key = candidate.key.clone();
            let target = candidate.target.to_target();
            tracing::info!(
                key = %key,
                target = candidate.target.value(),
                guard = candidate.guard,
                "恢复上次会话"
            );
            match fleet.connect(target, AndroidOptions::default()).await {
                Ok((connected_key, handle)) => {
                    // Reconcile playback intent: resume if previously playing; otherwise
                    // clear the armed settings feed (`jrgps_feed=1`) left by connect so
                    // an idle/ready device does not stay pinned to stale coordinates.
                    if candidate.playing {
                        match handle.call(|reply| Command::Start { reply }).await {
                            Ok(()) => tracing::info!(key = %connected_key, "恢复播放"),
                            Err(error) => tracing::warn!(
                                key = %connected_key,
                                error = %error,
                                "恢复播放失败 (会话保持 ready)"
                            ),
                        }
                    } else if let Err(error) = handle.call(|reply| Command::Stop { reply }).await {
                        tracing::warn!(
                            key = %connected_key,
                            error = %error,
                            "恢复后清理注入失败"
                        );
                    }
                    if candidate.guard {
                        let serial = handle
                            .status()
                            .udid
                            .unwrap_or_else(|| connected_key.clone());
                        let guard =
                            jr_guard::spawn(Arc::clone(&adb), serial, RECOVERY_GUARD_INTERVAL);
                        let replaced = guards
                            .lock()
                            .expect("guards lock poisoned")
                            .insert(connected_key.clone(), guard);
                        if let Some(replaced) = replaced {
                            replaced.stop();
                        }
                        fleet.set_guard(&connected_key, true);
                    }
                }
                Err(error) => {
                    tracing::warn!(key = %key, error = %error, "会话恢复失败 (best-effort)");
                }
            }
        }
    });
}

/// Builds the full axum router (RS single-device, fleet, registry, and pipeline routes)
/// with Host/Origin/Content-Type guards, body limits, and Tauri GUI CORS.
pub fn router(state: AppState) -> Router {
    let cors = tower_http::cors::CorsLayer::new()
        .allow_origin(guard::GUI_ORIGINS.map(HeaderValue::from_static))
        .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
        .allow_headers([header::CONTENT_TYPE]);
    Router::new()
        // Single-device RS compatibility surface
        .route("/api/status", get(get_status))
        .route("/api/health", get(get_health))
        .route("/api/import", post(post_import))
        .route("/api/search", post(post_search))
        .route("/api/route", post(post_route))
        .route("/api/clear-route", post(post_clear_route))
        .route("/api/settings", post(post_settings))
        .route("/api/connect", post(post_connect))
        .route("/api/start", post(post_start))
        .route("/api/pause", post(post_pause))
        .route("/api/stop", post(post_stop))
        .route("/api/disconnect", post(post_disconnect))
        .route("/api/position", post(post_position))
        // Multi-device fleet & pipeline surface
        .route("/api/fleet", get(fleet::get_fleet))
        .route("/api/fleet/connect", post(fleet::post_fleet_connect))
        .route("/api/fleet/prepare", post(fleet::post_prepare))
        .route("/api/fleet/pair", post(fleet::post_fleet_pair))
        .route("/api/fleet/onboard", post(onboard::post_onboard))
        .route(
            "/api/fleet/wifi-enable",
            post(pipeline::post_fleet_wifi_enable),
        )
        .route(
            "/api/fleet/{key}/disconnect",
            post(fleet::post_fleet_disconnect),
        )
        .route("/api/fleet/{key}/run", post(pipeline::post_fleet_run))
        .route(
            "/api/fleet/{key}/stop-pipeline",
            post(pipeline::post_fleet_stop_pipeline),
        )
        .route(
            "/api/fleet/{key}/device-log",
            get(pipeline::get_fleet_device_log),
        )
        .route("/api/fleet/{key}/start", post(fleet::post_fleet_start))
        .route(
            "/api/fleet/{key}/settings",
            post(fleet::post_fleet_settings),
        )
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
            // Face upload: base64 expansion can reach ~27 MB (ceiling 30 MB).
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

/// Binds `127.0.0.1:{port}` and serves requests until shutdown.
///
/// # Errors
/// Returns [`std::io::Error`] if binding or serving fails.
pub async fn serve(state: AppState, port: u16) -> std::io::Result<()> {
    let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
    axum::serve(listener, router(state)).await
}

/// Resolves the active session handle, or 400 `{"error":"no active device"}` if none.
pub(crate) fn active_handle(state: &AppState) -> Result<Handle, ApiError> {
    state
        .fleet
        .active_key()
        .and_then(|key| state.fleet.get(&key))
        .ok_or_else(no_active_device)
}

/// Uniform 503 error for ADB-dependent endpoints when no `adb` binary was resolved.
pub(crate) fn require_adb(state: &AppState) -> Result<(), ApiError> {
    if state.adb.is_available() {
        Ok(())
    } else {
        Err(ApiError::service_unavailable(
            "ADB not found: install Android Platform-Tools or set JOYRUNST_ADB and restart",
        ))
    }
}

/// Standard 400 error for single-device RS endpoints when no session is active.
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

/// Maps engine command outcome to 200 status snapshot or 400 error (`web.py:110-111`).
pub(crate) fn finish(handle: &Handle, result: Result<(), EngineError>) -> Response {
    match result {
        Ok(()) => status_response(handle),
        Err(error) => ApiError::bad_request(error.to_string()).into_response(),
    }
}

/// Serializes a single-device RS status response.
pub(crate) fn status_response(handle: &Handle) -> Response {
    json_ok(&StatusDto::new(handle.status()))
}

async fn post_import(body: Bytes) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    // RS contract: non-string or missing `gpx` maps to the same error (`web.py:20`).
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

/// Place search — proxies Nominatim (`web.py:94-105`) for map panning / positioning.
async fn post_search(State(state): State<Arc<AppState>>, body: Bytes) -> Response {
    let data = match parse_object(&body) {
        Ok(data) => data,
        Err(error) => return error.into_response(),
    };
    let query = match search::validate_query(data.get("query")) {
        Ok(query) => query,
        Err(error) => return error.into_response(),
    };
    match search::search(&state.search_base, &query).await {
        Ok(payload) => json_ok(&payload),
        Err(error) => error.into_response(),
    }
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

/// Every POST validates a JSON object body (`web.py:89-91`), even when the action reads no fields.
/// Returns `Some(response)` on parse failure so the caller can return early.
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
    // RS full-replacement semantics: pass the entire JSON object to Settings::parse.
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
    if let Err(error) = require_adb(&state) {
        return error.into_response();
    }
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
    // Preserve single-device semantics: forward Connect to the active session so the
    // state machine enforces idempotency/playback locks; otherwise create a new session.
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

/// Dispatches a single-device state-machine action against the active session.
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

/// State-machine actions shared between single-device and per-key fleet endpoints.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Action {
    Start,
    Pause,
    Stop,
}

impl Action {
    /// Submits the action to the target session handle and awaits completion.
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
    // Stop any active face guard before disconnecting so uiautomator stops polling a released channel.
    if let Some(guard) = state
        .guards
        .lock()
        .expect("guards lock poisoned")
        .remove(&key)
    {
        guard.stop();
    }
    state.fleet.set_guard(&key, false);
    match state.fleet.disconnect(&key).await {
        // Handle remains readable after disconnect; state machine is now idle (RS contract).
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

/// Extracts `{lat, lng}` into [`Point`]; missing or non-numeric fields yield 400.
pub(crate) fn position_point(data: &Map<String, Value>) -> Result<Point, ApiError> {
    match (
        data.get("lat").and_then(Value::as_f64),
        data.get("lng").and_then(Value::as_f64),
    ) {
        (Some(lat), Some(lng)) => Ok(Point::new(lat, lng)),
        // Normalize missing/non-numeric fields to the RS invalid-coordinates error.
        _ => Err(ApiError::bad_request("Invalid coordinates")),
    }
}

/// Defaults missing route names to `"Route"`; truncation/emptiness is handled by the engine.
pub(crate) fn optional_name(data: &Map<String, Value>) -> String {
    data.get("name")
        .and_then(Value::as_str)
        .unwrap_or(DEFAULT_NAME)
        .to_owned()
}

/// Resolves connect target: `udid` takes priority over `address`; omitting both yields
/// `Target::Udid("")`, which auto-selects the sole authorized device (`android.py:143-147`).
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

/// Extracts route points after checking node count (`motion.py:9`);
/// range and non-zero length checks are enforced by the engine.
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
                // Normalize missing/non-numeric coordinates to the RS coordinate-range error.
                _ => Err(RouteError::CoordinateRange.to_string()),
            }
        })
        .collect()
}
