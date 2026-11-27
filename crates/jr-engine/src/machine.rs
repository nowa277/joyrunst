//! 单设备播放状态机 — 复刻 `reference/mockrunning/src/ios_location_controller/playback.py`。
//!
//! 结构: 命令 actor (mpsc) 持有设备通道并串行处理动作; 20ms tick 推进播放;
//! 状态快照经 `watch` 发布 (HTTP 层读快照, 不排队 — 对应 RS 把 status 放在锁外)。
//! 转移语义与 playback.py:112-256 逐条对齐, 包括:
//! - playing/paused 时 route → 400 "Stop playback before replacing the route"
//! - playing 时 settings → 400 "Pause before changing parameters" (paused 允许)
//! - tick 的 `dt = min(pending, 2*interval)` 不补射语义
//! - 非 ValueError 类错误 → state=error (playback.py:222-226)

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

/// tick 周期 — playback.py:231 (`sleep(.02)`)。
const TICK: Duration = Duration::from_millis(20);
/// `getprop ro.serialno` 探测超时 — 发现循环里每个新 udid 一次。
const SERIAL_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// 播放状态 — 与 RS status.state 枚举一致 (**含 completed**, briefing 曾漏列)。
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

/// 状态机动作 (RS `_action` 的每个分支)。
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

/// RS status 路线段 (playback.py:88)。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct RouteInfo {
    pub name: String,
    pub points: Vec<Point>,
}

impl Status {
    /// watch 通道占位快照 (actor 启动后立即被真实快照覆盖)。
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

/// 状态快照 — playback.py:83-94 字段对齐; `real_current`/`wda_error` 为 Android
/// 恒 null 字段, 由 HTTP 层补齐为 null (engine 不携带)。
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

/// 设备发现 (playback.py:258-275): 每 3s `adb devices -l`, 结果与错误分开暴露,
/// 只进 status — 不断连、不断开。
#[derive(Clone)]
pub struct Discovery {
    devices: Arc<Mutex<Vec<DeviceInfo>>>,
    error: Arc<Mutex<Option<String>>>,
    /// 无线调试 mDNS 服务 (配对/连接候选) — 独立于 devices 的 advisory 通道。
    wifi: Arc<Mutex<Vec<jr_adb::MdnsService>>>,
    /// udid → 物理序列号缓存 (`get-serialno`, 每 udid 只解析一次)。
    /// 用于把 IP/mDNS 条目合并成同一物理设备。
    serials: Arc<Mutex<HashMap<String, String>>>,
}

impl Discovery {
    /// 不启动任何任务的空发现 (单元测试用)。
    #[must_use]
    pub fn offline() -> Self {
        Self {
            devices: Arc::new(Mutex::new(Vec::new())),
            error: Arc::new(Mutex::new(None)),
            wifi: Arc::new(Mutex::new(Vec::new())),
            serials: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// 启动发现任务。立即执行一轮再进入 3s 周期。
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
                        // 每个 udid 只解析一次物理序列号 (失败下轮重试);
                        // IP/mDNS 条目靠它合并成同一台设备。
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
                // mDNS 无线调试服务 (advisory; 失败保持空表, 不影响 devices/error)
                if let Ok(services) = adb2.mdns_services().await {
                    *wifi.lock().expect("discovery wifi lock poisoned") = services;
                }
            }
        });
        this
    }

    /// udid 的物理序列号 (缓存未命中返回 None, 下轮发现会补上)。
    #[must_use]
    pub fn serial_of(&self, udid: &str) -> Option<String> {
        self.serials
            .lock()
            .expect("discovery serials lock poisoned")
            .get(udid)
            .cloned()
    }

    /// 登记表用的物理序列号: getprop/get-serialno 缓存优先; IP 型 udid
    /// 解析失败时经 mDNS 服务 (name↔address) 反查 — 服务名内嵌物理序列号。
    /// USB 序列号原样返回。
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

    /// 最近一轮发现的设备。
    #[must_use]
    pub fn devices(&self) -> Vec<DeviceInfo> {
        self.devices
            .lock()
            .expect("discovery devices lock poisoned")
            .clone()
    }

    /// 最近一轮发现的错误 (RS discovery_error, 前缀 "Android: ")。
    #[must_use]
    pub fn error(&self) -> Option<String> {
        self.error
            .lock()
            .expect("discovery error lock poisoned")
            .clone()
    }

    /// 无线调试 mDNS 服务 (配对/连接候选; 每 3s 刷新, 失败保持空表)。
    #[must_use]
    pub fn wifi_services(&self) -> Vec<jr_adb::MdnsService> {
        self.wifi
            .lock()
            .expect("discovery wifi lock poisoned")
            .clone()
    }
}

/// 解析 udid 的物理序列号: `getprop ro.serialno` / `ro.boot.serialno` 优先
/// (WiFi 传输下 `get-serialno` 只回显传输地址, 无法用于合并 IP/mDNS 孪生条目),
/// 失败回落 `get-serialno`。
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

/// `adb-<serial>-<suffix>._adb-tls-connect._tcp` 这类 mDNS 服务名 → 物理序列号。
fn mdns_name_serial(name: &str) -> Option<String> {
    let rest = name.strip_prefix("adb-")?;
    let body = rest.split("._adb").next()?;
    let dash = body.rfind('-')?;
    let serial = &body[..dash];
    (!serial.is_empty()).then(|| serial.to_owned())
}

/// 状态机句柄 — HTTP 层唯一入口。
#[derive(Clone)]
pub struct Handle {
    tx: mpsc::Sender<Command>,
    status_rx: watch::Receiver<Status>,
    discovery: Discovery,
}

impl Handle {
    /// 提交动作并等待完成 — RS `call()` 语义 (playback.py:72-78):
    /// 总超时 [`CALL_TIMEOUT`], 超时消息与 RS 一致。
    ///
    /// # Errors
    /// 动作失败原样返回; actor 停止或超时返回 [`EngineError::Channel`]。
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

    /// 当前状态快照 (不排队, 对应 RS 锁外 status)。
    #[must_use]
    pub fn status(&self) -> Status {
        self.status_rx.borrow().clone()
    }

    /// 设备发现结果。
    #[must_use]
    pub fn devices(&self) -> Vec<DeviceInfo> {
        self.discovery.devices()
    }

    /// 设备发现错误。
    #[must_use]
    pub fn discovery_error(&self) -> Option<String> {
        self.discovery.error()
    }

    /// 订阅状态变化 (GUI 推送用)。
    #[must_use]
    pub fn subscribe_status(&self) -> watch::Receiver<Status> {
        self.status_rx.clone()
    }
}

/// 状态机 actor 入口。
pub struct DeviceActor;

impl DeviceActor {
    /// 启动 actor。`state_path` 提供 RS session 文件兼容持久化
    /// (`~/.runst/session.json`, 格式与 RS `~/.ios-location-controller/session-*.json`
    /// 一致, 可互相种子)。
    ///
    /// # Panics
    /// 必须在 tokio runtime 上下文中调用 (内部 `tokio::spawn` 与发现任务)。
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

/// actor 内部状态 — playback.py `PlaybackController.__init__` 字段集。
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
    /// 从 session 文件恢复的播放进度 (仅进程重启后使用)。
    restore: Option<PlaybackRestore>,
    /// 运行期拟真层 (精度游走 + 减速带); start 时随 motion 创建, 种子 = random_seed。
    realism: Option<Realism>,
    error: Option<String>,
    status_tx: watch::Sender<Status>,
    discovery: Discovery,
}

/// session 文件中的播放快照 — 进程重启后从该进度续跑。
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

    /// 统一收尾: 成功清 error; 失败记 error 且非 Invalid 类 → error 态
    /// (playback.py:221-226); 发布快照; 回复调用方。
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

    /// playback.py:150-181。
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
                    // feed 衍生不变量: connect 成功即 arm (settings 通道写 jrgps_feed=1,
                    // 对应 RS _connect_via_app; testprovider 通道为无操作)
                    device.arm().await?;
                    self.device = Some(device);
                    // RS playback.py:172: 优先通道实际 serial (自动选机时为探测值)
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
            // playback.py:179-180 — route 语义 = set_route_point (force=false)
            self.send(self.points[0], true).await?;
        }
        self.state = State::Ready;
        Ok(())
    }

    /// playback.py:117-126。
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

    /// playback.py:127-138。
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

    /// playback.py:139-145。paused 允许改参数 (只挡 playing)。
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

    /// playback.py:182-191 + pitfalls #R7 结构性修复: start 幂等 re-arm feed。
    async fn start(&mut self) -> Result<(), EngineError> {
        if self.device.is_none() || self.points.is_empty() {
            return Err(EngineError::Invalid(
                "Connect a phone and import a route first".into(),
            ));
        }
        if self.state != State::Playing {
            if self.state != State::Paused {
                let settings = self.settings;
                // P1 (审查遗留 sess_437be5a4): restore 是 Copy — 先用它构造 motion 并
                // 试发首点, send+arm 都成功后再 take(); 任一失败则保留 restore,
                // 下次 start 从同一进度续跑 (旧实现先 take, send/arm 失败时进度随
                // 局部 motion 丢弃, 下次 start 回到起点)。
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
                // dt=0 取恢复后的当前位置; 新路线则等价于 points[0]。
                // 不能无条件发 points[0], 否则重启续跑会瞬间跳回起点。
                let launch = motion.advance(0.0, &settings).point;
                self.send(launch, true).await?;
                self.motion = Some(motion);
                // 新跑重建拟真层: 同 seed 同轨迹 (可复现), seed 每跑随机 (pipeline)。
                self.realism = Some(Realism::new(settings.random_seed));
            }
            // paused→resume 且拟真层随进程重启丢失时按当前 seed 重建。
            if self.realism.is_none() {
                let settings = self.settings;
                self.realism = Some(Realism::new(settings.random_seed));
            }
            self.pending = 0.0;
            self.last_tick = Instant::now();
            // feed 衍生于状态机: 任何 start 都保证 feed=1 (仅 settings 通道实际写);
            // paused→resume 与 fresh start 两路都幂等重挂 (MagicOS 拆 provider 后恢复)。
            if let Some(device) = self.device.as_mut() {
                device.arm().await?;
            }
            // P1: 仅当 send+arm 都成功才消耗 restore (paused 恢复本无 restore 可消耗);
            // 任一失败则 restore 保留, 下次 start 从同一进度续跑。
            self.restore = None;
            self.state = State::Playing;
            self.last_save = Instant::now();
            let _ = self.save();
        }
        Ok(())
    }

    /// playback.py:206-212。stop 先置 ready, clear 失败才落 error (RS 顺序)。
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

    /// playback.py:213-218 + _close_device (103-110)。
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

    /// playback.py:192-201。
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

    /// playback.py:96-101 — 发送一个点, 成功才更新 current。
    async fn send(&mut self, point: Point, route: bool) -> Result<(), EngineError> {
        // 拟真精度: 时间锚定播放经过秒数; 无拟真层 (手动点位等) 用中性因子 1.0。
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

    /// playback.py:229-256 — 20ms tick; `dt = min(pending, 2*interval)` 不补射;
    /// 发送失败 → error 态 + 尽力关设备。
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
        // 减速带 (realism): 带内按 sin² 钟形压低基准配速, 速度与里程推进同步下降,
        // UI 读数与注入数据一致; 带外 factor 恒 1.0, 不复制 settings。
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
        // 秒级快照: 进程被杀后最多丢 ~1s 进度, 重启从当前位置续跑。
        if now.duration_since(self.last_save).as_secs_f64() >= 1.0 {
            self.last_save = now;
            let _ = self.save();
        }
        self.publish();
    }

    /// 构建并发布状态快照 (playback.py:83-94)。
    fn publish(&self) {
        let motion = self.motion.as_ref();
        let total_m = match motion {
            Some(m) => m.total(),
            // RS: 无 motion 时按当前路线+设置即时估算 (playback.py:93)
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

    /// RS session 文件加载 (playback.py:42-52) — 失败不致命, 记 error。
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
                // 可选字段: 兼容旧 RS session 文件 (无 playback 时从起点开始)。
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

    /// RS session 文件原子写 (playback.py:54-59): tmp → replace。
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

/// RS: `str(name)[:120]` (playback.py:50, 121) — 无 trim、空串保持空串;
/// 缺名回落 "Route" 由 HTTP 层在键缺失时处理 (web.py:92)。
fn truncate_name(name: String) -> String {
    name.chars().take(120).collect()
}
