//! jr-preset — Device preset pipeline (mirrors `reference/webui/adbtools.py:84-128`)
//! and face image push (`reference/webui/runner.py:95-122`).
//!
//! Device presetting is a first-class, idempotent, re-entrant pipeline (pitfalls #1/#10);
//! each step emits a [`PresetStep`] for GUI progress display.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use jr_adb::Adb;
use serde::Serialize;

/// Preset parameters populated from a registry entry or unregistered defaults (`main.py:203-205`).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PresetParams {
    /// `testprovider | settings | auto` — `settings` devices additionally write `secure location_mode 3`.
    pub mode: String,
    /// Target step cadence (steps/min).
    pub cadence: u32,
    /// `ANDROID_ID` override (opt-in; empty leaves device untouched).
    pub jrdevice: String,
}

impl Default for PresetParams {
    /// Defaults for unregistered devices (`main.py:204-205`): `testprovider` / 131.
    fn default() -> Self {
        Self {
            mode: "testprovider".to_owned(),
            cadence: 131,
            jrdevice: String::new(),
        }
    }
}

/// Outcome of a single preset step for GUI pipeline display.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PresetStep {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

/// Fatal preset/push error (non-fatal per-step failures are recorded in [`PresetStep`] instead of aborting).
#[derive(Debug, thiserror::Error)]
pub enum PresetError {
    #[error("{0}")]
    Fatal(String),
}

/// Runs the device preset sequence (`adbtools.py:84-110`):
/// 1. `appops set com.joyrunworld.app android:mock_location <allow|default>`
/// 2. `cmd location set-location-enabled true` (unconditional idempotent toggle, pitfall #1; errors swallowed)
/// 3. `settings` mode only: `settings put secure location_mode 3` (`adbtools.py:97-99`)
/// 4. `settings put global jrstep_cadence <cadence>`
/// 5. `settings put global jrstep_on 1`
/// 6. `settings put global jrface_on 1`
/// 7. Stale-state cleanup: `settings put global jrgps_feed 0` + `settings delete global jrpos`
/// 8. Device identity: [`device_identity`] (`jrdevice` opt-in, pitfall #11)
/// All adb commands time out at 15s; individual step failures record `ok = false` without aborting.
#[expect(
    clippy::doc_lazy_continuation,
    reason = "Trailing summary line intentionally follows the numbered contract list directly"
)]
pub async fn preset(
    adb: &Adb,
    serial: &str,
    params: &PresetParams,
) -> Result<Vec<PresetStep>, PresetError> {
    let mut steps = Vec::with_capacity(8);

    // Only `settings` mode (Huawei in-process GpsFeed) requires `android:mock_location allow` on the target app.
    // `testprovider` mode (vivo via `adb shell cmd location`) does not — reset to `default` to clear stale ops
    // so AppOpsManager does not flag the target app as an active mock-location provider.
    let (op_step_name, op_value) = if params.mode == "settings" {
        ("appops mock_location allow", "allow")
    } else {
        ("appops mock_location clean", "default")
    };
    steps.push(step_from(
        op_step_name,
        shell(
            adb,
            serial,
            &["appops", "set", PACKAGE, "android:mock_location", op_value],
        )
        .await,
    ));

    // Pitfall #1: vivo Wi-Fi reconnects reset the master location toggle; Huawei ROMs strip `cmd location`
    // and exit non-zero. Re-enable unconditionally and swallow any failure so later steps still run.
    let location = shell(
        adb,
        serial,
        &["cmd", "location", "set-location-enabled", "true"],
    )
    .await;
    steps.push(PresetStep {
        name: "cmd location set-location-enabled".to_owned(),
        ok: true,
        detail: if location.is_ok() {
            "ok".to_owned()
        } else {
            "cmd location unavailable (吞错)".to_owned()
        },
    });

    if params.mode == "settings" {
        steps.push(step_from(
            "settings secure location_mode 3",
            shell(
                adb,
                serial,
                &["settings", "put", "secure", "location_mode", "3"],
            )
            .await,
        ));
    }

    let cadence = params.cadence.to_string();
    steps.push(step_from(
        "jrstep_cadence",
        shell(
            adb,
            serial,
            &["settings", "put", "global", "jrstep_cadence", &cadence],
        )
        .await,
    ));
    steps.push(step_from(
        "jrstep_on",
        shell(
            adb,
            serial,
            &["settings", "put", "global", "jrstep_on", "1"],
        )
        .await,
    ));
    steps.push(step_from(
        "jrface_on",
        shell(
            adb,
            serial,
            &["settings", "put", "global", "jrface_on", "1"],
        )
        .await,
    ));

    // Stale-state cleanup (adbtools.py:106-107): run both commands; unlike the Python script's
    // silent ignore, report `ok = false` on failure without halting the pipeline.
    let feed = shell(
        adb,
        serial,
        &["settings", "put", "global", "jrgps_feed", "0"],
    )
    .await;
    let position = shell(adb, serial, &["settings", "delete", "global", "jrpos"]).await;
    let cleanup_detail = match (&feed, &position) {
        (Ok(_), Ok(_)) => String::new(),
        (Err(error), _) => error.to_string(),
        (_, Err(error)) => error.to_string(),
    };
    steps.push(PresetStep {
        name: "清 jrgps_feed/jrpos 残留".to_owned(),
        ok: feed.is_ok() && position.is_ok(),
        detail: clip(&cleanup_detail, DETAIL_LIMIT),
    });

    steps.push(device_identity(adb, serial, params).await?);
    Ok(steps)
}

/// Configures device identity (`adbtools.py:113-128`, pitfall #11): always resets
/// `jrdevice_rand` to `0`, and writes `jrdevice` only when the device has no existing value
/// and `params.jrdevice` is non-empty — **never overwrites an existing value**.
pub async fn device_identity(
    adb: &Adb,
    serial: &str,
    params: &PresetParams,
) -> Result<PresetStep, PresetError> {
    const NAME: &str = "device identity (jrdevice)";

    let read = shell(adb, serial, &["settings", "get", "global", "jrdevice"]).await;
    let (current, read_error) = match read {
        Ok(text) => (text.trim().to_owned(), None),
        // Never write jrdevice when the read fails: cannot verify absence without risking an overwrite.
        Err(error) => (String::new(), Some(error)),
    };

    let mut ok = read_error.is_none();
    let mut passthrough = false;
    let mut detail = if let Some(error) = &read_error {
        format!("settings get global jrdevice failed: {error} (未写 jrdevice)")
    } else if !current.is_empty() && current != "null" {
        if !params.jrdevice.is_empty() && params.jrdevice != current {
            format!(
                "keep existing jrdevice={current} (registry 配置 {} 不一致, 未覆盖)",
                params.jrdevice
            )
        } else {
            format!("keep existing jrdevice={current}")
        }
    } else if !params.jrdevice.is_empty() {
        let put = shell(
            adb,
            serial,
            &["settings", "put", "global", "jrdevice", &params.jrdevice],
        )
        .await;
        ok = put.is_ok();
        match put {
            Ok(_) => format!("set jrdevice={} (registry 配置)", params.jrdevice),
            Err(error) => format!("set jrdevice={} failed: {error}", params.jrdevice),
        }
    } else {
        passthrough = true;
        "jrdevice 未设置且 registry 未配置, 保持原样".to_owned()
    };

    match shell(
        adb,
        serial,
        &["settings", "put", "global", "jrdevice_rand", "0"],
    )
    .await
    {
        Ok(_) if passthrough => detail.push_str(" (rand=0)"),
        Ok(_) => detail.push_str(", rand=0"),
        Err(error) => {
            ok = false;
            detail.push_str(&format!("; jrdevice_rand 写入失败: {error}"));
        }
    }

    Ok(PresetStep {
        name: NAME.to_owned(),
        ok,
        detail: clip(&detail, DETAIL_LIMIT),
    })
}

/// Pushes a face image to the device (parity with `runner.push_face`):
/// center-crops to 1080x1920 JPEG q92 via ImageMagick `magick`, creates the target directory,
/// pushes `face_use.jpg` over adb, and verifies non-zero size via `stat -c %s`.
/// `magick` lookup order: `RUNST_MAGICK` -> `PATH` -> `/usr/bin/magick`.
/// Returns a diagnostic summary including the on-device byte size.
///
/// # Errors
/// Fails if the source image is missing, `magick` fails/times out, or `adb push`/`stat` fails.
pub async fn push_face(
    adb: &Adb,
    serial: &str,
    face_path: &std::path::Path,
) -> Result<String, PresetError> {
    let magick = resolve_magick().ok_or_else(|| {
        PresetError::Fatal(
            "magick 未找到 (RUNST_MAGICK / PATH magick / /usr/bin/magick)".to_owned(),
        )
    })?;
    push_face_with_magick(adb, serial, face_path, &magick).await
}

/// Internal implementation of [`push_face`] accepting an explicit `magick` binary path for env-free testing.
async fn push_face_with_magick(
    adb: &Adb,
    serial: &str,
    face_path: &Path,
    magick: &Path,
) -> Result<String, PresetError> {
    if !face_path.is_file() {
        return Err(PresetError::Fatal(format!(
            "人脸图不存在: {}",
            face_path.display()
        )));
    }

    let face_dir = std::env::temp_dir().join(std::process::id().to_string());
    std::fs::create_dir_all(&face_dir)
        .map_err(|error| PresetError::Fatal(format!("创建人脸临时目录失败: {error}")))?;
    let output = face_dir.join(FACE_FILE);
    // Arm cleanup guard early so any magick/push/stat error or early return removes the temp file.
    let _cleanup = TempFileGuard(output.clone());

    let source = face_path.to_string_lossy();
    let target = output.to_string_lossy();
    let magick_run = tokio::time::timeout(
        MAGICK_TIMEOUT,
        tokio::process::Command::new(magick)
            .arg(source.as_ref())
            .args([
                "-auto-orient",
                "-resize",
                "1080x1920^",
                "-gravity",
                "center",
                "-extent",
                "1080x1920",
                "-strip",
                "-quality",
                "92",
            ])
            .arg(target.as_ref())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .map_err(|_| PresetError::Fatal("magick 处理失败: 超时".to_owned()))?
    .map_err(|error| PresetError::Fatal(format!("magick 执行失败: {error}")))?;
    if !magick_run.status.success() {
        return Err(PresetError::Fatal(format!(
            "magick 处理失败: {}",
            clip(&String::from_utf8_lossy(&magick_run.stderr), 150)
        )));
    }

    // Ignore mkdir failures (matches Python; subsequent adb push will surface real path errors).
    let _ = adb
        .run(
            &["-s", serial, "shell", "mkdir", "-p", FACE_DIR],
            ADB_TIMEOUT,
        )
        .await;

    let device_path = format!("{FACE_DIR}/{FACE_FILE}");
    let pushed = adb
        .run(
            &["-s", serial, "push", target.as_ref(), &device_path],
            PUSH_TIMEOUT,
        )
        .await
        .map_err(|error| PresetError::Fatal(format!("adb push 失败: {error}")))?;
    if pushed.exit_code != 0 {
        return Err(PresetError::Fatal(format!(
            "adb push 失败: {}",
            clip(&pushed.text, 150)
        )));
    }

    let stat = adb
        .shell_checked(serial, &["stat", "-c", "%s", &device_path], ADB_TIMEOUT)
        .await
        .map_err(|error| PresetError::Fatal(format!("adb stat 失败: {error}")))?;
    let size: u64 = stat
        .trim()
        .parse()
        .map_err(|_| PresetError::Fatal(format!("adb stat 输出无法解析: {}", clip(&stat, 150))))?;
    if size == 0 {
        return Err(PresetError::Fatal(
            "adb stat 校验失败: 设备侧 face_use.jpg 为 0 字节".to_owned(),
        ));
    }

    let source_name = face_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(format!("已推送 face_use.jpg ({size} B, 源 {source_name})"))
}

/// Resolves the `magick` binary via `RUNST_MAGICK` -> `PATH` -> `/usr/bin/magick`
/// (same convention as [`Adb::detect`]; candidate must be an existing regular file).
fn resolve_magick() -> Option<PathBuf> {
    magick_from_env().or_else(magick_from_path).or_else(|| {
        let fallback = PathBuf::from("/usr/bin/magick");
        fallback.is_file().then_some(fallback)
    })
}

fn magick_from_env() -> Option<PathBuf> {
    let raw = std::env::var_os("RUNST_MAGICK")?;
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    path.is_file().then_some(path)
}

fn magick_from_path() -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(MAGICK_FILE))
        .find(|candidate| candidate.is_file())
}

/// RAII guard removing the temporary output file and its PID subdir on drop (mirrors Python `finally: unlink`).
struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// Per-command `adb shell` timeout for preset/stat steps (15s baseline from `adbtools.py`).
const ADB_TIMEOUT: Duration = Duration::from_secs(15);
/// Timeout for `adb push` transfer (60s in `runner.py:113`).
const PUSH_TIMEOUT: Duration = Duration::from_secs(60);
/// Timeout for ImageMagick conversion (60s in `runner.py:108`).
const MAGICK_TIMEOUT: Duration = Duration::from_secs(60);
/// Maximum character length for [`PresetStep::detail`] (`adbtools.py:91` `[:200]`).
const DETAIL_LIMIT: usize = 200;
/// Target directory for face images on device (`runner.py:110-113`).
const FACE_DIR: &str = "/sdcard/Android/data/com.joyrunworld.app/files";
/// Target filename on device after push.
const FACE_FILE: &str = "face_use.jpg";
/// Executable filename probed on `PATH` (matches `shutil.which` Windows suffix rules).
#[cfg(windows)]
const MAGICK_FILE: &str = "magick.exe";
#[cfg(not(windows))]
const MAGICK_FILE: &str = "magick";

/// Runs `adb -s <serial> shell <args>` with [`ADB_TIMEOUT`] (15s).
async fn shell(adb: &Adb, serial: &str, args: &[&str]) -> Result<String, jr_adb::Error> {
    adb.shell_checked(serial, args, ADB_TIMEOUT).await
}

/// Converts a shell command outcome into a [`PresetStep`] (`ok = false` on error, non-fatal).
fn step_from(name: &str, outcome: Result<String, jr_adb::Error>) -> PresetStep {
    match outcome {
        Ok(detail) => PresetStep {
            name: name.to_owned(),
            ok: true,
            detail: clip(&detail, DETAIL_LIMIT),
        },
        Err(error) => PresetStep {
            name: name.to_owned(),
            ok: false,
            detail: clip(&error.to_string(), DETAIL_LIMIT),
        },
    }
}

/// Trims whitespace and truncates to at most `limit` Unicode scalar values (Python `detail.strip()[:limit]`).
fn clip(text: &str, limit: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= limit {
        text.to_owned()
    } else {
        text.chars().take(limit).collect()
    }
}

/// Target app package name (duplicated from `jr-engine::PACKAGE` to avoid a crate dependency).
pub const PACKAGE: &str = "com.joyrunworld.app";

#[cfg(test)]
mod tests;
