//! Per-session recovery watchdog: automatically reconnects and resumes playback after [`State::Error`].
//!
//! Subscribes to a session's status stream. On entering [`State::Error`], backs off and replays
//! `Command::Connect` with the original `target`/`options` (idempotent when already connected),
//! then issues `Command::Start` if playback was active. Stops retrying once the retry budget is
//! exhausted until external recovery leaves [`State::Error`] and resets the budget.

use std::time::Duration;

use crate::{AndroidOptions, Command, Handle, State, Target};

/// Per-session watchdog retry configuration.
#[derive(Debug, Clone, Copy)]
pub struct WatchdogPolicy {
    /// Maximum automatic reconnect attempts per contiguous error episode.
    pub retries: u32,
}

impl Default for WatchdogPolicy {
    fn default() -> Self {
        Self { retries: 3 }
    }
}

impl WatchdogPolicy {
    /// Backoff delay in seconds before the `attempt`-th retry (1-based).
    #[must_use]
    pub fn delay_secs(&self, attempt: u32) -> u64 {
        match attempt {
            1 => 2,
            2 => 5,
            _ => 10,
        }
    }
}

/// Spawns the recovery watchdog task for a session.
///
/// # Panics
/// Must be called within a Tokio runtime context.
#[must_use]
pub fn spawn(
    key: String,
    handle: Handle,
    target: Target,
    options: AndroidOptions,
    policy: WatchdogPolicy,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut rx = handle.subscribe_status();
        let mut retries: u32 = 0;
        let mut was_playing = false;
        loop {
            if rx.changed().await.is_err() {
                break; // All session handles dropped; exit watchdog.
            }
            let state = rx.borrow().state;
            match state {
                State::Error => {
                    if retries >= policy.retries {
                        tracing::warn!(key = %key, "看门狗预算耗尽, 停止自动重连 (等待人工干预)");
                        // Budget exhausted: wait until the session leaves Error (e.g., manual reconnect resets retries).
                        while rx.changed().await.is_ok() {
                            if rx.borrow().state != State::Error {
                                retries = 0;
                                break;
                            }
                        }
                        continue;
                    }
                    retries += 1;
                    let delay = policy.delay_secs(retries);
                    tracing::warn!(key = %key, attempt = retries, delay_s = delay, "看门狗: 自动重连");
                    tokio::time::sleep(Duration::from_secs(delay)).await;
                    let resumed = handle
                        .call(|reply| Command::Connect {
                            target: target.clone(),
                            options,
                            reply,
                        })
                        .await
                        .is_ok();
                    if resumed {
                        retries = 0;
                        if was_playing {
                            tracing::info!(key = %key, "看门狗: 恢复播放");
                            let _ = handle.call(|reply| Command::Start { reply }).await;
                        }
                    }
                }
                State::Playing => {
                    was_playing = true;
                    retries = 0;
                }
                State::Idle => {
                    was_playing = false;
                }
                _ => {
                    retries = 0;
                }
            }
        }
    })
}
