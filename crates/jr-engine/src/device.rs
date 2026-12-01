//! Multi-device session ownership registry (`Fleet`).
//!
//! Enforces at most one active session per target key and per physical device serial (resolved
//! post-connect via the discovery cache, preventing concurrent USB + Wi-Fi sessions on the same
//! phone). Each session owns one [`DeviceActor`] and one recovery watchdog task ([`crate::watchdog`]).

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use jr_adb::Adb;
use serde::Serialize;

use crate::{
    AndroidOptions, ChannelSpawner, Command, DeviceActor, Discovery, EngineError, Handle, Target,
    watchdog::WatchdogPolicy,
};

/// Active session entry tracked by [`Fleet`].
pub struct SessionEntry {
    pub key: String,
    pub handle: Handle,
    pub watchdog: Option<tokio::task::JoinHandle<()>>,
    /// Original connection target persisted for restart recovery.
    target: SavedTarget,
    /// Last known guard state (updated via [`Fleet::set_guard`]; restored after restart).
    guard: bool,
}

/// Persisted connection target serialized in `fleet.json`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum SavedTarget {
    Udid { value: String },
    Address { value: String },
}

impl SavedTarget {
    fn from_target(target: &Target) -> Self {
        match target {
            Target::Udid(v) => Self::Udid { value: v.clone() },
            Target::Address(v) => Self::Address { value: v.clone() },
        }
    }

    /// Converts back into a runtime [`Target`].
    #[must_use]
    pub fn to_target(&self) -> Target {
        match self {
            Self::Udid { value } => Target::Udid(value.clone()),
            Self::Address { value } => Target::Address(value.clone()),
        }
    }

    #[must_use]
    pub fn value(&self) -> &str {
        match self {
            Self::Udid { value } | Self::Address { value } => value,
        }
    }
}

/// Persisted session ledger entry used for crash/restart recovery.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SavedSession {
    pub key: String,
    pub target: SavedTarget,
    /// Whether the guard was active before exit (restarted by the server after reconnect).
    #[serde(default)]
    pub guard: bool,
    /// Whether playback was active at the last snapshot (determines resume vs. cleanup on recovery).
    #[serde(default)]
    pub playing: bool,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct FleetFile {
    #[serde(default)]
    sessions: Vec<SavedSession>,
}

/// Session status snapshot for fleet API aggregation.
#[derive(Debug, Clone, Serialize)]
pub struct SessionStatus {
    pub key: String,
    #[serde(flatten)]
    pub status: crate::Status,
}

/// Multi-device session manager.
pub struct Fleet {
    adb: Arc<Adb>,
    spawner: Arc<dyn ChannelSpawner>,
    discovery: Discovery,
    state_dir: Option<PathBuf>,
    watchdog: WatchdogPolicy,
    inner: Mutex<FleetInner>,
    /// Recovery candidates loaded at startup (drained once via [`Fleet::take_recovery_candidates`]).
    recovery: Mutex<Vec<SavedSession>>,
    /// Last successfully written `fleet.json` payload for periodic write deduplication.
    persisted: Mutex<Option<String>>,
}

#[derive(Default)]
struct FleetInner {
    /// Session key (serial or Wi-Fi address) -> active session.
    sessions: HashMap<String, SessionEntry>,
    /// Most recently connected session key, used by single-device compatibility endpoints (`/api/status`).
    active: Option<String>,
}

impl Fleet {
    /// Creates a new fleet manager. When `state_dir` is set, per-device state files are stored at
    /// `<dir>/session-<key>.json` (characters outside `[A-Za-z0-9._-]` are replaced with `_`).
    #[must_use]
    pub fn new(
        spawner: Arc<dyn ChannelSpawner>,
        adb: Arc<Adb>,
        state_dir: Option<PathBuf>,
        watchdog: WatchdogPolicy,
    ) -> Arc<Self> {
        let discovery = Discovery::spawn(Arc::clone(&adb));
        let recovery = Mutex::new(load_recovery(state_dir.as_deref()));
        let fleet = Arc::new(Self {
            adb,
            spawner,
            discovery,
            state_dir,
            watchdog,
            inner: Mutex::new(FleetInner::default()),
            recovery,
            persisted: Mutex::new(None),
        });
        // Snapshot playback state every 2 s (deduplicated) so crash recovery knows which sessions
        // were playing even between connect/disconnect events; uses Weak to avoid a reference cycle.
        if fleet.state_dir.is_some() {
            let weak = Arc::downgrade(&fleet);
            tokio::spawn(async move {
                let mut ticker = tokio::time::interval(Duration::from_secs(2));
                loop {
                    ticker.tick().await;
                    let Some(fleet) = weak.upgrade() else { break };
                    fleet.write_persist();
                }
            });
        }
        fleet
    }

    /// Creates an inert offline fleet when ADB is unavailable: skips background discovery,
    /// leaves `state_dir` untouched so existing recovery ledgers are preserved, and rejects
    /// device connections upfront.
    #[must_use]
    pub fn new_offline(
        spawner: Arc<dyn ChannelSpawner>,
        adb: Arc<Adb>,
        watchdog: WatchdogPolicy,
    ) -> Arc<Self> {
        Arc::new(Self {
            adb,
            spawner,
            discovery: Discovery::offline(),
            state_dir: None,
            watchdog,
            inner: Mutex::new(FleetInner::default()),
            recovery: Mutex::new(Vec::new()),
            persisted: Mutex::new(None),
        })
    }

    /// Takes startup recovery candidates once (subsequent calls return empty).
    /// Callers reconnect each target and restart its guard when `guard` is `true`.
    #[must_use]
    pub fn take_recovery_candidates(&self) -> Vec<SavedSession> {
        std::mem::take(&mut *self.recovery.lock().expect("fleet recovery lock poisoned"))
    }

    /// Updates a session's persisted guard flag.
    pub fn set_guard(&self, key: &str, running: bool) {
        let changed = {
            let mut inner = self.inner.lock().expect("fleet lock poisoned");
            match inner.sessions.get_mut(key) {
                Some(entry) => {
                    entry.guard = running;
                    true
                }
                None => false,
            }
        };
        if changed {
            self.write_persist();
        }
    }

    /// Returns a snapshot of the current session ledger.
    #[must_use]
    pub fn saved_sessions(&self) -> Vec<SavedSession> {
        let inner = self.inner.lock().expect("fleet lock poisoned");
        inner
            .sessions
            .values()
            .map(|entry| SavedSession {
                key: entry.key.clone(),
                target: entry.target.clone(),
                guard: entry.guard,
                playing: entry.handle.status().state == crate::State::Playing,
            })
            .collect()
    }

    /// Atomically writes `<state_dir>/fleet.json` (no-op when `state_dir` is `None`).
    fn write_persist(&self) {
        let Some(dir) = &self.state_dir else {
            return;
        };
        let file = FleetFile {
            sessions: self.saved_sessions(),
        };
        let Ok(text) = serde_json::to_string_pretty(&file) else {
            tracing::warn!("fleet 台账序列化失败");
            return;
        };
        {
            let persisted = self.persisted.lock().expect("fleet persist lock poisoned");
            if persisted.as_deref() == Some(text.as_str()) {
                return;
            }
        }
        if let Err(error) = std::fs::create_dir_all(dir) {
            tracing::warn!(error = %error, "fleet 台账目录创建失败");
            return;
        }
        let path = dir.join("fleet.json");
        let tmp = dir.join("fleet.json.tmp");
        if let Err(error) = std::fs::write(&tmp, &text).and_then(|()| std::fs::rename(&tmp, &path))
        {
            tracing::warn!(error = %error, "fleet 台账写入失败");
            return;
        }
        *self.persisted.lock().expect("fleet persist lock poisoned") = Some(text);
    }

    /// Read-only device discovery handle.
    #[must_use]
    pub fn discovery(&self) -> &Discovery {
        &self.discovery
    }

    /// Normalizes a transport UDID (USB serial, `ip:port`, or mDNS name) to its physical hardware
    /// serial via the discovery cache so dual USB + Wi-Fi connections to the same phone collide
    /// deterministically. Falls back to the raw UDID until discovery resolves the serial.
    #[must_use]
    pub fn physical_identity(&self, udid: &str) -> String {
        self.discovery
            .registry_serial_of(udid)
            .unwrap_or_else(|| udid.to_owned())
    }

    /// Most recently connected session key (binding target for single-device endpoints).
    #[must_use]
    pub fn active_key(&self) -> Option<String> {
        self.inner
            .lock()
            .expect("fleet lock poisoned")
            .active
            .clone()
    }

    /// Looks up a session handle by key.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<Handle> {
        self.inner
            .lock()
            .expect("fleet lock poisoned")
            .sessions
            .get(key)
            .map(|e| e.handle.clone())
    }

    /// Returns status snapshots for all active sessions.
    #[must_use]
    pub fn sessions(&self) -> Vec<SessionStatus> {
        let inner = self.inner.lock().expect("fleet lock poisoned");
        inner
            .sessions
            .iter()
            .map(|(key, e)| SessionStatus {
                key: key.clone(),
                status: e.handle.status(),
            })
            .collect()
    }

    /// Checks whether any session on the same physical device is currently playing or paused.
    /// Preparing the device clears `jrgps_feed` and would interrupt active injection.
    #[must_use]
    pub fn playing_conflict(&self, serial: &str) -> Option<String> {
        // Compare normalized physical identities so USB + Wi-Fi aliases of one phone match.
        let target = self.physical_identity(serial);
        let inner = self.inner.lock().expect("fleet lock poisoned");
        for (key, e) in &inner.sessions {
            let st = e.handle.status();
            let st_id = st
                .udid
                .as_deref()
                .map(|u| self.physical_identity(u))
                .unwrap_or_else(|| key.clone());
            if st_id == target && matches!(st.state, crate::State::Playing | crate::State::Paused) {
                return Some(format!(
                    "该设备正在会话 {key} 播放。预置会清 jrgps_feed 掐断注入 —— 先停那边, 或直接在该会话页面操作。"
                ));
            }
        }
        None
    }

    /// Connects to `target` and registers a session keyed by `target.serial()`.
    /// Rejects duplicate keys upfront and deduplicates by resolved physical serial after connect
    /// (disconnecting the new session on collision).
    ///
    /// # Errors
    /// Returns [`EngineError`] if a session already exists, connect fails, or a physical collision occurs.
    pub async fn connect(
        self: &Arc<Self>,
        target: Target,
        options: AndroidOptions,
    ) -> Result<(String, Handle), EngineError> {
        if !self.adb.is_available() {
            return Err(EngineError::Invalid(
                "ADB not found: install Android Platform-Tools or set JOYRUNST_ADB".to_owned(),
            ));
        }
        let key = target.serial().to_owned();
        {
            let inner = self.inner.lock().expect("fleet lock poisoned");
            if inner.sessions.contains_key(&key) {
                return Err(EngineError::Invalid(format!(
                    "device {key} already has an active session"
                )));
            }
        }
        let handle = DeviceActor::spawn(
            Arc::clone(&self.spawner),
            Arc::clone(&self.adb),
            self.discovery.clone(),
            Some(self.session_path(&key)),
        );
        handle
            .call(|reply| Command::Connect {
                target: target.clone(),
                options,
                reply,
            })
            .await?;

        // Post-connect physical deduplication (auto-selection may resolve to a different serial
        // than the requested key). Perform collision check and insertion under the lock, keeping
        // any disconnect await outside the mutex guard.
        let resolved = handle.status().udid.unwrap_or_else(|| key.clone());
        // Normalize both new and existing sessions to physical serials so USB serial and Wi-Fi
        // `ip:port` for the same phone cannot run concurrently.
        let resolved_id = self.physical_identity(&resolved);
        let collision = {
            let mut inner = self.inner.lock().expect("fleet lock poisoned");
            let collision = inner.sessions.iter().any(|(k, e)| {
                k != &key
                    && e.handle
                        .status()
                        .udid
                        .as_deref()
                        .map(|u| self.physical_identity(u))
                        .unwrap_or_else(|| k.clone())
                        == resolved_id
            });
            if !collision {
                let watchdog = crate::watchdog::spawn(
                    key.clone(),
                    handle.clone(),
                    target.clone(),
                    options,
                    self.watchdog,
                );
                inner.sessions.insert(
                    key.clone(),
                    SessionEntry {
                        key: key.clone(),
                        handle: handle.clone(),
                        watchdog: Some(watchdog),
                        target: SavedTarget::from_target(&target),
                        guard: false,
                    },
                );
                inner.active = Some(key.clone());
            }
            collision
        };
        if collision {
            // Lock dropped: safe to await teardown of the colliding session.
            let _ = handle.call(|reply| Command::Disconnect { reply }).await;
            return Err(EngineError::Invalid(format!(
                "device {resolved} already has an active session"
            )));
        }
        self.write_persist();
        Ok((key, handle))
    }

    /// Disconnects and removes a session (aborts its watchdog first; idempotent if absent).
    ///
    /// # Errors
    /// Returns an error if the underlying disconnect command fails.
    pub async fn disconnect(&self, key: &str) -> Result<(), EngineError> {
        let entry = {
            let mut inner = self.inner.lock().expect("fleet lock poisoned");
            let entry = inner.sessions.remove(key);
            if entry.is_some() && inner.active.as_deref() == Some(key) {
                inner.active = None;
            }
            entry
        };
        let Some(entry) = entry else {
            return Ok(());
        };
        if let Some(wd) = entry.watchdog {
            wd.abort();
        }
        let result = entry
            .handle
            .call(|reply| Command::Disconnect { reply })
            .await;
        // Sync ledger even if disconnect failed; the session is already removed from ownership.
        self.write_persist();
        result
    }

    fn session_path(&self, key: &str) -> PathBuf {
        let safe: String = key
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                    c
                } else {
                    '_'
                }
            })
            .collect();
        self.state_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(format!("session-{safe}.json"))
    }
}

/// Loads `<state_dir>/fleet.json` on startup; returns empty on missing or corrupt files.
fn load_recovery(state_dir: Option<&std::path::Path>) -> Vec<SavedSession> {
    let Some(dir) = state_dir else {
        return Vec::new();
    };
    let path = dir.join("fleet.json");
    let Ok(text) = std::fs::read_to_string(&path) else {
        return Vec::new();
    };
    match serde_json::from_str::<FleetFile>(&text) {
        Ok(file) => file.sessions,
        Err(error) => {
            tracing::warn!(error = %error, "fleet 台账损坏, 忽略");
            Vec::new()
        }
    }
}
