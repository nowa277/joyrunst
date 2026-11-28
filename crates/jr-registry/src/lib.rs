//! Device registry (`devices.json`) reader/writer for joyrunst.
//!
//! Behavioral baseline: `reference/webui/store.py` (validation and backup rotation) and
//! `reference/devices.json` (on-disk schema).
//! Intentional compatibility extensions:
//! - `mode` additionally accepts `"auto"` (`joyrun_new_device.sh` writes it, whereas `store.py`
//!   rejected it on subsequent saves); joyrunst probes the concrete mode at connect time.
//! - Backup filenames use `devices.json.bak-<unix_secs>` instead of `%Y%m%d-%H%M%S` local time
//!   to avoid calendar dependencies; 10-digit Unix timestamps keep lexicographic order equal to
//!   chronological order.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// Maximum number of retained backup files (`store.py` `MAX_BACKUPS = 10`).
const MAX_BACKUPS: usize = 10;
/// Backup filename prefix (`store.py:81`).
const BAK_PREFIX: &str = "devices.json.bak-";
/// Baseline port for [`RegistryDoc::next_port`] on an empty registry (`store.py:106` `default=8764`).
const PORT_BASE: u16 = 8764;
/// Allowed `mode` values; `store.py` accepts only the first two, while `"auto"` is a joyrunst extension.
const VALID_MODES: [&str; 3] = ["testprovider", "settings", "auto"];

/// Single device record matching the `devices.json` schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceEntry {
    pub serial: String,
    /// WiFi adb endpoint `ip:5555` (empty if unconfigured).
    #[serde(default)]
    pub wifi: String,
    #[serde(default)]
    pub port: u16,
    /// Injection mode: `"testprovider" | "settings" | "auto"` (`"auto"` probes on connect).
    #[serde(default = "default_mode")]
    pub mode: String,
    /// Step cadence in steps/min, written to `jrstep_cadence` during preset application.
    #[serde(default = "default_cadence")]
    pub cadence: u32,
    /// Target speed in km/h.
    #[serde(default = "default_speed")]
    pub speed_kmh: f64,
    /// Host-side source image path for face presets.
    #[serde(default)]
    pub face: String,
    /// Opt-in `ANDROID_ID` override (16 hex chars; see [`DeviceEntry::plan_device_identity`]).
    #[serde(default)]
    pub jrdevice: String,
}

fn default_mode() -> String {
    "testprovider".to_owned()
}
fn default_cadence() -> u32 {
    131
}
fn default_speed() -> f64 {
    13.33
}

/// Registry I/O, JSON, and validation errors (messages aligned with `store.py`).
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    #[error("IO: {0}")]
    Io(#[from] std::io::Error),
    #[error("JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("{0}")]
    Invalid(String),
}

impl DeviceEntry {
    /// Trims and validates a single entry (`store.py` `_norm_entry`): requires non-empty `serial`,
    /// `port` in `1..=65535`, `mode` in [`VALID_MODES`], and appends `:5555` to bare `wifi` hosts.
    ///
    /// # Errors
    /// Returns [`RegistryError::Invalid`] if any field fails validation.
    pub fn normalize(mut self) -> Result<Self, RegistryError> {
        self.serial = self.serial.trim().to_owned();
        self.wifi = self.wifi.trim().to_owned();
        self.mode = self.mode.trim().to_owned();
        self.face = self.face.trim().to_owned();
        self.jrdevice = self.jrdevice.trim().to_owned();
        if self.serial.is_empty() {
            return Err(RegistryError::Invalid("serial required".to_owned()));
        }
        if self.port == 0 {
            return Err(RegistryError::Invalid(format!(
                "port invalid: {}",
                self.port
            )));
        }
        if !VALID_MODES.contains(&self.mode.as_str()) {
            let modes = VALID_MODES
                .iter()
                .map(|m| format!("'{m}'"))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(RegistryError::Invalid(format!(
                "mode must be one of ({modes})"
            )));
        }
        if !self.wifi.is_empty() && !self.wifi.contains(':') {
            self.wifi.push_str(":5555");
        }
        Ok(self)
    }

    /// Computes the `jrdevice` write policy (pitfalls #11): never overwrite an existing
    /// device value — write only when the device value is empty/`"null"` and the registry
    /// specifies one (`jrdevice_rand` is always forced to 0 by the executor). Pure decision
    /// logic only; adb execution is injected by the caller.
    #[must_use]
    pub fn plan_device_identity(&self, device_current: &str) -> DeviceIdentityPlan {
        // adbtools.py:118-119: device value is trimmed; both "" and "null" mean unset.
        let current = device_current.trim();
        if !current.is_empty() && current != "null" {
            // Pitfall #11: never overwrite an existing device value, even on registry mismatch.
            // Mismatch diagnostics (adbtools.py:123) are formatted by the executor from
            // self.jrdevice and plan.current; this crate stays pure data.
            return DeviceIdentityPlan::Keep {
                current: current.to_owned(),
            };
        }
        let configured = self.jrdevice.trim();
        if configured.is_empty() {
            DeviceIdentityPlan::Passthrough
        } else {
            DeviceIdentityPlan::Write {
                value: configured.to_owned(),
            }
        }
    }
}

/// Action plan emitted by [`DeviceEntry::plan_device_identity`] for the preset executor (`jr-preset`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceIdentityPlan {
    /// Preserve the existing device value without writing `jrdevice`.
    Keep { current: String },
    /// Write the registry-configured value because the device currently has none.
    Write { value: String },
    /// Both device and registry are unset; leave unchanged.
    Passthrough,
}

/// Handle to a `devices.json` file and its sibling backup directory.
#[derive(Debug, Clone)]
pub struct Registry {
    path: PathBuf,
    backup_dir: PathBuf,
}

impl Registry {
    /// Targets `path` (typically `<repo>/devices.json`) with backups under `<parent>/backups/`.
    #[must_use]
    pub fn at(path: PathBuf) -> Self {
        let backup_dir = path
            .parent()
            .map(|p| p.join("backups"))
            .unwrap_or_else(|| PathBuf::from("backups"));
        Self { path, backup_dir }
    }

    /// Directory storing rotated registry backups.
    #[must_use]
    pub fn backup_dir(&self) -> &Path {
        &self.backup_dir
    }

    /// Path to `devices.json` (used by callers to locate sibling configs such as `mockapps.txt`).
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Loads and validates the registry. Keys prefixed with `_` are preserved verbatim as metadata;
    /// all other keys must match `^[a-z][a-z0-9_]*$` (`store.py:14`).
    ///
    /// # Errors
    /// Returns [`RegistryError`] on I/O, JSON, or schema validation failure.
    pub fn load(&self) -> Result<RegistryDoc, RegistryError> {
        let text = fs::read_to_string(&self.path)?;
        let value: serde_json::Value = serde_json::from_str(&text)?;
        let Some(map) = value.as_object() else {
            return Err(RegistryError::Invalid(
                "devices.json must be an object".to_owned(),
            ));
        };
        let mut doc = RegistryDoc::default();
        for (alias, raw) in map {
            if alias.starts_with('_') {
                doc.meta.push((alias.clone(), raw.clone()));
                continue;
            }
            if !is_ascii_lowercase_snake(alias) {
                return Err(RegistryError::Invalid(format!(
                    "alias [{alias}] must be ascii snake_case (^[a-z][a-z0-9_]*$)"
                )));
            }
            let entry: DeviceEntry = serde_json::from_value(raw.clone())
                .map_err(|e| with_alias(alias, RegistryError::Invalid(e.to_string())))?;
            let entry = entry.normalize().map_err(|e| with_alias(alias, e))?;
            doc.entries.push((alias.clone(), entry));
        }
        if doc.duplicate_port().is_some() {
            return Err(RegistryError::Invalid(
                "duplicate ports in registry".to_owned(),
            ));
        }
        Ok(doc)
    }

    /// Validates, backs up (`devices.json.bak-<unix_secs>`, keeping at most 10; `store.py:79-85`),
    /// and atomically writes the registry.
    ///
    /// # Errors
    /// Returns [`RegistryError`] on validation, backup, serialization, or write failure.
    pub fn save(&self, doc: &RegistryDoc) -> Result<(), RegistryError> {
        // Validate the entire document up front (store.py:76-77) so failures never create backups or touch disk.
        for (alias, entry) in &doc.entries {
            if !is_ascii_lowercase_snake(alias) {
                return Err(RegistryError::Invalid(format!(
                    "alias [{alias}] must be ascii snake_case (^[a-z][a-z0-9_]*$)"
                )));
            }
            entry
                .clone()
                .normalize()
                .map_err(|e| with_alias(alias, e))?;
        }
        if doc.duplicate_port().is_some() {
            return Err(RegistryError::Invalid(
                "duplicate ports in registry".to_owned(),
            ));
        }

        // Rotate backups using Unix seconds (see crate doc for naming difference from store.py:79-85).
        fs::create_dir_all(&self.backup_dir)?;
        if self.path.exists() {
            let stamp = unix_secs();
            fs::copy(
                &self.path,
                self.backup_dir.join(format!("{BAK_PREFIX}{stamp}")),
            )?;
            prune_backups(&self.backup_dir)?;
        }

        // Preserve metadata keys verbatim and append trailing newline to match store.py's json.dumps(...) + "\n".
        let mut out = serde_json::Map::new();
        out.extend(doc.meta.iter().cloned());
        for (alias, entry) in &doc.entries {
            out.insert(alias.clone(), serde_json::to_value(entry)?);
        }
        let mut text = serde_json::to_string_pretty(&serde_json::Value::Object(out))?;
        text.push('\n');

        // Atomic same-filesystem write via sibling temp file + rename.
        // No cross-process file lock: store.py's LOCK only guards in-process threads; callers serialize saves.
        let tmp = self
            .path
            .with_extension(format!("tmp-{}", std::process::id()));
        fs::write(&tmp, text)?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
    }
}

/// In-memory registry document: device entries plus `_`-prefixed passthrough metadata.
#[derive(Debug, Clone, Default)]
pub struct RegistryDoc {
    pub entries: Vec<(String, DeviceEntry)>,
    /// Raw JSON values for `_`-prefixed metadata keys.
    pub meta: Vec<(String, serde_json::Value)>,
}

impl RegistryDoc {
    /// Looks up a device entry by alias.
    #[must_use]
    pub fn get(&self, alias: &str) -> Option<&DeviceEntry> {
        self.entries
            .iter()
            .find(|(a, _)| a == alias)
            .map(|(_, e)| e)
    }

    /// Inserts or replaces an entry after validating `alias`.
    ///
    /// # Errors
    /// Returns [`RegistryError::Invalid`] if `alias` is not lowercase ASCII snake_case.
    pub fn upsert(&mut self, alias: &str, entry: DeviceEntry) -> Result<(), RegistryError> {
        if !is_ascii_lowercase_snake(alias) {
            return Err(RegistryError::Invalid(format!(
                "alias [{alias}] must be ascii snake_case (^[a-z][a-z0-9_]*$)"
            )));
        }
        if let Some((_, slot)) = self.entries.iter_mut().find(|(a, _)| *a == alias) {
            *slot = entry;
        } else {
            self.entries.push((alias.to_owned(), entry));
        }
        Ok(())
    }

    /// Returns the first duplicated port across entries, if any (`store.py:56-58`).
    #[must_use]
    pub fn duplicate_port(&self) -> Option<u16> {
        let mut seen = HashSet::new();
        self.entries
            .iter()
            .map(|(_, e)| e.port)
            .find(|p| !seen.insert(*p))
    }

    /// Allocates the next port as `max(used, default=8764) + 1` (`store.py:104-109`).
    #[must_use]
    pub fn next_port(&self) -> u16 {
        // max + 1 cannot collide with any existing port (making store.py's while loop dead code);
        // saturates at u16::MAX, unreachable for real registry sizes.
        self.entries
            .iter()
            .map(|(_, e)| e.port)
            .max()
            .map_or(PORT_BASE + 1, |m| m.saturating_add(1))
    }
}

/// Hand-rolled equivalent of `store.py:14` `^[a-z][a-z0-9_]*$` to avoid a regex dependency.
fn is_ascii_lowercase_snake(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// Prepends `[alias]` context to validation errors, matching `store.py` diagnostics.
fn with_alias(alias: &str, err: RegistryError) -> RegistryError {
    match err {
        RegistryError::Invalid(msg) => RegistryError::Invalid(format!("[{alias}] {msg}")),
        other => other,
    }
}

/// Current Unix timestamp in seconds for backup filenames (see crate doc).
fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Prunes backups in lexicographic order, retaining the newest [`MAX_BACKUPS`] (`store.py:83-85`).
fn prune_backups(backup_dir: &Path) -> Result<(), RegistryError> {
    let mut baks: Vec<PathBuf> = fs::read_dir(backup_dir)?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with(BAK_PREFIX))
        })
        .collect();
    baks.sort_unstable();
    let excess = baks.len().saturating_sub(MAX_BACKUPS);
    for old in &baks[..excess] {
        // Ignore NotFound (matches store.py missing_ok=True) in case of a concurrent prune.
        if let Err(e) = fs::remove_file(old)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            return Err(e.into());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
