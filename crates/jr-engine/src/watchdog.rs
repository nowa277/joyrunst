//! 看门狗 — 注入失败 (error 态) 自动重连并续跑 (D8 方案 A, pitfalls #9/#R3 兜底)。
//!
//! 每会话一个任务: 订阅状态流; 进入 error → 退避后用**连接时记录的 target/options**
//! 重发 Connect (actor 的 connect 幂等语义: 无设备才建连), 成功且此前在播放则补 Start。
//! 预算耗尽后停手, 等外部干预 (人工重连成功会重置预算)。

use std::time::Duration;

use crate::{AndroidOptions, Command, Handle, State, Target};

/// 每会话看门狗配置。
#[derive(Debug, Clone, Copy)]
pub struct WatchdogPolicy {
    /// 单个 error 段落内的最大自动重连尝试次数。
    pub retries: u32,
}

impl Default for WatchdogPolicy {
    fn default() -> Self {
        Self { retries: 3 }
    }
}

impl WatchdogPolicy {
    /// 第 n 次尝试 (1-based) 前的退避秒数。
    #[must_use]
    pub fn delay_secs(&self, attempt: u32) -> u64 {
        match attempt {
            1 => 2,
            2 => 5,
            _ => 10,
        }
    }
}

/// 启动会话看门狗。
///
/// # Panics
/// 必须在 tokio runtime 上下文中调用。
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
                break; // 会话 handle 全部丢弃 — 看门狗随之结束
            }
            let state = rx.borrow().state;
            match state {
                State::Error => {
                    if retries >= policy.retries {
                        tracing::warn!(key = %key, "看门狗预算耗尽, 停止自动重连 (等待人工干预)");
                        // 预算耗尽: 挂起等待状态离开 error (人工重连成功会经 Ready 重置)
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
