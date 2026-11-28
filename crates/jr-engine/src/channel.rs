//! Android location injection channels (`testprovider` and `settings`).
//!
//! Channel selection happens at connect time by probing `cmd location help`. All ADB writes go
//! through [`jr_adb::Adb::shell_checked`]; only the help probe uses [`jr_adb::Adb::run_split`]
//! to tolerate ROMs that exit with `-1`/`255` on valid help output.

use std::{collections::BTreeMap, sync::Arc, time::Duration, time::Instant};

use async_trait::async_trait;
use jr_adb::{Adb, DeviceState};
use jr_core::Point;
use serde::Serialize;

use crate::{ADB_TIMEOUT, CLEAR_TIMEOUT, EngineError, PACKAGE, Target};

/// Target mock location provider. Serializes as `"gps" | "network" | "both"`.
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

/// Active injection channel mode (`diagnostics.mode`: `"testprovider" | "settings"`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ChannelMode {
    TestProvider,
    Settings,
}

/// Per-connection Android mock-location options.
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
    /// Parses `android_options` from a connect request.
    /// `None` yields defaults; non-objects or unknown keys return `"Invalid Android test options"`.
    ///
    /// # Errors
    /// Returns [`EngineError::Invalid`] on schema or range validation failure.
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

/// Validates a finite numeric option in `0.1..=maximum` (rejects booleans).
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

/// Most recent location injected into a single provider.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Injection {
    pub lat: f64,
    pub lng: f64,
    pub accuracy_m: f64,
}

/// Channel diagnostics payload exposed in status snapshots.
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

/// Abstraction over an Android location injection backend.
/// Implementations must restrict `jrgps_feed`/`jrpos` mutations to [`Self::arm`] and [`Self::clear`].
#[async_trait]
pub trait InjectChannel: Send {
    /// Injects a single coordinate. Returns `Ok(false)` when throttled and skipped.
    /// `accuracy_factor` (normally `1.0`) scales the provider's base accuracy and is clamped to >=3 m.
    ///
    /// # Errors
    /// Returns [`EngineError::Invalid`] for out-of-range coordinates or an ADB/channel error on failure.
    async fn set_point(
        &mut self,
        point: Point,
        accuracy_factor: f64,
        force: bool,
    ) -> Result<bool, EngineError>;

    /// Arms injection (`jrgps_feed=1` on `settings`; re-ensures test providers on `testprovider`).
    /// Called idempotently on connect and start so `stop -> start` never leaves injection dead.
    ///
    /// # Errors
    /// Returns an error if the underlying ADB command fails.
    async fn arm(&mut self) -> Result<(), EngineError>;

    /// Clears active injection state (`jrgps_feed=0` + delete `jrpos` on `settings`;
    /// removes registered test providers on `testprovider`).
    ///
    /// # Errors
    /// Returns [`EngineError::Channel`] if any cleanup command fails.
    async fn clear(&mut self) -> Result<(), EngineError>;

    /// Final teardown: clears active injection and restores modified `mock_location` appops.
    ///
    /// # Errors
    /// Same as [`Self::clear`].
    async fn shutdown(&mut self) -> Result<(), EngineError>;

    fn mode(&self) -> ChannelMode;
    fn diagnostics(&self) -> Diagnostics;
    /// Resolved transport serial bound to this channel (populated from auto-selection when empty).
    fn udid(&self) -> &str;
}

/// Factory for creating [`InjectChannel`] instances (swapped with a mock under `test-util`).
#[async_trait]
pub trait ChannelSpawner: Send + Sync {
    async fn spawn_channel(
        &self,
        adb: Arc<Adb>,
        target: Target,
        options: AndroidOptions,
    ) -> Result<Box<dyn InjectChannel>, EngineError>;
}

/// Production spawner that probes ROM capabilities and constructs a real channel.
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

/// Connects to an Android target and selects the supported injection channel.
///
/// # Errors
/// Returns [`EngineError::Channel`] if the device is offline/unauthorized or neither channel is supported.
pub async fn connect(
    adb: Arc<Adb>,
    target: Target,
    options: AndroidOptions,
) -> Result<Box<dyn InjectChannel>, EngineError> {
    let mut udid = target.serial().to_owned();
    if let Target::Address(address) = &target {
        adb.connect_wifi(address).await?;
    }
    // Empty `Target::Udid("")` requests auto-selection of the sole authorized device.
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
        // Do not arm here: the state machine owns `jrgps_feed` lifecycle and calls `arm()`
        // uniformly on connect and start.
        Ok(Box::new(settings_connect(adb, udid, options).await?))
    }
}

/// Result of probing `cmd location help` for test-provider support.
struct HelpProbe {
    has_test_provider: bool,
}

async fn help_probe(adb: &Adb, udid: &str) -> Result<HelpProbe, EngineError> {
    let args = ["-s", udid, "shell", "cmd", "location", "help"];
    let out = adb.run_split(&args, ADB_TIMEOUT).await?;
    let merged = format!("{}{}", out.stdout, out.stderr);
    // Some ROMs exit with -1/255 on `cmd location help` while writing valid help text to stdout
    // with an empty stderr; treat that as success when the expected header is present.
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

/// Matches `(?m)^Location service commands:[ \t]*\r?$` without pulling in regex.
fn help_header_ok(stdout: &str) -> bool {
    stdout.lines().any(|line| {
        let line = line.strip_suffix('\r').unwrap_or(line);
        line.trim_end_matches([' ', '\t']) == "Location service commands:"
    })
}

fn truncate500(text: &str) -> String {
    text.chars().take(500).collect()
}

/// Formats an `f64` with Python `str()`-style trailing `.0` for integer values.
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
            // Include raw stdout so vendor-specific appops output formats remain self-diagnosing.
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

/// Extracts the `mock_location` mode from `appops get` output.
/// Matches `mock_location:\s*(allow|ignore|deny|default|foreground)` as a prefix, allowing
/// vendor-specific trailing metadata (e.g., timestamps) after the mode token.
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

/// `cmd location providers` test-provider injection channel.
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

    /// Registers and enables a mock location test provider.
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

    /// Ensures `provider` is registered as a test provider.
    /// Starting a run in Joyrun can strip shell-registered test providers, causing subsequent
    /// injections to fail with `"not a test provider"`; removing stale state first keeps recovery idempotent.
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
            // Network provider runs on its own throttle cadence and drops skipped ticks rather than bursting.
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
            // Apply realism accuracy drift, clamped to >=3 m to stay physically plausible.
            let accuracy = (base * accuracy_factor).max(3.0);
            if let Err(error) = self.set_test_location(name, &location, accuracy).await {
                // Joyrun can reset the test provider on run start; re-register and retry once
                // instead of faulting the session.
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
        // Re-verify test-provider registration on connect and every start; the OS or target app
        // may have cleared it since the previous run.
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
    /// Returns `network_interval` as a [`Duration`] for throttling.
    fn network_interval_dur(&self) -> Duration {
        Duration::from_secs_f64(self.network_interval)
    }
}

/// `settings put global` injection channel consumed by the on-device `GpsFeed` hook.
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
        // Apply realism accuracy drift, clamped to >=3 m; consumed verbatim by on-device GpsFeed.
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
        // Revoke the target app's `mock_location` appop on teardown to leave no residual trace.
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

/// Aggregates non-empty cleanup errors into a single channel error.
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
