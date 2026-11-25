//! DeviceManager — 多设备所有权中心 (M2, ROADMAP)。
//!
//! 结构性保证 (pitfalls #R8): 同一连接目标 (serial/address) 至多一个活动会话,
//! 连接成功后再按通道实际 serial 查重 — 物理设备的第二个会话结构性拒绝。
//! 每会话一个 [`DeviceActor`] + 一个看门狗任务 (D8 方案 A, [`crate::watchdog`])。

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

/// 会话条目。
pub struct SessionEntry {
    pub key: String,
    pub handle: Handle,
    pub watchdog: Option<tokio::task::JoinHandle<()>>,
    /// 连接目标 (重启恢复用)。
    target: SavedTarget,
    /// 守卫最近一次状态 (由 server 经 [`Fleet::set_guard`] 维护; 重启后据此恢复)。
    guard: bool,
}

/// 持久化的连接目标 — fleet.json 序列化形态。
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

    /// 还原为连接目标。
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

/// 重启恢复候选 — 上次运行时的会话台账。
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct SavedSession {
    pub key: String,
    pub target: SavedTarget,
    /// 上次退出时守卫是否在跑 (恢复成功后由 server 重新拉起)。
    #[serde(default)]
    pub guard: bool,
    /// 上次落盘时会话是否在播放 (periodic 快照; 恢复时据此续跑或清理注入)。
    #[serde(default)]
    pub playing: bool,
}

#[derive(Debug, Default, serde::Serialize, serde::Deserialize)]
struct FleetFile {
    #[serde(default)]
    sessions: Vec<SavedSession>,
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
    /// 启动时读入的恢复候选 (取走后清空)。
    recovery: Mutex<Vec<SavedSession>>,
    /// 上次成功落盘内容 — 周期快照去重 (无变化不写盘)。
    persisted: Mutex<Option<String>>,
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
        // 播放状态不在 connect/disconnect 时也需进台账 (崩溃恢复续跑依据):
        // 每 2s 快照一次 (内容不变不写盘), 用 Weak 避免自引用。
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

    /// 取走启动恢复候选 (server 启动任务调用; 取走即清空, 二次调用返回空)。
    /// 调用方对每个候选执行 `connect(target)`; 成功且 `guard` 为真时重拉守卫。
    #[must_use]
    pub fn take_recovery_candidates(&self) -> Vec<SavedSession> {
        std::mem::take(&mut *self.recovery.lock().expect("fleet recovery lock poisoned"))
    }

    /// 维护会话守卫状态并落盘 (server 的 guard-start/-stop 调用)。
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

    /// 当前持久化台账快照 (fleet API 可展示; 也供测试)。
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

    /// 台账原子写: `<state_dir>/fleet.json` (state_dir 缺省 = 不持久化)。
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

    /// 设备发现 (只读扫描, 不影响会话)。
    #[must_use]
    pub fn discovery(&self) -> &Discovery {
        &self.discovery
    }

    /// P2 (审查遗留 sess_437be5a4): 物理身份归一 — 冲突判定的唯一比对面。
    ///
    /// 把 transport udid (USB serial / IP:port / mDNS name) 经 discovery 缓存
    /// (`get-serialno` + mDNS name 反查) 归一到**物理序列号**, 使同一台手机
    /// USB+WiFi 双接入时归一到同一身份。缓存未命中 (get-serialno 尚未解析完成)
    /// 回退原始 udid — 保持既有行为, 下一轮发现自愈。
    #[must_use]
    pub fn physical_identity(&self, udid: &str) -> String {
        self.discovery
            .registry_serial_of(udid)
            .unwrap_or_else(|| udid.to_owned())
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
        // P2: 按物理身份归一比对 (USB+WiFi 双接入归一为同一台设备)。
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
        // P2: 按物理身份归一比对 — 新会话与既有会话都归一到物理序列号,
        // 同一台手机 USB+WiFi 双接入时归一为同一身份而冲突 (旧实现比 transport
        // udid, USB serial 与 IP:port 永不相等 → 双会话并行)。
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
            // 冲突: 断开新会话并报错 (锁已释放, await 安全)
            let _ = handle.call(|reply| Command::Disconnect { reply }).await;
            return Err(EngineError::Invalid(format!(
                "device {resolved} already has an active session"
            )));
        }
        self.write_persist();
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
        let result = entry
            .handle
            .call(|reply| Command::Disconnect { reply })
            .await;
        // 台账同步 (无论命令成败, 会话已移出所有权表)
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

/// 启动恢复: 读 `<state_dir>/fleet.json`; 文件缺失/损坏返回空 (best-effort)。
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
