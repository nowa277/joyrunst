//! jr-engine — 注入通道与单设备播放状态机。
//!
//! 行为基准: `reference/mockrunning/src/ios_location_controller/android.py` (通道) 与
//! `playback.py` (状态机)。协议契约: `docs/background/protocol.md`。
//!
//! 结构性不变量 (pitfalls #R7/#R8 的修复):
//! - `jrgps_feed` 的写入只存在于 [`InjectChannel::arm`] (置 1) 与
//!   [`InjectChannel::clear`] (置 0 并删 `jrpos`) 两处; 状态机在 connect 成功与
//!   start 时调 `arm` (幂等), 在 stop/clear-route/disconnect 时调 `clear`。
//! - 每台设备的注入写入者唯一: [`DeviceActor`] 是唯一持有通道的一方。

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

/// LSPatch 补丁包包名 (android.py:116)。
pub const PACKAGE: &str = "com.joyrunworld.app";

/// 单条 adb 探测/命令超时 — android.py:73。
pub const ADB_TIMEOUT: Duration = Duration::from_secs(15);
/// 单点下发超时 — playback.py:96-99。
pub const SEND_TIMEOUT: Duration = Duration::from_secs(8);
/// clear 超时 — playback.py:130, 211。
pub const CLEAR_TIMEOUT: Duration = Duration::from_secs(8);
/// 设备关闭超时 — playback.py:106。
pub const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(10);
/// connect 内层超时 — playback.py:162。
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(25);
/// API 侧动作总超时 — playback.py:72-78。
pub const CALL_TIMEOUT: Duration = Duration::from_secs(40);

/// 连接目标 (RS `/api/connect` 的 `udid` 或 `address`)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// USB 序列号。
    Udid(String),
    /// WiFi adb 地址 `ip:5555`。
    Address(String),
}

impl Target {
    /// adb `-s` 用的 serial: Udid 原样, Address 原样 (connect 时已登记)。
    #[must_use]
    pub fn serial(&self) -> &str {
        match self {
            Self::Udid(s) | Self::Address(s) => s,
        }
    }
}

/// 引擎错误。`Invalid` = RS `ValueError` 等价类 (状态机不进入 error 态);
/// 其余错误会把状态机推入 [`State::Error`] (playback.py:222-226)。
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
    /// 是否等价于 RS 的 ValueError (不置 error 态)。
    #[must_use]
    pub fn is_invalid(&self) -> bool {
        matches!(self, Self::Invalid(_))
    }
}
