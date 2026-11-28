//! `jr-engine` — Android location injection channels and single-device playback state machine.
//!
//! Implements the joyrunst channel and playback state-machine contracts (`docs/background/protocol.md`).
//!
//! Structural invariants:
//! - `jrgps_feed` is mutated exclusively inside [`InjectChannel::arm`] (set to `1`) and
//!   [`InjectChannel::clear`] (set to `0` and delete `jrpos`). The state machine calls `arm`
//!   idempotently on connect and start, and `clear` on stop, clear-route, and disconnect.
//! - Single writer per device: [`DeviceActor`] is the sole owner of its [`InjectChannel`].

use std::time::Duration;

pub mod channel;
pub mod device;
pub mod machine;
#[cfg(feature = "test-util")]
pub mod mock;
pub mod realism;
#[cfg(test)]
mod tests;
pub mod watchdog;

pub use channel::{
    AndroidOptions, ChannelMode, ChannelSpawner, Diagnostics, InjectChannel, Injection, Provider,
    RealSpawner, connect,
};
pub use device::{Fleet, SavedSession, SavedTarget, SessionStatus};
pub use machine::{Command, DeviceActor, Discovery, Handle, RouteInfo, State, Status};
pub use watchdog::WatchdogPolicy;

/// Target patched APK package name.
pub const PACKAGE: &str = "com.joyrunworld.app";

/// Timeout for a single ADB probe or shell command.
pub const ADB_TIMEOUT: Duration = Duration::from_secs(15);
/// Timeout for injecting a single location point.
pub const SEND_TIMEOUT: Duration = Duration::from_secs(8);
/// Timeout for clearing mock state on the device.
pub const CLEAR_TIMEOUT: Duration = Duration::from_secs(8);
/// Timeout for channel teardown during disconnect.
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
/// Inner timeout for establishing a device channel.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(25);
/// End-to-end API timeout for a single actor command.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(40);

/// Connection target (`udid` or `address` from `/api/connect`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// USB serial number.
    Udid(String),
    /// Wi-Fi ADB endpoint (`ip:5555`).
    Address(String),
}

impl Target {
    /// Serial argument for `adb -s` (passed verbatim for both USB serials and registered Wi-Fi addresses).
    #[must_use]
    pub fn serial(&self) -> &str {
        match self {
            Self::Udid(s) | Self::Address(s) => s,
        }
    }
}

/// Engine error. [`EngineError::Invalid`] represents caller/validation errors and leaves the state
/// machine intact; all other variants transition the state machine to [`State::Error`].
#[derive(Debug, thiserror::Error)]
pub enum EngineError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Channel(String),
    #[error(transparent)]
    Adb(#[from] jr_adb::Error),
}

impl EngineError {
    /// Returns `true` for caller/validation errors that must not fault the state machine.
    #[must_use]
    pub fn is_invalid(&self) -> bool {
        matches!(self, Self::Invalid(_))
    }
}
