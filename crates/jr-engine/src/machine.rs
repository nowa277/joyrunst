//! Single-device playback state machine.
//!
//! Architecture: an `mpsc` actor exclusively owns the device channel and serializes commands; a
//! 20 ms tick drives playback; status snapshots publish over a `watch` channel so HTTP readers
//! never contend with commands.
//!
//! Transition invariants:
//! - Replacing the route while playing or paused fails with `Invalid` (`"Stop playback before replacing the route"`).
//! - Updating settings while playing fails with `Invalid` (`"Pause before changing parameters"`); allowed while paused.
//! - Tick advancement clamps `dt = min(pending, 2 * interval)` to prevent catch-up bursts.
//! - Non-`Invalid` errors transition the machine to [`State::Error`].

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use jr_adb::{Adb, DeviceInfo};
use jr_core::{Motion, Point, Settings, route_points};

use crate::realism::Realism;
use serde::Serialize;
use tokio::sync::{mpsc, oneshot, watch};

use crate::{
    CALL_TIMEOUT, CLEAR_TIMEOUT, CONNECT_TIMEOUT, EngineError, SEND_TIMEOUT, SHUTDOWN_TIMEOUT,
    Target, channel::AndroidOptions,
};

/// Playback loop tick period (20 ms).
const TICK: Duration = Duration::from_millis(20);
/// Timeout for probing `getprop ro.serialno` once per newly discovered UDID.
const SERIAL_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Playback state machine states (including `Completed`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Idle,
    Connecting,
    Ready,
    Playing,
    Paused,
    Completed,
    Error,
}

impl State {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Connecting => "connecting",
            Self::Ready => "ready",
            Self::Playing => "playing",
            Self::Paused => "paused",
            Self::Completed => "completed",
            Self::Error => "error",
        }
    }
}

impl Serialize for State {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.as_str())
    }
}

/// Commands accepted by [`DeviceActor`].
pub enum Command {
    Connect {
        target: Target,
        options: AndroidOptions,
        reply: oneshot::Sender<Result<(), EngineError>>,
    },
    Route {
        points: Vec<Point>,
        name: String,
        reply: oneshot::Sender<Result<(), EngineError>>,
    },
    ClearRoute {
        reply: oneshot::Sender<Result<(), EngineError>>,
    },
    Settings {
        settings: Settings,
        reply: oneshot::Sender<Result<(), EngineError>>,
    },
    Start {
        reply: oneshot::Sender<Result<(), EngineError>>,
    },
    Pause {
        reply: oneshot::Sender<Result<(), EngineError>>,
    },
    Stop {
        reply: oneshot::Sender<Result<(), EngineError>>,
    },
    Disconnect {
        reply: oneshot::Sender<Result<(), EngineError>>,
    },
    Position {
        point: Point,
        reply: oneshot::Sender<Result<(), EngineError>>,
    },
}

/// Route metadata included in status snapshots.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RouteInfo {
    pub name: String,
    pub points: Vec<Point>,
}

impl Status {
    /// Initial placeholder snapshot for the `watch` channel, overwritten immediately on actor startup.
    fn placeholder() -> Self {
        Self {
            state: State::Idle,
            connected: false,
            udid: None,
            platform: "android",
            diagnostics: None,
            devices: Vec::new(),
            discovery_error: None,
            error: None,
            route: RouteInfo {
                name: String::new(),
                points: Vec::new(),
            },
            settings: Settings::default(),
            current: None,
            speed_kmh: 0.0,
            distance_m: 0.0,
            elapsed_s: 0.0,
            total_m: 0.0,
            laps: 0,
        }
    }
}

/// Status snapshot published by [`DeviceActor`].
/// Android-always-null fields (`real_current`, `wda_error`) are injected by the HTTP layer.
#[derive(Debug, Clone, Serialize)]
pub struct Status {
    pub state: State,
    pub connected: bool,
    pub udid: Option<String>,
    pub platform: &'static str,
    pub diagnostics: Option<crate::Diagnostics>,
    pub devices: Vec<DeviceInfo>,
    pub discovery_error: Option<String>,
    pub error: Option<String>,
    pub route: RouteInfo,
    pub settings: Settings,
    pub current: Option<Point>,
    pub speed_kmh: f64,
    pub distance_m: f64,
    pub elapsed_s: f64,
    pub total_m: f64,
    pub laps: u64,
}

/// Background ADB device discovery: polls `adb devices -l` every 3 s and exposes results and
/// errors independently for status snapshots without affecting active sessions.
#[derive(Clone)]
pub struct Discovery {
    devices: Arc<Mutex<Vec<DeviceInfo>>>,
    error: Arc<Mutex<Option<String>>>,
    /// Advisory mDNS wireless-debugging services (pairing/connect candidates).
    wifi: Arc<Mutex<Vec<jr_adb::MdnsService>>>,
    /// Transport UDID -> physical hardware serial cache (resolved once per UDID) for merging
    /// USB/IP/mDNS entries belonging to the same physical device.
    serials: Arc<Mutex<HashMap<String, String>>>,
}

impl Discovery {
    /// Creates an inert discovery instance without spawning background tasks (for unit tests).
    #[must_use]
    pub fn offline() -> Self {
        Self {
            devices: Arc::new(Mutex::new(Vec::new())),
            error: Arc::new(Mutex::new(None)),
            wifi: Arc::new(Mutex::new(Vec::new())),
            serials: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Spawns the background discovery loop (runs immediately, then every 3 s).
    #[must_use]
    pub fn spawn(adb: Arc<Adb>) -> Self {
        let this = Self {
            devices: Arc::new(Mutex::new(Vec::new())),
            error: Arc::new(Mutex::new(None)),
            wifi: Arc::new(Mutex::new(Vec::new())),
            serials: Arc::new(Mutex::new(HashMap::new())),
        };
        let adb2 = Arc::clone(&adb);
        let devices = Arc::clone(&this.devices);
        let error = Arc::clone(&this.error);
        let wifi = Arc::clone(&this.wifi);
        let serials = Arc::clone(&this.serials);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(Duration::from_secs(3));
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                ticker.tick().await;
                match adb2.devices().await {
                    Ok(list) => {
                        // Resolve each UDID's physical serial once (retrying on future ticks if
                        // lookup fails) so IP/mDNS entries map back to the physical device.
                        for device in &list {
                            let known = serials
                                .lock()
                                .expect("discovery serials lock poisoned")
                                .contains_key(&device.serial);
                            if !known
                                && let Some(serial) =
                                    resolve_physical_serial(&adb2, &device.serial).await
                            {
                                serials
                                    .lock()
                                    .expect("discovery serials lock poisoned")
                                    .insert(device.serial.clone(), serial);
                            }
                        }
                        *devices.lock().expect("discovery devices lock poisoned") = list;
                        *error.lock().expect("discovery error lock poisoned") = None;
                    }
                    Err(e) => {
                        *error.lock().expect("discovery error lock poisoned") =
                            Some(format!("Android: {e}"));
                    }
                }
                // Advisory mDNS wireless-debugging poll; failures leave the cached list untouched.
                if let Ok(services) = adb2.mdns_services().await {
                    *wifi.lock().expect("discovery wifi lock poisoned") = services;
                }
            }
        });
        this
    }

    /// Returns the cached physical serial for `udid`, or `None` if not yet resolved.
    #[must_use]
    pub fn serial_of(&self, udid: &str) -> Option<String> {
        self.serials
            .lock()
            .expect("discovery serials lock poisoned")
            .get(udid)
            .cloned()
    }

    /// Resolves the physical serial used by the device registry: prefers the `getprop`/`get-serialno`
    /// cache, falls back to matching IP-based UDIDs against mDNS service names, and returns USB
    /// serials as-is.
    #[must_use]
    pub fn registry_serial_of(&self, udid: &str) -> Option<String> {
        if let Some(serial) = self.serial_of(udid)
            && serial != udid
        {
            return Some(serial);
        }
        if udid.contains(':') {
            for service in self.wifi_services() {
                if service.address == udid
                    && let Some(serial) = mdns_name_serial(&service.name)
                {
                    return Some(serial);
                }
            }
            return None;
        }
        Some(udid.to_owned())
    }

    /// Returns the most recently discovered device list.
    #[must_use]
    pub fn devices(&self) -> Vec<DeviceInfo> {
        self.devices
            .lock()
            .expect("discovery devices lock poisoned")
            .clone()
    }

    /// Returns the latest discovery error (prefixed with `"Android: "`), if any.
    #[must_use]
    pub fn error(&self) -> Option<String> {
        self.error
            .lock()
            .expect("discovery error lock poisoned")
            .clone()
    }

    /// Returns cached mDNS wireless-debugging services (refreshed every 3 s).
    #[must_use]
    pub fn wifi_services(&self) -> Vec<jr_adb::MdnsService> {
        self.wifi
            .lock()
            .expect("discovery wifi lock poisoned")
            .clone()
    }
}

/// Resolves the physical serial for `udid`: tries `getprop ro.serialno` / `ro.boot.serialno`
/// first because `adb get-serialno` echoes the transport address over Wi-Fi, then falls back
/// to `get-serialno`.
async fn resolve_physical_serial(adb: &Adb, udid: &str) -> Option<String> {
    for prop in ["ro.serialno", "ro.boot.serialno"] {
        if let Ok(value) = adb
            .shell_checked(udid, &["getprop", prop], SERIAL_PROBE_TIMEOUT)
            .await
        {
            let serial = value.trim();
            if !serial.is_empty() {
                return Some(serial.to_owned());
            }
        }
    }
    adb.get_serialno(udid).await.ok().map(|serial| {
        let serial = serial.trim();
        if serial.is_empty() {
            udid.to_owned()
        } else {
            serial.to_owned()
        }
    })
}

/// Extracts the physical serial from an mDNS name like `adb-<serial>-<suffix>._adb-tls-connect._tcp`.
fn mdns_name_serial(name: &str) -> Option<String> {
    let rest = name.strip_prefix("adb-")?;
    let body = rest.split("._adb").next()?;
    let dash = body.rfind('-')?;
    let serial = &body[..dash];
    (!serial.is_empty()).then(|| serial.to_owned())
}

/// Cloneable handle to a running [`DeviceActor`].
#[derive(Clone)]
pub struct Handle {
    tx: mpsc::Sender<Command>,
    status_rx: watch::Receiver<Status>,
    discovery: Discovery,
}

impl Handle {
    /// Submits a command to the actor and awaits its result within [`CALL_TIMEOUT`].
    ///
    /// # Errors
    /// Propagates the command error, or returns [`EngineError::Channel`] if the actor stopped or timed out.
    pub async fn call(
        &self,
        make: impl FnOnce(oneshot::Sender<Result<(), EngineError>>) -> Command,
    ) -> Result<(), EngineError> {
        let (reply_tx, reply_rx) = oneshot::channel();
        self.tx
            .send(make(reply_tx))
            .await
            .map_err(|_| EngineError::Channel("state machine stopped".into()))?;
        match tokio::time::timeout(CALL_TIMEOUT, reply_rx).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(EngineError::Channel(
                "state machine dropped the reply".into(),
            )),
            Err(_) => Err(EngineError::Channel(
                "Device operation timed out; reconnect the device".into(),
            )),
        }
    }

    /// Returns the latest status snapshot without queueing behind pending commands.
    #[must_use]
    pub fn status(&self) -> Status {
        self.status_rx.borrow().clone()
    }

    /// Returns the latest discovered devices.
    #[must_use]
    pub fn devices(&self) -> Vec<DeviceInfo> {
        self.discovery.devices()
    }

    /// Returns the latest discovery error.
    #[must_use]
    pub fn discovery_error(&self) -> Option<String> {
        self.discovery.error()
    }

    /// Subscribes to status snapshot updates.
    #[must_use]
    pub fn subscribe_status(&self) -> watch::Receiver<Status> {
        self.status_rx.clone()
    }
}

/// Entrypoint for spawning a single-device playback actor.
pub struct DeviceActor;

impl DeviceActor {
    /// Spawns the playback actor. When `state_path` is provided, persists route/settings/progress
    /// in a JSON format compatible with legacy session files.
    ///
    /// # Panics
    /// Must be called within a Tokio runtime context.
    #[must_use]
    pub fn spawn(
        spawner: Arc<dyn crate::ChannelSpawner>,
        adb: Arc<Adb>,
        discovery: Discovery,
        state_path: Option<PathBuf>,
    ) -> Handle {
        let (status_tx, status_rx) = watch::channel(Status::placeholder());
        let (tx, rx) = mpsc::channel(64);
        let mut machine = Machine {
            spawner,
            adb,
            state_path,
            state: State::Idle,
            device: None,
            udid: None,
            points: Vec::new(),
            name: String::new(),
            settings: Settings::default(),
            motion: None,
            current: None,
            speed: 0.0,
            pending: 0.0,
            last_tick: Instant::now(),
            last_save: Instant::now(),
            restore: None,
            realism: None,
            error: None,
            status_tx,
            discovery: discovery.clone(),
        };
        machine.load_state();
        machine.publish();
        tokio::spawn(machine.run(rx));
        Handle {
            tx,
            status_rx,
            discovery,
        }
    }
}

/// Internal actor state for a single device playback session.
struct Machine {
    spawner: Arc<dyn crate::ChannelSpawner>,
    adb: Arc<Adb>,
    state_path: Option<PathBuf>,
    state: State,
    device: Option<Box<dyn crate::InjectChannel>>,
    udid: Option<String>,
    points: Vec<Point>,
    name: String,
    settings: Settings,
    motion: Option<Motion>,
    current: Option<Point>,
    speed: f64,
    pending: f64,
    last_tick: Instant,
    last_save: Instant,
    /// Restored playback progress loaded from disk (consumed on first successful start after restart).
    restore: Option<PlaybackRestore>,
    /// Runtime realism layer (accuracy walk + pace dips); created per run from `random_seed`.
    realism: Option<Realism>,
    error: Option<String>,
    status_tx: watch::Sender<Status>,
    discovery: Discovery,
}

/// Persisted playback progress used to resume mid-route after process restart.
#[derive(Debug, Clone, Copy, Default)]
struct PlaybackRestore {
    distance: f64,
    elapsed: f64,
    laps: u64,
}

impl Machine {
    async fn run(mut self, mut rx: mpsc::Receiver<Command>) {
        let mut ticker = tokio::time::interval(TICK);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                cmd = rx.recv() => {
                    let Some(cmd) = cmd else { break };
                    self.handle(cmd).await;
                }
                _ = ticker.tick() => self.tick().await,
            }
        }
    }

    /// Finalizes a command: clears `error` on success, records `error` and faults to [`State::Error`]
    /// on non-`Invalid` failures, publishes the new snapshot, and sends the reply.
    async fn finish(
        &mut self,
        result: Result<(), EngineError>,
        reply: oneshot::Sender<Result<(), EngineError>>,
    ) {
        match &result {
            Ok(()) => self.error = None,
            Err(e) => {
                self.error = Some(e.to_string());
                if !e.is_invalid() {
                    self.state = State::Error;
                }
            }
        }
        self.publish();
        let _ = reply.send(result);
    }

    async fn handle(&mut self, cmd: Command) {
        match cmd {
            Command::Connect {
                target,
                options,
                reply,
            } => {
                let result = self.connect(target, options).await;
                self.finish(result, reply).await;
            }
            Command::Route {
                points,
                name,
                reply,
            } => {
                let result = self.set_route(points, name).await;
                self.finish(result, reply).await;
            }
            Command::ClearRoute { reply } => {
                let result = self.clear_route().await;
                self.finish(result, reply).await;
            }
            Command::Settings { settings, reply } => {
                let result = self.set_settings(settings).await;
                self.finish(result, reply).await;
            }
            Command::Start { reply } => {
                let result = self.start().await;
                self.finish(result, reply).await;
            }
            Command::Pause { reply } => {
                if self.state == State::Playing {
                    self.state = State::Paused;
                    self.speed = 0.0;
                    self.last_save = Instant::now();
                    let _ = self.save();
                }
                self.finish(Ok(()), reply).await;
            }
            Command::Stop { reply } => {
                let result = self.stop().await;
                self.finish(result, reply).await;
            }
            Command::Disconnect { reply } => {
                let result = self.disconnect().await;
                self.finish(result, reply).await;
            }
            Command::Position { point, reply } => {
                let result = self.position(point).await;
                self.finish(result, reply).await;
            }
        }
    }

    /// Connects the device channel (no-op if already connected) and sends the initial route point.
    async fn connect(
        &mut self,
        target: Target,
        options: AndroidOptions,
    ) -> Result<(), EngineError> {
        if self.state == State::Playing || self.state == State::Paused {
            return Err(EngineError::Invalid(
                "Stop before changing the device".into(),
            ));
        }
        if self.device.is_none() {
            self.state = State::Connecting;
            self.publish();
            let serial = target.serial().to_owned();
            let spawned = tokio::time::timeout(
                CONNECT_TIMEOUT,
                self.spawner
                    .spawn_channel(Arc::clone(&self.adb), target, options),
            )
            .await;
            match spawned {
                Ok(Ok(mut device)) => {
                    // Invariant: arm immediately on connect (`jrgps_feed=1` on settings;
                    // ensures test providers on testprovider).
                    device.arm().await?;
                    self.device = Some(device);
                    // Prefer the channel's resolved serial (differs from target when auto-selecting).
                    let resolved = self
                        .device
                        .as_ref()
                        .map(|d| d.udid().to_owned())
                        .unwrap_or_default();
                    self.udid = Some(if resolved.is_empty() {
                        serial
                    } else {
                        resolved
                    });
                }
                Ok(Err(e)) => {
                    self.state = State::Error;
                    return Err(e);
                }
                Err(_) => {
                    self.state = State::Error;
                    return Err(EngineError::Channel("connect timed out".into()));
                }
            }
        }
        if !self.points.is_empty() {
            // Send initial route point with route semantics (`force = false`).
            self.send(self.points[0], true).await?;
        }
        self.state = State::Ready;
        Ok(())
    }

    /// Validates and replaces the active route.
    async fn set_route(&mut self, points: Vec<Point>, name: String) -> Result<(), EngineError> {
        if self.state == State::Playing || self.state == State::Paused {
            return Err(EngineError::Invalid(
                "Stop playback before replacing the route".into(),
            ));
        }
        let points = route_points(&points).map_err(|e| EngineError::Invalid(e.to_string()))?;
        self.points = points;
        self.name = truncate_name(name);
        self.motion = None;
        self.restore = None;
        self.save()?;
        if self.device.is_some() {
            self.send(self.points[0], true).await?;
        }
        self.state = if self.device.is_some() {
            State::Ready
        } else {
            State::Idle
        };
        Ok(())
    }

    /// Clears the active route and device injection state.
    async fn clear_route(&mut self) -> Result<(), EngineError> {
        if let Some(device) = self.device.as_mut() {
            tokio::time::timeout(CLEAR_TIMEOUT, device.clear())
                .await
                .map_err(|_| EngineError::Channel("clear timed out".into()))??;
        }
        self.points.clear();
        self.name.clear();
        self.motion = None;
        self.restore = None;
        self.current = None;
        self.speed = 0.0;
        self.pending = 0.0;
        self.state = if self.device.is_some() {
            State::Ready
        } else {
            State::Idle
        };
        self.save()?;
        Ok(())
    }

    /// Updates playback settings (allowed while paused; blocked while playing).
    async fn set_settings(&mut self, settings: Settings) -> Result<(), EngineError> {
        if self.state == State::Playing {
            return Err(EngineError::Invalid(
                "Pause before changing parameters".into(),
            ));
        }
        settings
            .validate()
            .map_err(|e| EngineError::Invalid(e.to_string()))?;
        self.settings = settings;
        self.pending = 0.0;
        self.last_tick = Instant::now();
        self.save()?;
        Ok(())
    }

    /// Starts or resumes playback, idempotently re-arming the channel feed.
    async fn start(&mut self) -> Result<(), EngineError> {
        if self.device.is_none() || self.points.is_empty() {
            return Err(EngineError::Invalid(
                "Connect a phone and import a route first".into(),
            ));
        }
        if self.state != State::Playing {
            if self.state != State::Paused {
                let settings = self.settings;
                // `PlaybackRestore` is `Copy`: keep `self.restore` intact until both initial
                // `send` and `arm` succeed so a transient failure does not lose resume progress
                // and snap the next start back to the route origin.
                let restore = self.restore;
                let mut motion = match restore {
                    Some(saved) => Motion::resume(
                        &self.points,
                        &settings,
                        saved.distance,
                        saved.elapsed,
                        saved.laps,
                    ),
                    None => Motion::new(&self.points, &settings),
                };
                // Advance by `dt = 0` to sample the resumed coordinate (equals `points[0]` for
                // fresh runs); unconditionally sending `points[0]` would jump resumed runs back.
                let launch = motion.advance(0.0, &settings).point;
                self.send(launch, true).await?;
                self.motion = Some(motion);
                // Create a fresh realism layer per run so identical seeds reproduce identical trajectories.
                self.realism = Some(Realism::new(settings.random_seed));
            }
            // Rebuild realism after a process restart if resuming from Paused without an instance.
            if self.realism.is_none() {
                let settings = self.settings;
                self.realism = Some(Realism::new(settings.random_seed));
            }
            self.pending = 0.0;
            self.last_tick = Instant::now();
            // Feed invariant: every start/resume idempotently re-arms the channel (`jrgps_feed=1`
            // on settings; re-registers stripped test providers on testprovider).
            if let Some(device) = self.device.as_mut() {
                device.arm().await?;
            }
            // Consume restored progress only after both `send` and `arm` succeed.
            self.restore = None;
            self.state = State::Playing;
            self.last_save = Instant::now();
            let _ = self.save();
        }
        Ok(())
    }

    /// Stops playback: resets state to Ready/Idle first, then clears the device (faulting on error).
    async fn stop(&mut self) -> Result<(), EngineError> {
        self.state = if self.device.is_some() {
            State::Ready
        } else {
            State::Idle
        };
        self.motion = None;
        self.restore = None;
        self.speed = 0.0;
        if let Some(device) = self.device.as_mut() {
            tokio::time::timeout(CLEAR_TIMEOUT, device.clear())
                .await
                .map_err(|_| EngineError::Channel("clear timed out".into()))??;
        }
        self.current = None;
        self.last_save = Instant::now();
        self.save()?;
        Ok(())
    }

    /// Disconnects and tears down the active channel.
    async fn disconnect(&mut self) -> Result<(), EngineError> {
        self.state = State::Idle;
        if let Some(mut device) = self.device.take() {
            tokio::time::timeout(SHUTDOWN_TIMEOUT, device.shutdown())
                .await
                .map_err(|_| EngineError::Channel("disconnect timed out".into()))??;
        }
        self.udid = None;
        self.current = None;
        self.speed = 0.0;
        self.motion = None;
        self.restore = None;
        let _ = self.save();
        Ok(())
    }

    /// Teleports the device to a manual coordinate while not playing.
    async fn position(&mut self, point: Point) -> Result<(), EngineError> {
        if self.state == State::Playing {
            return Err(EngineError::Invalid(
                "Pause or stop playback before switching location".into(),
            ));
        }
        if self.device.is_none() {
            return Err(EngineError::Invalid("Connect a phone first".into()));
        }
        let (lat, lng) = (point.latitude, point.longitude);
        if !(-85.0..=85.0).contains(&lat) || !(-180.0..=180.0).contains(&lng) {
            return Err(EngineError::Invalid("Invalid coordinates".into()));
        }
        self.send(point, false).await?;
        self.state = State::Ready;
        Ok(())
    }

    /// Injects a single point within [`SEND_TIMEOUT`], updating `current` only when actually sent.
    async fn send(&mut self, point: Point, route: bool) -> Result<(), EngineError> {
        // Anchor realism accuracy to playback elapsed seconds; manual positioning uses neutral 1.0.
        let t = self.motion.as_ref().map_or(0.0, Motion::elapsed);
        let accuracy_factor = self.realism.as_mut().map_or(1.0, |r| r.accuracy_factor(t));
        let Some(device) = self.device.as_mut() else {
            return Ok(());
        };
        let sent = match tokio::time::timeout(
            SEND_TIMEOUT,
            device.set_point(point, accuracy_factor, !route),
        )
        .await
        {
            Ok(Ok(sent)) => sent,
            Ok(Err(e)) => return Err(e),
            Err(_) => return Err(EngineError::Channel("send timed out".into())),
        };
        if sent {
            self.current = Some(point);
        }
        Ok(())
    }

    /// 20 ms playback tick: clamps `dt = min(pending, 2 * interval)` to avoid catch-up bursts;
    /// send failures fault to [`State::Error`] and tear down the device best-effort.
    async fn tick(&mut self) {
        let now = Instant::now();
        let delta = now.duration_since(self.last_tick).as_secs_f64();
        self.last_tick = now;
        if self.state != State::Playing {
            self.pending = 0.0;
            return;
        }
        self.pending += delta;
        let interval = self.settings.interval;
        if self.pending + 1e-9 < interval {
            return;
        }
        let dt = self.pending.min(interval * 2.0);
        self.pending = 0.0;
        let Some(motion) = self.motion.as_mut() else {
            return;
        };
        // Apply realism pace dips via a sin^2 bell curve so displayed speed and injected distance
        // stay consistent; outside a dip `speed_factor == 1.0` avoids mutating settings.
        let speed_factor = self
            .realism
            .as_mut()
            .map_or(1.0, |r| r.speed_factor(motion.elapsed()));
        let settings = if speed_factor < 1.0 {
            Settings {
                speed_kmh: self.settings.speed_kmh * speed_factor,
                ..self.settings
            }
        } else {
            self.settings
        };
        let step = motion.advance(dt, &settings);
        let done = step.done;
        self.speed = if done { 0.0 } else { step.speed_kmh };
        if let Err(e) = self.send(step.point, !done).await {
            tracing::warn!(error = %e, "playback send failed");
            self.state = State::Error;
            self.error = Some(e.to_string());
            if let Some(mut device) = self.device.take() {
                let _ = tokio::time::timeout(SHUTDOWN_TIMEOUT, device.shutdown()).await;
            }
            self.udid = None;
        } else if done {
            self.state = State::Completed;
        }
        // Persist progress at ~1 Hz so an abrupt kill loses at most ~1 s of route progress.
        if now.duration_since(self.last_save).as_secs_f64() >= 1.0 {
            self.last_save = now;
            let _ = self.save();
        }
        self.publish();
    }

    /// Builds and broadcasts the current [`Status`] snapshot.
    fn publish(&self) {
        let motion = self.motion.as_ref();
        let total_m = match motion {
            Some(m) => m.total(),
            // Estimate total route length on the fly before a `Motion` instance exists.
            None if !self.points.is_empty() => Motion::new(&self.points, &self.settings).total(),
            None => 0.0,
        };
        let status = Status {
            state: self.state,
            connected: self.device.is_some(),
            udid: self.udid.clone(),
            platform: "android",
            diagnostics: self.device.as_ref().map(|d| d.diagnostics()),
            devices: self.discovery.devices(),
            discovery_error: self.discovery.error(),
            error: self.error.clone(),
            route: RouteInfo {
                name: self.name.clone(),
                points: self.points.clone(),
            },
            settings: self.settings,
            current: self.current,
            speed_kmh: self.speed,
            distance_m: motion.map_or(0.0, Motion::distance),
            elapsed_s: motion.map_or(0.0, Motion::elapsed),
            total_m,
            laps: motion.map_or(0, Motion::laps),
        };
        let _ = self.status_tx.send(status);
    }

    /// Loads saved session state on startup; failures are non-fatal and recorded in `self.error`.
    fn load_state(&mut self) {
        let Some(path) = &self.state_path else {
            return;
        };
        let Ok(text) = std::fs::read_to_string(path) else {
            return;
        };
        let parse =
            || -> Result<(String, Vec<Point>, Settings, Option<PlaybackRestore>), String> {
                let data: serde_json::Value =
                    serde_json::from_str(&text).map_err(|e| e.to_string())?;
                let settings = Settings::parse(&data["settings"]).map_err(|e| e.to_string())?;
                let raw = data["points"].as_array().ok_or("missing points")?;
                let points: Vec<Point> = raw
                    .iter()
                    .map(|p| {
                        Ok(Point::new(
                            p["lat"].as_f64().ok_or("missing lat")?,
                            p["lng"].as_f64().ok_or("missing lng")?,
                        ))
                    })
                    .collect::<Result<_, String>>()?;
                let points = route_points(&points).map_err(|e| e.to_string())?;
                let name = data["name"].as_str().unwrap_or("Route");
                // Optional field for compatibility with legacy session files (missing means start at origin).
                let playback = data.get("playback").and_then(|value| {
                    let distance = value.get("distance")?.as_f64()?;
                    let elapsed = value.get("elapsed")?.as_f64()?;
                    let laps = value
                        .get("laps")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0);
                    (distance.is_finite()
                        && distance >= 0.0
                        && elapsed.is_finite()
                        && elapsed >= 0.0)
                        .then_some(PlaybackRestore {
                            distance,
                            elapsed,
                            laps,
                        })
                });
                Ok((truncate_name(name.to_owned()), points, settings, playback))
            };
        match parse() {
            Ok((name, points, settings, playback)) => {
                self.name = name;
                self.points = points;
                self.settings = settings;
                self.restore = playback;
            }
            Err(e) => {
                self.error = Some(format!("Saved session could not be loaded: {e}"));
            }
        }
    }

    /// Atomically persists session state via write-temp + rename.
    fn save(&self) -> Result<(), EngineError> {
        let Some(path) = &self.state_path else {
            return Ok(());
        };
        let points: Vec<serde_json::Value> = self
            .points
            .iter()
            .map(|p| serde_json::json!({"lat": p.latitude, "lng": p.longitude}))
            .collect();
        let settings =
            serde_json::to_value(self.settings).map_err(|e| EngineError::Channel(e.to_string()))?;
        let playback = self
            .motion
            .as_ref()
            .map_or(serde_json::Value::Null, |motion| {
                serde_json::json!({
                    "distance": motion.distance(),
                    "elapsed": motion.elapsed(),
                    "laps": motion.laps(),
                })
            });
        let doc = serde_json::json!({
            "name": self.name,
            "points": points,
            "settings": settings,
            "playback": playback,
        });
        let text = serde_json::to_string(&doc).map_err(|e| EngineError::Channel(e.to_string()))?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| EngineError::Channel(e.to_string()))?;
        }
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| EngineError::Channel(e.to_string()))?;
        std::fs::rename(&tmp, path).map_err(|e| EngineError::Channel(e.to_string()))?;
        Ok(())
    }
}

/// Truncates route names to 120 Unicode scalar values without trimming (empty stays empty;
/// missing-key fallback to `"Route"` is handled by the HTTP layer).
fn truncate_name(name: String) -> String {
    name.chars().take(120).collect()
}
