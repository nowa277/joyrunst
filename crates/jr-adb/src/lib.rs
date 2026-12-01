//! Async `adb` subprocess wrapper for joyrunst (direct argv invocation, no shell).
//!
//! Behavioral baseline: `reference/mockrunning/src/ios_location_controller/android.py:63-109`
//! and `reference/webui/adbtools.py`. Unifies both error conventions (pitfalls #R4):
//! this crate owns process execution and text capture; semantic success checks live in
//! [`Adb::shell_checked`], while callers needing raw exit codes or separated streams
//! (such as `cmd location help` returning -1/255) use [`Adb::run`] or [`Adb::run_split`].

use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::Duration};

/// Default subcommand timeout (matches `android.py:73` 15s; consolidates `adbtools.py` 8/10/20s variants).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);

/// Case-insensitive error substrings sniffed from merged command output (`android.py:92-95`).
const ERROR_MARKERS: [&str; 5] = [
    "error:",
    "exception",
    "failed",
    "cannot connect",
    "unknown command",
];

/// Executable filename probed in `PATH` and `$HOME/.local/bin` (Windows requires `.exe`, matching `shutil.which`).
#[cfg(windows)]
const ADB_FILE: &str = "adb.exe";
#[cfg(not(windows))]
const ADB_FILE: &str = "adb";

/// Handle to a resolved `adb` executable, or an explicit unavailable marker for offline mode.
#[derive(Debug, Clone)]
pub struct Adb {
    executable: Option<PathBuf>,
}

impl Adb {
    /// Resolves the `adb` binary via a single probe chain (pitfalls #R12):
    /// `JOYRUNST_ADB` -> `RUNST_ADB` -> `PATH` directories -> `~/.local/bin/adb` -> executable directory.
    ///
    /// # Errors
    /// Returns [`Error::ExecutableNotFound`] if no candidate exists as a regular file.
    pub fn detect() -> Result<Self, Error> {
        env_candidate()
            .or_else(path_candidate)
            .or_else(home_candidate)
            .or_else(exe_dir_candidate)
            .map(|executable| Self {
                executable: Some(executable),
            })
            .ok_or(Error::ExecutableNotFound)
    }

    /// Constructs an unavailable handle that rejects every subprocess invocation with
    /// [`Error::ExecutableNotFound`] without spawning a child process.
    #[must_use]
    pub fn unavailable() -> Self {
        Self { executable: None }
    }

    /// Constructs a handle from an explicit binary path (for injecting fake `adb` scripts in tests; production callers use [`Adb::detect`]).
    #[must_use]
    pub fn from_path(path: PathBuf) -> Self {
        Self {
            executable: Some(path),
        }
    }

    /// Returns whether an `adb` binary path was configured.
    #[must_use]
    pub fn is_available(&self) -> bool {
        self.executable.is_some()
    }

    /// Path to the resolved `adb` binary, or `None` when [`Adb::unavailable`].
    #[must_use]
    pub fn executable(&self) -> Option<&PathBuf> {
        self.executable.as_ref()
    }

    /// Runs an `adb` subcommand at the raw layer: merges stdout + stderr (lossy UTF-8, trimmed),
    /// kills the child on timeout with [`Error::Timeout`], and returns the raw exit code
    /// without interpreting command-specific quirks (e.g. `cmd location help`).
    ///
    /// # Errors
    /// Returns [`Error::Spawn`] or [`Error::Timeout`].
    pub async fn run(&self, args: &[&str], timeout: Duration) -> Result<RunOutput, Error> {
        let (exit_code, stdout, stderr) = self.spawn_captured(args, timeout).await?;
        let mut text = stdout;
        text.push_str(&stderr);
        Ok(RunOutput {
            exit_code,
            text: text.trim().to_string(),
        })
    }

    /// Runs an `adb` subcommand with separated stdout/stderr for callers that must distinguish
    /// empty stderr (specifically the `android.py:80-91` `cmd location help` -1/255 check).
    ///
    /// # Errors
    /// Returns [`Error::Spawn`] or [`Error::Timeout`].
    pub async fn run_split(&self, args: &[&str], timeout: Duration) -> Result<SplitOutput, Error> {
        let (exit_code, stdout, stderr) = self.spawn_captured(args, timeout).await?;
        Ok(SplitOutput {
            exit_code,
            stdout: stdout.trim().to_string(),
            stderr: stderr.trim().to_string(),
        })
    }

    /// Shared execution core for [`run`](Self::run) and [`run_split`](Self::run_split):
    /// spawns with `kill_on_drop(true)` under a timeout and returns `(exit_code, raw_stdout, raw_stderr)` untrimmed.
    async fn spawn_captured(
        &self,
        args: &[&str],
        timeout: Duration,
    ) -> Result<(i32, String, String), Error> {
        let Some(executable) = &self.executable else {
            return Err(Error::ExecutableNotFound);
        };
        let mut cmd = tokio::process::Command::new(executable);
        cmd.args(args).kill_on_drop(true);
        #[cfg(windows)]
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: prevent console flash in GUI shell
        let output = tokio::time::timeout(timeout, cmd.output())
            .await
            .map_err(|_| Error::Timeout {
                args: owned_args(args),
                timeout,
            })?
            .map_err(Error::Spawn)?;

        Ok((
            // Signal-terminated children lack an exit code; map to -1 (non-zero, preserving error semantics).
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    }

    /// Parses `adb devices -l`, skipping the header and blank lines.
    /// Non-zero exit yields an empty list (`adbtools.py:27-29`: stopped server is not a fatal error).
    ///
    /// # Errors
    /// Returns only spawn/timeout errors.
    pub async fn devices(&self) -> Result<Vec<DeviceInfo>, Error> {
        let out = self.run(&["devices", "-l"], COMMAND_TIMEOUT).await?;
        if out.exit_code != 0 {
            return Ok(Vec::new());
        }
        Ok(parse_devices(&out.text))
    }

    /// Queries `adb -s <serial> get-state`; maps `device`/`offline`/`unauthorized`,
    /// treating any other output or non-zero exit as [`DeviceState::Missing`] (`adbtools.py:53-55`).
    ///
    /// # Errors
    /// Returns only spawn/timeout errors.
    pub async fn get_state(&self, serial: &str) -> Result<DeviceState, Error> {
        let out = self
            .run(&["-s", serial, "get-state"], COMMAND_TIMEOUT)
            .await?;
        if out.exit_code != 0 {
            return Ok(DeviceState::Missing);
        }
        Ok(state_from(&out.text))
    }

    /// Resolves a transport UDID (IP/mDNS) to its hardware serial via `adb -s <udid> get-serialno`,
    /// allowing discovery to deduplicate multiple transports for the same device.
    ///
    /// # Errors
    /// Returns [`Error::CommandFailed`], spawn, or timeout when the device is unreachable or UDID is invalid.
    pub async fn get_serialno(&self, udid: &str) -> Result<String, Error> {
        let args = ["-s", udid, "get-serialno"];
        let out = self.run(&args, COMMAND_TIMEOUT).await?;
        if out.exit_code != 0 || out.text.trim().is_empty() {
            return Err(Error::CommandFailed {
                args: args.iter().map(ToString::to_string).collect(),
                exit: out.exit_code,
                text: out.text,
            });
        }
        Ok(out.text.trim().to_owned())
    }

    /// Runs `adb -s <serial> shell <args>` with semantic failure checking (`android.py:92-95`):
    /// non-zero exit (no special exemptions) OR case-insensitive match on [`ERROR_MARKERS`]
    /// returns [`Error::CommandFailed`].
    ///
    /// # Errors
    /// Returns [`Error::CommandFailed`], spawn, or timeout.
    pub async fn shell_checked(
        &self,
        serial: &str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<String, Error> {
        let mut full_args: Vec<&str> = Vec::with_capacity(args.len() + 3);
        full_args.extend(["-s", serial, "shell"]);
        full_args.extend_from_slice(args);
        let out = self.run(&full_args, timeout).await?;
        if out.is_error() {
            return Err(command_failed(&full_args, &out));
        }
        Ok(out.text)
    }

    /// Runs `adb connect <addr>`; succeeds iff exit is 0, output contains `"connected"`,
    /// and neither `"cannot"` nor `"failed"` appears (case-insensitive; `adbtools.py:58-62`).
    ///
    /// # Errors
    /// Returns [`Error::CommandFailed`] when the connection check fails, or spawn/timeout errors.
    pub async fn connect_wifi(&self, address: &str) -> Result<String, Error> {
        let out = self.run(&["connect", address], COMMAND_TIMEOUT).await?;
        let lower = out.text.to_lowercase();
        if out.exit_code == 0
            && lower.contains("connected")
            && !lower.contains("cannot")
            && !lower.contains("failed")
        {
            Ok(out.text)
        } else {
            Err(command_failed(&["connect", address], &out))
        }
    }

    /// Restarts the adb daemon: `kill-server`, 1s settle delay, then `start-server` (`joyrun_up.sh:28-31`).
    ///
    /// # Errors
    /// Returns spawn or timeout errors.
    pub async fn restart_server(&self) -> Result<(), Error> {
        self.run(&["kill-server"], COMMAND_TIMEOUT).await?;
        tokio::time::sleep(Duration::from_secs(1)).await;
        self.run(&["start-server"], COMMAND_TIMEOUT).await?;
        Ok(())
    }

    /// Lists wireless debugging services via `adb mdns services`.
    /// Returns an empty list on non-zero exit (discovery is advisory and must not block the main path).
    ///
    /// # Errors
    /// Returns only spawn/timeout errors.
    pub async fn mdns_services(&self) -> Result<Vec<MdnsService>, Error> {
        let out = self.run(&["mdns", "services"], COMMAND_TIMEOUT).await?;
        if out.exit_code != 0 {
            return Ok(Vec::new());
        }
        Ok(parse_mdns_services(&out.text))
    }

    /// Pairs with an Android 11+ wireless debugging endpoint via `adb pair <addr> <code>` (6-digit code).
    /// Redacts the pairing code from error diagnostics (`android.py:94-95`).
    ///
    /// # Errors
    /// Returns [`Error::CommandFailed`] on invalid code or pairing failure, plus spawn/timeout errors.
    pub async fn pair(&self, address: &str, code: &str) -> Result<String, Error> {
        if code.len() != 6 || !code.bytes().all(|b| b.is_ascii_digit()) {
            return Err(Error::CommandFailed {
                args: vec!["pair".to_owned(), address.to_owned(), "******".to_owned()],
                exit: -1,
                text: "pairing code must contain six digits".to_owned(),
            });
        }
        let out = self.run(&["pair", address, code], COMMAND_TIMEOUT).await?;
        if out.exit_code != 0 || sniff_error(&out.text) {
            return Err(Error::CommandFailed {
                args: vec!["pair".to_owned(), address.to_owned(), "******".to_owned()],
                exit: out.exit_code,
                text: out.text.clone(),
            });
        }
        Ok(out.text)
    }
}

/// Raw output of [`Adb::run`].
#[derive(Debug, Clone)]
pub struct RunOutput {
    pub exit_code: i32,
    /// Merged stdout + stderr, lossy UTF-8, trimmed.
    pub text: String,
}

impl RunOutput {
    /// Combined exit-code and error-marker check (`android.py:92-95`, without help-command exemptions).
    #[must_use]
    pub fn is_error(&self) -> bool {
        self.exit_code != 0 || sniff_error(&self.text)
    }
}

/// Separated stdout/stderr output of [`Adb::run_split`].
#[derive(Debug, Clone)]
pub struct SplitOutput {
    pub exit_code: i32,
    /// Lossy UTF-8 stdout, trimmed.
    pub stdout: String,
    /// Lossy UTF-8 stderr, trimmed.
    pub stderr: String,
}

/// Classification of an `adb mdns services` advertisement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MdnsKind {
    /// `_adb-tls-connect._tcp.` — already paired and directly connectable.
    Connect,
    /// `_adb-tls-pairing._tcp.` — awaiting 6-digit pairing code.
    Pairing,
    /// `_adb._tcp.` — legacy unencrypted tcpip broadcast.
    Legacy,
    Other,
}

/// Single parsed line from `adb mdns services`: `<name> <service_type> <addr:port>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdnsService {
    pub name: String,
    pub kind: MdnsKind,
    pub address: String,
}

/// Parses 3-column whitespace-delimited `adb mdns services` output, ignoring headers and malformed lines.
fn parse_mdns_services(text: &str) -> Vec<MdnsService> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let name = parts.next()?.to_owned();
            let service_type = parts.next()?.to_owned();
            let address = parts.next()?.to_owned();
            // Accept only mDNS service rows, skipping headers such as "List of discovered mdns services".
            if !service_type.contains("._tcp") && !service_type.contains("._udp") {
                return None;
            }
            let kind = if service_type.contains("_adb-tls-connect") {
                MdnsKind::Connect
            } else if service_type.contains("_adb-tls-pairing") {
                MdnsKind::Pairing
            } else if service_type.contains("_adb._tcp") {
                MdnsKind::Legacy
            } else {
                MdnsKind::Other
            };
            Some(MdnsService {
                name,
                kind,
                address,
            })
        })
        .collect()
}

/// Device record parsed from `adb devices -l`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub serial: String,
    pub state: DeviceState,
    pub model: String,
}

/// Connection state reported by `adb`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeviceState {
    Device,
    Offline,
    Unauthorized,
    /// Unrecognized, absent, or unreachable state.
    Missing,
}

/// Errors produced by the `adb` layer.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("adb executable not found (set RUNST_ADB or install platform-tools)")]
    ExecutableNotFound,
    #[error("adb {args:?} timed out after {timeout:?}")]
    Timeout {
        args: Vec<String>,
        timeout: Duration,
    },
    #[error("failed to spawn adb: {0}")]
    Spawn(#[from] std::io::Error),
    #[error("adb {args:?} failed (exit {exit}): {text}")]
    CommandFailed {
        args: Vec<String>,
        exit: i32,
        text: String,
    },
}

/// Checks `JOYRUNST_ADB` first, falling back to legacy `RUNST_ADB`.
/// Empty values or nonexistent paths fall through to subsequent probe stages.
fn env_candidate() -> Option<PathBuf> {
    ["JOYRUNST_ADB", "RUNST_ADB"].into_iter().find_map(|key| {
        let raw = std::env::var_os(key)?;
        if raw.is_empty() {
            return None;
        }
        let path = PathBuf::from(raw);
        path.is_file().then_some(path)
    })
}

/// Searches `PATH` entries in order for `adb`.
fn path_candidate() -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(ADB_FILE))
        .find(|candidate| candidate.is_file())
}

/// Probes `~/.local/bin/adb` (standard user-local install path in joyrunst environments).
fn home_candidate() -> Option<PathBuf> {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE"))?;
    let path = PathBuf::from(home).join(".local/bin").join(ADB_FILE);
    path.is_file().then_some(path)
}

/// Probes `adb` adjacent to the current executable (`<exe_dir>/adb.exe` or `<exe_dir>/platform-tools/adb.exe`).
fn exe_dir_candidate() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    [
        dir.join(ADB_FILE),
        dir.join("platform-tools").join(ADB_FILE),
    ]
    .into_iter()
    .find(|candidate| candidate.is_file())
}

/// Case-insensitive substring check against [`ERROR_MARKERS`] (`android.py:92-93`).
fn sniff_error(text: &str) -> bool {
    let lower = text.to_lowercase();
    ERROR_MARKERS.iter().any(|marker| lower.contains(marker))
}

fn owned_args(args: &[&str]) -> Vec<String> {
    args.iter().map(|arg| (*arg).to_string()).collect()
}

fn command_failed(args: &[&str], out: &RunOutput) -> Error {
    Error::CommandFailed {
        args: owned_args(args),
        exit: out.exit_code,
        text: out.text.clone(),
    }
}

/// Parses `adb devices -l` (`adbtools.py:25-46`): drops the header line, blanks, and rows with < 2 columns.
fn parse_devices(text: &str) -> Vec<DeviceInfo> {
    text.lines().skip(1).filter_map(parse_device_line).collect()
}

fn parse_device_line(line: &str) -> Option<DeviceInfo> {
    let line = line.trim();
    if line.is_empty() {
        return None;
    }
    let mut parts = line.split_whitespace();
    let serial = parts.next()?;
    let state = parts.next()?;
    let model = parts
        .filter_map(|kv| kv.split_once(':'))
        .find(|(key, _)| *key == "model")
        .map(|(_, value)| value.to_string())
        .unwrap_or_default();
    Some(DeviceInfo {
        serial: serial.to_string(),
        state: state_from(state),
        model,
    })
}

/// Maps raw adb state strings; anything outside `device`/`offline`/`unauthorized` becomes `Missing`.
fn state_from(raw: &str) -> DeviceState {
    match raw {
        "device" => DeviceState::Device,
        "offline" => DeviceState::Offline,
        "unauthorized" => DeviceState::Unauthorized,
        _ => DeviceState::Missing,
    }
}

#[cfg(test)]
mod tests;
