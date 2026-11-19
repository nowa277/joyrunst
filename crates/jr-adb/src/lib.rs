//! jr-adb — adb 子进程封装 (异步, 参数列表调用, 无 shell=True)。
//!
//! 行为基准: `reference/mockrunning/src/ios_location_controller/android.py:63-109` +
//! `reference/webui/adbtools.py`。统一两套错误标准 (pitfalls #R4):
//! 本 crate 只负责进程与文本层; 语义级成败判断提供 [`Adb::shell_checked`],
//! 需要原始输出的调用方 (如 `cmd location help` 的 -1/255 特判) 用 [`Adb::run`]。

use std::{path::PathBuf, time::Duration};

/// adb 可执行封装。
#[derive(Debug, Clone)]
pub struct Adb {
    executable: PathBuf,
}

impl Adb {
    /// 解析 adb 路径 (单一配置链, pitfalls #R12):
    /// `RUNST_ADB` 环境变量 → `PATH` 逐目录探测 → `~/.local/bin/adb`。
    ///
    /// # Errors
    /// 找不到可执行文件时返回 [`Error::ExecutableNotFound`]。
    pub fn detect() -> Result<Self, Error> {
        todo!()
    }

    /// 可执行文件路径。
    #[must_use]
    pub fn executable(&self) -> &PathBuf {
        &self.executable
    }

    /// 执行 adb 子命令 (原始层): 合并 stdout+stderr (UTF-8 lossy, trim 尾部空白),
    /// 超时即 kill 进程并返回 [`Error::Timeout`]。
    /// 退出码原样返回 — 调用方自行判断 (android.py 的 help 怪癖在此层不做)。
    ///
    /// # Errors
    /// [`Error::Spawn`] / [`Error::Timeout`]。
    pub async fn run(&self, args: &[&str], timeout: Duration) -> Result<RunOutput, Error> {
        todo!()
    }

    /// `adb devices -l` 解析 — 跳过表头与空行, 解析 serial/state/model。
    /// `adb` 本身失败 (rc≠0) 返回空列表 (adbtools.py:27-29 语义: server 未起不算错误)。
    ///
    /// # Errors
    /// 仅 spawn/timeout 层错误。
    pub async fn devices(&self) -> Result<Vec<DeviceInfo>, Error> {
        todo!()
    }

    /// `adb -s <serial> get-state` — device/offline/unauthorized; 其余输出或非零 =
    /// [`DeviceState::Missing`] (adbtools.py:53-55 语义: 拿不到状态 = 不在线)。
    ///
    /// # Errors
    /// 仅 spawn/timeout 层错误。
    pub async fn get_state(&self, serial: &str) -> Result<DeviceState, Error> {
        todo!()
    }

    /// 语义层 shell: `adb -s <serial> shell <args>`。
    /// 成败判断 = android.py:92-95: 退出码非零 (无特判豁免) **或** 输出 (小写化) 含
    /// "error:" / "exception" / "failed" / "cannot connect" / "unknown command"
    /// 之一 → [`Error::CommandFailed`]。
    ///
    /// # Errors
    /// [`Error::CommandFailed`] / spawn / timeout。
    pub async fn shell_checked(
        &self,
        serial: &str,
        args: &[&str],
        timeout: Duration,
    ) -> Result<String, Error> {
        todo!()
    }

    /// `adb connect <addr>` — 返回合并文本; 成功判断 = rc==0 且文本含 "connected"
    /// 且不含 "cannot" / "failed" (小写化; adbtools.py:58-62)。
    ///
    /// # Errors
    /// 判定为失败时 [`Error::CommandFailed`]。
    pub async fn connect_wifi(&self, address: &str) -> Result<String, Error> {
        todo!()
    }

    /// adb server 自愈: `kill-server` + 短暂等待 + `start-server` (joyrun_up.sh:28-31)。
    ///
    /// # Errors
    /// spawn/timeout。
    pub async fn restart_server(&self) -> Result<(), Error> {
        todo!()
    }
}

/// [`Adb::run`] 原始输出。
#[derive(Debug, Clone)]
pub struct RunOutput {
    pub exit_code: i32,
    /// stdout+stderr 合并, UTF-8 lossy, 尾部空白已 trim。
    pub text: String,
}

impl RunOutput {
    /// android.py:92-95 的文本+退出码嗅探 (不含 help 特判)。
    #[must_use]
    pub fn is_error(&self) -> bool {
        todo!()
    }
}

/// `adb devices -l` 中的单设备信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceInfo {
    pub serial: String,
    pub state: DeviceState,
    pub model: String,
}

/// 设备在线状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceState {
    Device,
    Offline,
    Unauthorized,
    /// 任何无法识别/缺失的状态。
    Missing,
}

/// adb 层错误。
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
    #[error("no device selected")]
    NoDevice,
}

#[cfg(test)]
mod tests;
