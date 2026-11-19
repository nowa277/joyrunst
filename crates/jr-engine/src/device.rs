//! DeviceManager — 多设备所有权中心 (M2, ROADMAP)。
//!
//! 结构性保证 (pitfalls #R8): 同一连接目标 (serial/address) 至多一个活动会话,
//! 连接成功后再按通道实际 serial 查重 — 物理设备的第二个会话结构性拒绝。
//! 每会话一个 [`DeviceActor`] + 一个看门狗任务 (D8 方案 A, [`crate::watchdog`])。

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex},
};

use jr_adb::Adb;
use serde::Serialize;

use crate::{
    AndroidOptions, ChannelSpawner, Command, DeviceActor, Discovery, EngineError, Handle, Target,
    watchdog::WatchdogPolicy,
};

/// 会话条目。
pub struct SessionEntry {
    pub key: String,
    pub handle: Handle,
    pub watchdog: Option<tokio::task::JoinHandle<()>>,
}

/// 会话快照 — fleet API 聚合用。
#[derive(Debug, Clone, Serialize)]
pub struct SessionStatus {
    pub key: String,
    #[serde(flatten)]
    pub status: crate::Status,
}

/// 多设备管理器。
pub struct Fleet {
    adb: Arc<Adb>,
    spawner: Arc<dyn ChannelSpawner>,
    discovery: Discovery,
    state_dir: Option<PathBuf>,
    watchdog: WatchdogPolicy,
    inner: Mutex<FleetInner>,
}

#[derive(Default)]
struct FleetInner {
    /// key (serial/address) → 会话。
    sessions: HashMap<String, SessionEntry>,
    /// 最近一次成功连接的 key — RS 兼容端点 (`/api/status` 等单设备语义) 的绑定面。
    active: Option<String>,
}

impl Fleet {
    /// 建管理器。`state_dir` 提供时, 每设备 session 文件为 `<dir>/session-<key>.json`
    /// (key 中非 `[A-Za-z0-9._-]` 字符替换为 `_`)。
    #[must_use]
    pub fn new(
        spawner: Arc<dyn ChannelSpawner>,
        adb: Arc<Adb>,
        state_dir: Option<PathBuf>,
        watchdog: WatchdogPolicy,
    ) -> Arc<Self> {
        let discovery = Discovery::spawn(Arc::clone(&adb));
        Arc::new(Self {
            adb,
            spawner,
            discovery,
            state_dir,
            watchdog,
            inner: Mutex::new(FleetInner::default()),
        })
    }

    /// 设备发现 (只读扫描, 不影响会话)。
    #[must_use]
    pub fn discovery(&self) -> &Discovery {
        &self.discovery
    }

    /// 当前活动会话 key (RS 兼容端点绑定面; connect 成功即更新)。
    #[must_use]
    pub fn active_key(&self) -> Option<String> {
        self.inner
            .lock()
            .expect("fleet lock poisoned")
            .active
            .clone()
    }

    /// 按 key 取会话句柄。
    #[must_use]
    pub fn get(&self, key: &str) -> Option<Handle> {
        self.inner
            .lock()
            .expect("fleet lock poisoned")
            .sessions
            .get(key)
            .map(|e| e.handle.clone())
    }

    /// 全部会话快照。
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

    /// 预置冲突检查 (main.py:195-202 语义): 任一会话以该 serial 处于
    /// playing/paused → 返回冲突消息 (预置会清 jrgps_feed 掐断注入)。
    #[must_use]
    pub fn playing_conflict(&self, serial: &str) -> Option<String> {
        let inner = self.inner.lock().expect("fleet lock poisoned");
        for (key, e) in &inner.sessions {
            let st = e.handle.status();
            if st.udid.as_deref() == Some(serial)
                && matches!(st.state, crate::State::Playing | crate::State::Paused)
            {
                return Some(format!(
                    "该设备正在会话 {key} 播放。预置会清 jrgps_feed 掐断注入 —— 先停那边, 或直接在该会话页面操作。"
                ));
            }
        }
        None
    }

    /// 连接设备并注册会话。key = `target.serial()`; 重复 key → 结构性拒绝。
    /// 连接成功后按通道实际 serial 查重 — 物理设备冲突时自动断开新会话并报错。
    ///
    /// # Errors
    /// 会话已存在 / connect 失败 / 物理设备冲突 ([`EngineError`], 文本面向用户)。
    pub async fn connect(
        self: &Arc<Self>,
        target: Target,
        options: AndroidOptions,
    ) -> Result<(String, Handle), EngineError> {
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

        // 连接成功: 物理设备级查重 (通道实际 serial 可能与请求 key 不同 — 自动选机)。
        // 冲突判定与注册都在锁内完成, await 点在锁外 (clippy::await-holding-lock)。
        let resolved = handle.status().udid.unwrap_or_else(|| key.clone());
        let collision = {
            let mut inner = self.inner.lock().expect("fleet lock poisoned");
            let collision = inner.sessions.iter().any(|(_, e)| {
                e.key != key && e.handle.status().udid.as_deref() == Some(resolved.as_str())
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
                    },
                );
                inner.active = Some(key.clone());
            }
            collision
        };
        if collision {
            // 冲突: 断开新会话并报错 (锁已释放, await 安全)
            let _ = handle.call(|reply| Command::Disconnect { reply }).await;
            return Err(EngineError::Invalid(format!(
                "device {resolved} already has an active session"
            )));
        }
        Ok((key, handle))
    }

    /// 断开并移除会话 (看门狗先行停止; 会话不存在也返回 Ok — 幂等)。
    ///
    /// # Errors
    /// 底层 disconnect 命令失败。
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
        entry
            .handle
            .call(|reply| Command::Disconnect { reply })
            .await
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
