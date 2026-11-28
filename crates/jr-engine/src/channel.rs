//! 注入通道 — 逐命令复刻 `reference/mockrunning/src/ios_location_controller/android.py`。
//!
//! 两条通道 ([`ChannelMode::TestProvider`] / [`ChannelMode::Settings`]) 在 connect 时
//! 通过 `cmd location help` 探测选定 (android.py:150-164); 所有 adb 写入都经
//! [`jr_adb::Adb::shell_checked`], 唯一需要原始输出的是 help 探测的
//! 退出码 -1/255 特判 (android.py:80-91, 走 [`jr_adb::Adb::run_split`])。

use std::{collections::BTreeMap, sync::Arc, time::Duration, time::Instant};

use async_trait::async_trait;
use jr_adb::{Adb, DeviceState};
use jr_core::Point;
use serde::Serialize;

use crate::{ADB_TIMEOUT, CLEAR_TIMEOUT, EngineError, PACKAGE, Target};

/// 定位测试源 (android.py:31)。JSON 形态与 RS 一致: `"gps" | "network" | "both"`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Gps,
    Network,
    Both,
}

impl Provider {
    fn parse(value: &str) -> Option<Self> {
        match value {
            "gps" => Some(Self::Gps),
            "network" => Some(Self::Network),
            "both" => Some(Self::Both),
            _ => None,
        }
    }
}

/// 注入模式 — RS diagnostics.mode: `"testprovider" | "settings"`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelMode {
    TestProvider,
    Settings,
}

/// Android 测试条件 — android.py:15-45, JSON 键位与 RS 完全一致。
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct AndroidOptions {
    pub provider: Provider,
    pub gps_accuracy: f64,
    pub network_accuracy: f64,
    pub network_interval: f64,
}

impl Default for AndroidOptions {
    fn default() -> Self {
        Self {
            provider: Provider::Gps,
            gps_accuracy: 5.0,
            network_accuracy: 50.0,
            network_interval: 5.0,
        }
    }
}

impl AndroidOptions {
    /// 解析 connect 请求里的 `android_options` — android.py:24-45。
    /// `None` → 默认值; 非对象 / 未知键 → "Invalid Android test options"。
    ///
    /// # Errors
    /// 校验失败时 [`EngineError::Invalid`], 文本与 RS 一致。
    pub fn parse(value: Option<&serde_json::Value>) -> Result<Self, EngineError> {
        let Some(value) = value else {
            return Ok(Self::default());
        };
        let map = value
            .as_object()
            .ok_or_else(|| EngineError::Invalid("Invalid Android test options".into()))?;
        let known = [
            "provider",
            "gps_accuracy",
            "network_accuracy",
            "network_interval",
        ];
        if map.keys().any(|k| !known.contains(&k.as_str())) {
            return Err(EngineError::Invalid("Invalid Android test options".into()));
        }
        let mut options = Self::default();
        if let Some(v) = map.get("provider") {
            let s = v.as_str().and_then(Provider::parse).ok_or_else(|| {
                EngineError::Invalid("Android provider must be gps, network or both".into())
            })?;
            options.provider = s;
        }
        for (key, slot, maximum) in [
            ("gps_accuracy", &mut options.gps_accuracy, 10_000.0),
            ("network_accuracy", &mut options.network_accuracy, 10_000.0),
            ("network_interval", &mut options.network_interval, 60.0),
        ] {
            if let Some(v) = map.get(key) {
                *slot = number(v, key, maximum)?;
            }
        }
        Ok(options)
    }
}

/// 数字校验 — android.py:36-44 (bool 不算数, 必须有限, 0.1..=maximum)。
fn number(value: &serde_json::Value, name: &str, maximum: f64) -> Result<f64, EngineError> {
    if value.is_boolean() || !value.is_number() {
        return Err(EngineError::Invalid(format!("{name} must be a number")));
    }
    let n = value.as_f64().unwrap_or_default();
    if !n.is_finite() || !(0.1..=maximum).contains(&n) {
        return Err(EngineError::Invalid(format!(
            "{name} must be between 0.1 and {maximum}"
        )));
    }
    Ok(n)
}

/// 单 provider 的最近一次注入 (android.py:208)。
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Injection {
    pub lat: f64,
    pub lng: f64,
    pub accuracy_m: f64,
}

/// RS diagnostics (android.py:129-132) — JSON 键位不变。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Diagnostics {
    pub horizontal_accuracy: bool,
    pub sensors: bool,
    pub raw_gnss: bool,
    pub mock: bool,
    pub mode: Option<ChannelMode>,
    pub options: AndroidOptions,
    pub injections: BTreeMap<String, Injection>,
}

/// 注入通道抽象。实现方必须把 `jrgps_feed`/`jrpos` 的写入限制在 [`arm`]/[`clear`]
/// (结构性不变量, 见 crate 文档)。
#[async_trait]
pub trait InjectChannel: Send {
    /// 下发一个点。`Ok(false)` = 被节流跳过, 未实际下发 (android.py:196-199)。
    /// `accuracy_factor` 为拟真精度漂移因子 (realism, 常态 1.0), 实现方乘在
    /// provider 基准精度上并钳到 ≥3 m。
    ///
    /// # Errors
    /// 坐标非法 ([`EngineError::Invalid`]) 或 adb 失败。
    async fn set_point(
        &mut self,
        point: Point,
        accuracy_factor: f64,
        force: bool,
    ) -> Result<bool, EngineError>;

    /// 置 `jrgps_feed=1` (settings 通道); testprovider 通道为无操作。
    /// connect 成功与 start 都会调用 — 幂等, 是 stop→start 死注入 (pitfalls #R7) 的修复点。
    ///
    /// # Errors
    /// adb 失败。
    async fn arm(&mut self) -> Result<(), EngineError>;

    /// 清理注入: settings → feed=0 + 删 jrpos; testprovider → 逐个 remove-test-provider。
    ///
    /// # Errors
    /// 任一步失败 → [`EngineError::Channel`], 文本与 RS 对齐。
    async fn clear(&mut self) -> Result<(), EngineError>;

    /// 最终关闭: clear + 还原 shell 的 mock_location appop (仅 testprovider, android.py:242-247)。
    ///
    /// # Errors
    /// 同 [`clear`]。
    async fn shutdown(&mut self) -> Result<(), EngineError>;

    fn mode(&self) -> ChannelMode;
    fn diagnostics(&self) -> Diagnostics;
    /// 通道实际绑定的设备序列号 (自动选机时为探测到的真实 serial,
    /// 对应 RS playback.py:172 的 `device.udid or request.udid`)。
    fn udid(&self) -> &str;
}

/// 通道工厂 — 状态机经它创建通道; 测试用 mock 实现替换 (test-util)。
#[async_trait]
pub trait ChannelSpawner: Send + Sync {
    async fn spawn_channel(
        &self,
        adb: Arc<Adb>,
        target: Target,
        options: AndroidOptions,
    ) -> Result<Box<dyn InjectChannel>, EngineError>;
}

/// 真机工厂: 探测 ROM 能力并返回对应通道。
#[derive(Debug, Clone, Copy, Default)]
pub struct RealSpawner;

#[async_trait]
impl ChannelSpawner for RealSpawner {
    async fn spawn_channel(
        &self,
        adb: Arc<Adb>,
        target: Target,
        options: AndroidOptions,
    ) -> Result<Box<dyn InjectChannel>, EngineError> {
        connect(adb, target, options).await
    }
}

/// 连接设备并探测注入模式 — android.py:139-174。
///
/// # Errors
/// 设备不在线 / ROM 两条通道都不支持 → [`EngineError::Channel`], 文本与 RS 一致。
pub async fn connect(
    adb: Arc<Adb>,
    target: Target,
    options: AndroidOptions,
) -> Result<Box<dyn InjectChannel>, EngineError> {
    let mut udid = target.serial().to_owned();
    if let Target::Address(address) = &target {
        adb.connect_wifi(address).await?;
    }
    // Target::Udid("") 表示"自动选择唯一已授权设备" — RS connect 不传 udid 时的语义
    // (android.py:143-147)。jr-server 在请求无 udid/address 时传 Udid("")。
    if udid.is_empty() {
        let devices = adb.devices().await?;
        let authorized: Vec<_> = devices
            .iter()
            .filter(|d| d.state == DeviceState::Device)
            .collect();
        if authorized.len() != 1 {
            return Err(EngineError::Invalid(
                "Select exactly one authorized Android device".into(),
            ));
        }
        udid = authorized[0].serial.clone();
    }
    if adb.get_state(&udid).await? != DeviceState::Device {
        return Err(EngineError::Channel(
            "Android device is offline or unauthorized".into(),
        ));
    }

    let help = help_probe(&adb, &udid).await?;
    if help.has_test_provider {
        testprovider_connect(adb, udid, options, help).await
    } else {
        // arm 不在这里调用: `jrgps_feed` 的时机由状态机统一掌控 (connect 成功后调
        // arm, 与 start 的 re-arm 同一入口 — 结构性修复 pitfalls #R7)
        Ok(Box::new(settings_connect(adb, udid, options).await?))
    }
}

/// `cmd location help` 探测结果 (android.py:150-152 + 80-91 特判)。
struct HelpProbe {
    has_test_provider: bool,
}

async fn help_probe(adb: &Adb, udid: &str) -> Result<HelpProbe, EngineError> {
    let args = ["-s", udid, "shell", "cmd", "location", "help"];
    let out = adb.run_split(&args, ADB_TIMEOUT).await?;
    let merged = format!("{}{}", out.stdout, out.stderr);
    // android.py:83-91: 退出码 -1/255 且 stderr 干净且输出带 "Location service commands:"
    // 头 → 视为有效 help (部分 ROM 的怪癖)。
    let quirk_ok = (out.exit_code == -1 || out.exit_code == 255)
        && out.stderr.is_empty()
        && help_header_ok(&out.stdout);
    if out.exit_code != 0 && !quirk_ok {
        return Err(EngineError::Channel(truncate500(&merged)));
    }
    Ok(HelpProbe {
        has_test_provider: merged.contains("set-test-provider-location"),
    })
}

/// `(?m)^Location service commands:[ \t]*\r?$` 的手工实现 (python regex 语义)。
fn help_header_ok(stdout: &str) -> bool {
    stdout.lines().any(|line| {
        let line = line.strip_suffix('\r').unwrap_or(line);
        line.trim_end_matches([' ', '\t']) == "Location service commands:"
    })
}

fn truncate500(text: &str) -> String {
    text.chars().take(500).collect()
}

/// f64 → Python str() 风格文本 ("5.0" 而非 "5"), 保持与 RS 写入字节一致。
fn fmt_num(value: f64) -> String {
    let s = format!("{value}");
    if s.contains('.') { s } else { format!("{s}.0") }
}

async fn testprovider_connect(
    adb: Arc<Adb>,
    udid: String,
    options: AndroidOptions,
    help: HelpProbe,
) -> Result<Box<dyn InjectChannel>, EngineError> {
    let _ = help;
    if adb
        .shell_checked(
            &udid,
            &["cmd", "location", "is-location-enabled"],
            ADB_TIMEOUT,
        )
        .await?
        != "true"
    {
        return Err(EngineError::Channel(
            "Android system location is disabled".into(),
        ));
    }
    let mode_out = adb
        .shell_checked(
            &udid,
            &[
                "appops",
                "get",
                "com.android.shell",
                "android:mock_location",
            ],
            ADB_TIMEOUT,
        )
        .await?;
    let original = parse_mock_mode(&mode_out)
        .or_else(|| (mode_out.contains("No operations")).then(|| "default".to_owned()))
        .ok_or_else(|| {
            // 原文随错误带回 — 机型输出差异可自诊断 (RS 文案 + 诊断扩展)
            EngineError::Channel(format!(
                "Cannot determine original mock-location permission (raw: {mode_out:?})"
            ))
        })?;
    adb.shell_checked(
        &udid,
        &[
            "appops",
            "set",
            "com.android.shell",
            "android:mock_location",
            "allow",
        ],
        ADB_TIMEOUT,
    )
    .await?;
    Ok(Box::new(TestProviderChannel {
        adb,
        udid,
        options,
        original_mode: Some(original),
        providers: Vec::new(),
        last_updates: BTreeMap::new(),
        injections: BTreeMap::new(),
    }))
}

/// 解析 appops 输出里的 mock_location 值 — android.py:155-159 的正则语义
/// (`mock_location:\s*(allow|ignore|deny|default|foreground)` 子串匹配):
/// 值后允许任意后缀 (部分 ROM 会在值后附加时间/说明), 前缀匹配而非整 token 相等。
fn parse_mock_mode(text: &str) -> Option<String> {
    const VALUES: [&str; 5] = ["allow", "ignore", "deny", "default", "foreground"];
    for line in text.lines() {
        let lower = line.to_lowercase();
        let Some(pos) = lower.find("mock_location") else {
            continue;
        };
        let rest = line[pos + "mock_location".len()..].trim_start();
        let Some(rest) = rest.strip_prefix(':') else {
            continue;
        };
        let rest = rest.trim_start();
        let lower_rest = rest.to_lowercase();
        if let Some(value) = VALUES.iter().find(|v| lower_rest.starts_with(*v)) {
            return Some((*value).to_owned());
        }
    }
    None
}

async fn settings_connect(
    adb: Arc<Adb>,
    udid: String,
    options: AndroidOptions,
) -> Result<SettingsChannel, EngineError> {
    let packages = adb
        .shell_checked(&udid, &["pm", "list", "packages"], ADB_TIMEOUT)
        .await?;
    if !packages.contains(PACKAGE) {
        return Err(EngineError::Channel(format!(
            "This ROM has no ADB test-provider support, and the patched app is not installed (expected {PACKAGE})"
        )));
    }
    adb.shell_checked(
        &udid,
        &["appops", "set", PACKAGE, "android:mock_location", "allow"],
        ADB_TIMEOUT,
    )
    .await?;
    Ok(SettingsChannel {
        adb,
        udid,
        options,
        injections: BTreeMap::new(),
    })
}

/// testprovider 通道 — android.py:192-247。
#[derive(Debug)]
pub struct TestProviderChannel {
    adb: Arc<Adb>,
    udid: String,
    options: AndroidOptions,
    original_mode: Option<String>,
    providers: Vec<Provider>,
    last_updates: BTreeMap<String, Instant>,
    injections: BTreeMap<String, Injection>,
}

impl TestProviderChannel {
    fn provider_name(provider: Provider) -> &'static str {
        match provider {
            Provider::Gps => "gps",
            Provider::Network => "network",
            Provider::Both => unreachable!("Both never registers as a provider"),
        }
    }

    /// 注册测试 provider 并启用 (android.py:204-217 的命令序列)。
    async fn add_test_provider(&self, name: &str) -> Result<(), EngineError> {
        self.adb
            .shell_checked(
                &self.udid,
                &[
                    "cmd",
                    "location",
                    "providers",
                    "add-test-provider",
                    name,
                    "--requiresSatellite",
                    "--supportsAltitude",
                    "--supportsSpeed",
                    "--supportsBearing",
                ],
                ADB_TIMEOUT,
            )
            .await?;
        self.adb
            .shell_checked(
                &self.udid,
                &[
                    "cmd",
                    "location",
                    "providers",
                    "set-test-provider-enabled",
                    name,
                    "true",
                ],
                ADB_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    /// 确保 provider 处于 test 状态。真机发现: Joyrun 启动跑步时会把 shell 注册的
    /// test provider 还原成非 test provider, 后续 set-test-provider-location 报
    /// "not a test provider"。这里先 remove 残留再重新 add, 使状态可恢复。
    async fn ensure_provider(&mut self, provider: Provider) -> Result<(), EngineError> {
        if self.providers.contains(&provider) {
            return Ok(());
        }
        let name = Self::provider_name(provider);
        let _ = self
            .adb
            .shell_checked(
                &self.udid,
                &["cmd", "location", "providers", "remove-test-provider", name],
                ADB_TIMEOUT,
            )
            .await;
        self.add_test_provider(name).await?;
        self.providers.push(provider);
        Ok(())
    }

    async fn set_test_location(
        &self,
        name: &str,
        location: &str,
        accuracy: f64,
    ) -> Result<(), EngineError> {
        self.adb
            .shell_checked(
                &self.udid,
                &[
                    "cmd",
                    "location",
                    "providers",
                    "set-test-provider-location",
                    name,
                    "--location",
                    location,
                    "--accuracy",
                    &fmt_num(accuracy),
                ],
                ADB_TIMEOUT,
            )
            .await?;
        Ok(())
    }
}

#[async_trait]
impl InjectChannel for TestProviderChannel {
    async fn set_point(
        &mut self,
        point: Point,
        accuracy_factor: f64,
        force: bool,
    ) -> Result<bool, EngineError> {
        let (lat, lon) = (point.latitude, point.longitude);
        if !lat.is_finite()
            || !lon.is_finite()
            || !(-90.0..=90.0).contains(&lat)
            || !(-180.0..=180.0).contains(&lon)
        {
            return Err(EngineError::Invalid("Invalid coordinates".into()));
        }
        let now = Instant::now();
        let selected: &[Provider] = match self.options.provider {
            Provider::Gps => &[Provider::Gps],
            Provider::Network => &[Provider::Network],
            Provider::Both => &[Provider::Gps, Provider::Network],
        };
        let location = format!("{lat:.8},{lon:.8}");
        let mut sent = false;
        for provider in selected {
            // network 测试源有独立节拍, 不回补错过的更新 (android.py:196-199)。
            if !force
                && *provider == Provider::Network
                && self
                    .last_updates
                    .get("network")
                    .is_some_and(|t| now.duration_since(*t) < self.options.network_interval_dur())
            {
                continue;
            }
            let name = Self::provider_name(*provider);
            self.ensure_provider(*provider).await?;
            let base = match provider {
                Provider::Gps => self.options.gps_accuracy,
                Provider::Network => self.options.network_accuracy,
                Provider::Both => unreachable!(),
            };
            // 拟真精度漂移 (realism.accuracy_factor), 钳到 ≥3 m 不违背常识。
            let accuracy = (base * accuracy_factor).max(3.0);
            if let Err(error) = self.set_test_location(name, &location, accuracy).await {
                // Joyrun 启动跑步时会把 test provider 还原为非 test 状态; 重新注册后
                // 重试一次, 避免整个会话掉线/冻结在起点。
                if error.to_string().contains("not a test provider") {
                    tracing::warn!(
                        udid = %self.udid,
                        provider = name,
                        "test provider 被系统/应用重置, 重新注册后重试"
                    );
                    self.providers.retain(|candidate| candidate != provider);
                    self.ensure_provider(*provider).await?;
                    self.set_test_location(name, &location, accuracy).await?;
                } else {
                    return Err(error);
                }
            }
            self.last_updates.insert(name.to_owned(), now);
            self.injections.insert(
                name.to_owned(),
                Injection {
                    lat,
                    lng: lon,
                    accuracy_m: accuracy,
                },
            );
            sent = true;
        }
        Ok(sent)
    }

    async fn arm(&mut self) -> Result<(), EngineError> {
        // connect 成功与每次 start 都重新确保 test provider 处于 test 状态:
        // Joyrun/系统可能在上一次播放后把它还原, 导致后续注入全部失败。
        let selected: Vec<Provider> = match self.options.provider {
            Provider::Gps => vec![Provider::Gps],
            Provider::Network => vec![Provider::Network],
            Provider::Both => vec![Provider::Gps, Provider::Network],
        };
        for provider in selected {
            self.ensure_provider(provider).await?;
        }
        Ok(())
    }

    async fn clear(&mut self) -> Result<(), EngineError> {
        let mut errors = Vec::new();
        for provider in std::mem::take(&mut self.providers) {
            let name = Self::provider_name(provider);
            if let Err(err) = self
                .adb
                .shell_checked(
                    &self.udid,
                    &["cmd", "location", "providers", "remove-test-provider", name],
                    CLEAR_TIMEOUT,
                )
                .await
            {
                errors.push(err.to_string());
            }
            self.last_updates.remove(name);
            self.injections.remove(name);
        }
        finish_clear(errors)
    }

    async fn shutdown(&mut self) -> Result<(), EngineError> {
        self.clear().await?;
        if let Some(original) = self.original_mode.take() {
            self.adb
                .shell_checked(
                    &self.udid,
                    &[
                        "appops",
                        "set",
                        "com.android.shell",
                        "android:mock_location",
                        &original,
                    ],
                    ADB_TIMEOUT,
                )
                .await?;
        }
        Ok(())
    }

    fn mode(&self) -> ChannelMode {
        ChannelMode::TestProvider
    }

    fn diagnostics(&self) -> Diagnostics {
        Diagnostics {
            horizontal_accuracy: true,
            sensors: false,
            raw_gnss: false,
            mock: true,
            mode: Some(ChannelMode::TestProvider),
            options: self.options,
            injections: self.injections.clone(),
        }
    }

    fn udid(&self) -> &str {
        &self.udid
    }
}

impl AndroidOptions {
    /// network_interval 以 Duration 参与节流。
    fn network_interval_dur(&self) -> Duration {
        Duration::from_secs_f64(self.network_interval)
    }
}

/// settings 通道 — android.py:166-191, 212-226。执行端在手机内 GpsFeed。
#[derive(Debug)]
pub struct SettingsChannel {
    adb: Arc<Adb>,
    udid: String,
    options: AndroidOptions,
    injections: BTreeMap<String, Injection>,
}

#[async_trait]
impl InjectChannel for SettingsChannel {
    async fn set_point(
        &mut self,
        point: Point,
        accuracy_factor: f64,
        _force: bool,
    ) -> Result<bool, EngineError> {
        let (lat, lon) = (point.latitude, point.longitude);
        if !lat.is_finite()
            || !lon.is_finite()
            || !(-90.0..=90.0).contains(&lat)
            || !(-180.0..=180.0).contains(&lon)
        {
            return Err(EngineError::Invalid("Invalid coordinates".into()));
        }
        // 拟真精度漂移 (realism.accuracy_factor), 钳到 ≥3 m; 设备端 GpsFeed 原样使用。
        let accuracy = (self.options.gps_accuracy * accuracy_factor).max(3.0);
        let value = format!("{lat:.8},{lon:.8},{}", fmt_num(accuracy));
        self.adb
            .shell_checked(
                &self.udid,
                &["settings", "put", "global", "jrpos", &value],
                ADB_TIMEOUT,
            )
            .await?;
        self.injections.insert(
            "gps".to_owned(),
            Injection {
                lat,
                lng: lon,
                accuracy_m: accuracy,
            },
        );
        Ok(true)
    }

    async fn arm(&mut self) -> Result<(), EngineError> {
        self.adb
            .shell_checked(
                &self.udid,
                &["settings", "put", "global", "jrgps_feed", "1"],
                ADB_TIMEOUT,
            )
            .await?;
        Ok(())
    }

    async fn clear(&mut self) -> Result<(), EngineError> {
        let mut errors = Vec::new();
        for args in [
            &["settings", "put", "global", "jrgps_feed", "0"][..],
            &["settings", "delete", "global", "jrpos"][..],
        ] {
            if let Err(err) = self
                .adb
                .shell_checked(&self.udid, args, CLEAR_TIMEOUT)
                .await
            {
                errors.push(err.to_string());
            }
        }
        self.injections.remove("gps");
        finish_clear(errors)
    }

    async fn shutdown(&mut self) -> Result<(), EngineError> {
        self.clear().await?;
        // 退出 settings 会话时同步撤销目标 app 的 mock_location appop, 避免平时残留风控痕迹。
        let _ = self
            .adb
            .shell_checked(
                &self.udid,
                &["appops", "set", PACKAGE, "android:mock_location", "default"],
                ADB_TIMEOUT,
            )
            .await;
        Ok(())
    }

    fn mode(&self) -> ChannelMode {
        ChannelMode::Settings
    }

    fn diagnostics(&self) -> Diagnostics {
        Diagnostics {
            horizontal_accuracy: true,
            sensors: false,
            raw_gnss: false,
            mock: true,
            mode: Some(ChannelMode::Settings),
            options: self.options,
            injections: self.injections.clone(),
        }
    }

    fn udid(&self) -> &str {
        &self.udid
    }
}

/// 清理错误汇聚 — android.py:223-225 / 239-240 的消息文本。
fn finish_clear(errors: Vec<String>) -> Result<(), EngineError> {
    if errors.is_empty() {
        return Ok(());
    }
    Err(EngineError::Channel(format!(
        "Android cleanup failed; reconnect to restore location: {}",
        errors.join("; ")
    )))
}

#[cfg(test)]
mod tests;
