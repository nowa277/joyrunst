//! Device-free mock injection channel (`test-util` feature) for state-machine and HTTP tests.
//!
//! [`MockProbe`] exposes internal `feed` and `jrpos` state so tests can directly assert
//! `jrgps_feed` lifecycle invariants and 8-decimal `jrpos` formatting.

use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use jr_core::Point;

use crate::{
    AndroidOptions, ChannelMode, ChannelSpawner, Diagnostics, EngineError, InjectChannel, Target,
};

#[derive(Debug, Default)]
struct MockState {
    feed: u8,
    jrpos: Option<String>,
    set_point_count: usize,
    clear_count: usize,
    closed: bool,
    fail_set_point: bool,
}

/// Observable handle shared with a [`MockChannel`].
#[derive(Debug, Clone, Default)]
pub struct MockProbe {
    state: Arc<Mutex<MockState>>,
}

impl MockProbe {
    /// Current `jrgps_feed` flag (`0` or `1`).
    #[must_use]
    pub fn feed(&self) -> u8 {
        self.state.lock().expect("mock state lock poisoned").feed
    }

    /// Most recently written `jrpos` payload (settings-channel format).
    #[must_use]
    pub fn jrpos(&self) -> Option<String> {
        self.state
            .lock()
            .expect("mock state lock poisoned")
            .jrpos
            .clone()
    }

    /// Number of `set_point` invocations.
    #[must_use]
    pub fn set_point_count(&self) -> usize {
        self.state
            .lock()
            .expect("mock state lock poisoned")
            .set_point_count
    }

    /// Number of `clear` invocations.
    #[must_use]
    pub fn clear_count(&self) -> usize {
        self.state
            .lock()
            .expect("mock state lock poisoned")
            .clear_count
    }

    /// Whether `shutdown` has been called.
    #[must_use]
    pub fn closed(&self) -> bool {
        self.state.lock().expect("mock state lock poisoned").closed
    }

    /// Toggles simulated `set_point` failures to drive the state machine into [`crate::State::Error`].
    pub fn set_fail(&self, fail: bool) {
        self.state
            .lock()
            .expect("mock state lock poisoned")
            .fail_set_point = fail;
    }
}

/// Mock implementation of [`InjectChannel`].
pub struct MockChannel {
    mode: ChannelMode,
    options: AndroidOptions,
    probe: MockProbe,
    udid: String,
}

impl MockChannel {
    /// Creates a `(MockChannel, MockProbe)` pair.
    #[must_use]
    pub fn new(mode: ChannelMode) -> (Self, MockProbe) {
        let probe = MockProbe::default();
        let channel = Self {
            mode,
            options: AndroidOptions::default(),
            probe: probe.clone(),
            udid: String::new(),
        };
        (channel, probe)
    }

    fn from_shared(mode: ChannelMode, probe: MockProbe, udid: String) -> Self {
        Self {
            mode,
            options: AndroidOptions::default(),
            probe,
            udid,
        }
    }
}

#[async_trait]
impl InjectChannel for MockChannel {
    async fn set_point(
        &mut self,
        point: Point,
        accuracy_factor: f64,
        force: bool,
    ) -> Result<bool, EngineError> {
        let mut state = self.probe.state.lock().expect("mock state lock poisoned");
        if state.fail_set_point {
            return Err(EngineError::Channel("mock send failed".into()));
        }
        state.set_point_count += 1;
        if self.mode == ChannelMode::Settings {
            // Mirror SettingsChannel format: 8 decimal places + accuracy with realism drift.
            let accuracy = (self.options.gps_accuracy * accuracy_factor).max(3.0);
            let accuracy = format!("{accuracy}");
            let accuracy = if accuracy.contains('.') {
                accuracy
            } else {
                format!("{accuracy}.0")
            };
            state.jrpos = Some(format!(
                "{:.8},{:.8},{accuracy}",
                point.latitude, point.longitude
            ));
        }
        let _ = force;
        Ok(true)
    }

    async fn arm(&mut self) -> Result<(), EngineError> {
        // Mirror real backend semantics: only settings mode maintains a jrgps_feed flag.
        if self.mode == ChannelMode::Settings {
            self.probe
                .state
                .lock()
                .expect("mock state lock poisoned")
                .feed = 1;
        }
        Ok(())
    }

    async fn clear(&mut self) -> Result<(), EngineError> {
        let mut state = self.probe.state.lock().expect("mock state lock poisoned");
        state.feed = 0;
        state.jrpos = None;
        state.clear_count += 1;
        Ok(())
    }

    async fn shutdown(&mut self) -> Result<(), EngineError> {
        self.clear().await?;
        self.probe
            .state
            .lock()
            .expect("mock state lock poisoned")
            .closed = true;
        Ok(())
    }

    fn mode(&self) -> ChannelMode {
        self.mode
    }

    fn diagnostics(&self) -> Diagnostics {
        Diagnostics {
            horizontal_accuracy: true,
            sensors: false,
            raw_gnss: false,
            mock: true,
            mode: Some(self.mode),
            options: self.options,
            injections: Default::default(),
        }
    }

    fn udid(&self) -> &str {
        &self.udid
    }
}

/// Mock [`ChannelSpawner`] returning a fixed-mode [`MockChannel`] backed by a shared [`MockProbe`].
#[derive(Debug, Clone)]
pub struct MockSpawner {
    mode: ChannelMode,
    probe: MockProbe,
}

impl MockSpawner {
    /// Creates a spawner with a fresh [`MockProbe`].
    #[must_use]
    pub fn new(mode: ChannelMode) -> Self {
        Self {
            mode,
            probe: MockProbe::default(),
        }
    }

    /// Returns a clone of the shared [`MockProbe`].
    #[must_use]
    pub fn probe(&self) -> MockProbe {
        self.probe.clone()
    }
}

#[async_trait]
impl ChannelSpawner for MockSpawner {
    async fn spawn_channel(
        &self,
        _adb: Arc<jr_adb::Adb>,
        target: Target,
        _options: AndroidOptions,
    ) -> Result<Box<dyn InjectChannel>, EngineError> {
        Ok(Box::new(MockChannel::from_shared(
            self.mode,
            self.probe.clone(),
            target.serial().to_owned(),
        )))
    }
}
