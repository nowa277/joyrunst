//! jr-preset — 设备预置流水线 (对照 `reference/webui/adbtools.py:84-128`) 与
//! 人脸推送 (`reference/webui/runner.py:95-122`)。
//!
//! 预置是一等公民流程 (pitfalls #1/#10): 每步幂等可重入; 步骤产出
//! [`PresetStep`] 列表供 GUI 流水线展示。

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use jr_adb::Adb;
use serde::Serialize;

/// 预置参数 — 从 registry 条目或未登记默认值构造 (main.py:203-205)。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PresetParams {
    /// `testprovider | settings | auto` — settings 机型额外写 `secure location_mode 3`。
    pub mode: String,
    /// 步频 (步/分)。
    pub cadence: u32,
    /// ANDROID_ID 覆盖值 (opt-in; 空 = 不写)。
    pub jrdevice: String,
}

impl Default for PresetParams {
    /// 未登记设备默认 (main.py:204-205): testprovider / 131。
    fn default() -> Self {
        Self {
            mode: "testprovider".to_owned(),
            cadence: 131,
            jrdevice: String::new(),
        }
    }
}

/// 单步结果 — GUI 流水线展示用。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PresetStep {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

/// 预置错误 (单步失败不中断流水线; 此处仅致命 IO 类)。
#[derive(Debug, thiserror::Error)]
pub enum PresetError {
    #[error("{0}")]
    Fatal(String),
}

/// 设备预置 — adbtools.py:84-110 逐步等价:
/// 1. `appops set com.joyrunworld.app android:mock_location allow`
/// 2. `cmd location set-location-enabled true` (无条件幂等, 坑#1; 失败吞掉记 detail)
/// 3. settings 机型: `settings put secure location_mode 3` (adbtools.py:97-99)
/// 4. `settings put global jrstep_cadence <cadence>`
/// 5. `settings put global jrstep_on 1`
/// 6. `settings put global jrface_on 1`
/// 7. 清残留: `settings put global jrgps_feed 0` + `settings delete global jrpos`
/// 8. 设备标识: [`device_identity`] (jrdevice opt-in, 坑#11)
/// 所有 adb 调用超时 15s; 单步失败记录 ok=false 继续 (与 RS 一致, 预置不打断)。
#[expect(
    clippy::doc_lazy_continuation,
    reason = "契约文档注释冻结, 不重排原文缩进"
)]
pub async fn preset(
    adb: &Adb,
    serial: &str,
    params: &PresetParams,
) -> Result<Vec<PresetStep>, PresetError> {
    let mut steps = Vec::with_capacity(8);

    // 仅 settings (华为进程内 GpsFeed) 需要给目标 app 授 android:mock_location allow;
    // testprovider (vivo 走 adb shell cmd location) 不需要, 顺手置 default 清掉残留,
    // 避免系统 AppOpsManager 把目标 app 标成活跃 mock 应用。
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

    // 坑#1: vivo WiFi 重连会重置定位总开关, 华为把 `cmd location` 整体裁掉报非零;
    // 无条件幂等补开, 任何失败都吞掉且不阻断后续步骤。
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

    // 清残留 (adbtools.py:106-107): 两条命令都执行; 与 Python 的静默忽略不同,
    // 失败如实记 ok=false (不阻断后续)。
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

/// 设备标识写入 (adbtools.py:113-128, 坑#11): `jrdevice_rand` 恒归 0;
/// jrdevice 仅当设备当前值为空且 params.jrdevice 非空才写 — **已值绝不覆盖**。
/// 返回该步的 (ok, detail)。
pub async fn device_identity(
    adb: &Adb,
    serial: &str,
    params: &PresetParams,
) -> Result<PresetStep, PresetError> {
    const NAME: &str = "device identity (jrdevice)";

    let read = shell(adb, serial, &["settings", "get", "global", "jrdevice"]).await;
    let (current, read_error) = match read {
        Ok(text) => (text.trim().to_owned(), None),
        // 读不到现值时绝不写入 jrdevice: 无法确认是否已有值, 写入可能覆盖设备身份。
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

/// 人脸推送 — runner.push_face 等价:
/// magick 裁 1080x1920 center-crop JPEG q92 → `mkdir -p` 设备目录 → adb push
/// `face_use.jpg` → `stat -c %s` 校验。magick 路径: `RUNST_MAGICK` → PATH `magick`
/// → `/usr/bin/magick`。返回诊断文本 (含设备侧字节数)。
///
/// # Errors
/// 源图缺失 / magick 失败 / push 失败。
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

/// [`push_face`] 的实现体 — 显式传入 magick 路径, 便于无环境变量注入的测试。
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
    // 提前登记清理: magick/push/stat 任一失败或提前返回都会删除临时文件。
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

    // 目录失败与 Python 一致地忽略 (push 本身会报错)。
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

/// magick 路径解析链: `RUNST_MAGICK` → `PATH` → `/usr/bin/magick` (同 [`Adb::detect`] 风格,
/// 候选必须是真实文件)。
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

/// 临时输出清理 — `Drop` 覆盖所有提前返回路径 (Python 的 `finally: unlink`)。
struct TempFileGuard(PathBuf);

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
        if let Some(dir) = self.0.parent() {
            let _ = std::fs::remove_dir(dir);
        }
    }
}

/// 预置/推送单条 adb 子命令超时 — adbtools.py 的 15s 基准。
const ADB_TIMEOUT: Duration = Duration::from_secs(15);
/// push 单次传输超时 (runner.py:113 的 60s)。
const PUSH_TIMEOUT: Duration = Duration::from_secs(60);
/// magick 处理超时 (runner.py:108 的 60s)。
const MAGICK_TIMEOUT: Duration = Duration::from_secs(60);
/// 步骤 detail 截断长度 — adbtools.py:91 的 `[:200]`。
const DETAIL_LIMIT: usize = 200;
/// 设备侧人脸目录 (runner.py:110-113)。
const FACE_DIR: &str = "/sdcard/Android/data/com.joyrunworld.app/files";
/// 推送后的设备侧文件名。
const FACE_FILE: &str = "face_use.jpg";
/// PATH 探测用的可执行文件名 (与 `shutil.which` 的 Windows 后缀行为一致)。
#[cfg(windows)]
const MAGICK_FILE: &str = "magick.exe";
#[cfg(not(windows))]
const MAGICK_FILE: &str = "magick";

/// `adb -s <serial> shell <args>` 的语义封装 (15s)。
async fn shell(adb: &Adb, serial: &str, args: &[&str]) -> Result<String, jr_adb::Error> {
    adb.shell_checked(serial, args, ADB_TIMEOUT).await
}

/// 把一次 shell 结果转成流水线步骤 (失败 ok=false, 不中断)。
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

/// strip + 按字符截断 (Python `detail.strip()[:limit]`)。
fn clip(text: &str, limit: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= limit {
        text.to_owned()
    } else {
        text.chars().take(limit).collect()
    }
}

/// com.joyrunworld.app 包名 (与 jr-engine::PACKAGE 一致; 独立常量避免 crate 依赖)。
pub const PACKAGE: &str = "com.joyrunworld.app";

#[cfg(test)]
mod tests;
