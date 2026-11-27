//! 无设备 mock 通道 (`test-util` feature) — 状态机/HTTP 全链路测试用。
//!
//! [`MockProbe`] 暴露 feed/jrpos 内部值, 让测试直接断言 pitfalls #R7 的
//! feed 生命周期不变量与 `jrpos` 8 位小数格式。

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

/// mock 通道的可观测面 (与通道共享内部状态)。
#[derive(Debug, Clone, Default)]
pub struct MockProbe {
    state: Arc<Mutex<MockState>>,
}

impl MockProbe {
    /// jrgps_feed 当前值 (0/1)。
    #[must_use]
    pub fn feed(&self) -> u8 {
        self.state.lock().expect("mock state lock poisoned").feed
    }

    /// 最近一次写入的 jrpos 字符串 (settings 通道格式)。
    #[must_use]
    pub fn jrpos(&self) -> Option<String> {
        self.state
            .lock()
            .expect("mock state lock poisoned")
            .jrpos
            .clone()
    }

    /// set_point 调用次数。
    #[must_use]
    pub fn set_point_count(&self) -> usize {
        self.state
            .lock()
            .expect("mock state lock poisoned")
            .set_point_count
    }

    /// clear 调用次数。
    #[must_use]
    pub fn clear_count(&self) -> usize {
        self.state
            .lock()
            .expect("mock state lock poisoned")
            .clear_count
    }

    /// 是否已 shutdown。
    #[must_use]
    pub fn closed(&self) -> bool {
        self.state.lock().expect("mock state lock poisoned").closed
    }

    /// 切换 set_point 失败注入 (模拟注入链路故障 → 状态机 error 态)。
    pub fn set_fail(&self, fail: bool) {
        self.state
            .lock()
            .expect("mock state lock poisoned")
            .fail_set_point = fail;
    }
}

/// mock 注入通道。
pub struct MockChannel {
    mode: ChannelMode,
    options: AndroidOptions,
    probe: MockProbe,
    udid: String,
}

impl MockChannel {
    /// 创建 (通道, 可观测面) 对。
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
            // 与 SettingsChannel 相同的 jrpos 格式 (8 位小数 + accuracy, 含拟真漂移)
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
        // 镜像真实语义: 仅 settings 通道有 feed 开关 (testprovider arm 为无操作)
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

/// mock 工厂 — 固定返回 settings/testprovider 通道, 并保留 [`MockProbe`]
/// 供测试断言状态机内部的 feed/jrpos 生命周期。
#[derive(Debug, Clone)]
pub struct MockSpawner {
    mode: ChannelMode,
    probe: MockProbe,
}

impl MockSpawner {
    /// 创建工厂与其可观测面。
    #[must_use]
    pub fn new(mode: ChannelMode) -> Self {
        Self {
            mode,
            probe: MockProbe::default(),
        }
    }

    /// 与工厂将创建的通道共享的可观测面。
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
