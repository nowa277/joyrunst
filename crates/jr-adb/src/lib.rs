//! jr-adb — adb 子进程封装 (异步, 参数列表调用, 无 shell=True)。
//!
//! 行为基准: `reference/mockrunning/src/ios_location_controller/android.py:63-109` +
//! `reference/webui/adbtools.py`。统一两套错误标准 (pitfalls #R4):
//! 本 crate 只负责进程与文本层; 语义级成败判断提供 [`Adb::shell_checked`],
//! 需要原始输出的调用方 (如 `cmd location help` 的 -1/255 特判) 用 [`Adb::run`]。

use serde::{Deserialize, Serialize};
use std::{path::PathBuf, time::Duration};

/// 统一子命令超时 — android.py:73 的 15s (adbtools.py 按 8/10/20s 微调, 收口到该值)。
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);

/// android.py:92-95 的错误嗅探标记 (对小写化后的合并文本做子串匹配)。
const ERROR_MARKERS: [&str; 5] = [
    "error:",
    "exception",
    "failed",
    "cannot connect",
    "unknown command",
];

/// PATH/home 探测用的可执行文件名 (Windows 需 .exe 后缀, 与 shutil.which 一致)。
#[cfg(windows)]
const ADB_FILE: &str = "adb.exe";
#[cfg(not(windows))]
const ADB_FILE: &str = "adb";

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
        env_candidate()
            .or_else(path_candidate)
            .or_else(home_candidate)
            .map(|executable| Self { executable })
            .ok_or(Error::ExecutableNotFound)
    }

    /// 以显式可执行路径构造 — 供测试注入假 adb (生产入口是 [`Adb::detect`])。
    pub fn from_path(path: PathBuf) -> Self {
        Self { executable: path }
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
        let (exit_code, stdout, stderr) = self.spawn_captured(args, timeout).await?;
        let mut text = stdout;
        text.push_str(&stderr);
        Ok(RunOutput {
            exit_code,
            text: text.trim().to_string(),
        })
    }

    /// 分离 stdout/stderr 的原始执行层 — 供调用方实现 android.py:80-91 的
    /// `cmd location help` 退出码 -1/255 特判 (该特判需要 "stderr 为空" 这一条件,
    /// 合并输出无法表达)。
    ///
    /// # Errors
    /// [`Error::Spawn`] / [`Error::Timeout`]。
    pub async fn run_split(&self, args: &[&str], timeout: Duration) -> Result<SplitOutput, Error> {
        let (exit_code, stdout, stderr) = self.spawn_captured(args, timeout).await?;
        Ok(SplitOutput {
            exit_code,
            stdout: stdout.trim().to_string(),
            stderr: stderr.trim().to_string(),
        })
    }

    /// [`run`](Self::run) 与 [`run_split`](Self::run_split) 的公共底层:
    /// spawn (超时即 kill) + 捕获; 返回退出码与 **未 trim** 的 lossy stdout/stderr。
    async fn spawn_captured(
        &self,
        args: &[&str],
        timeout: Duration,
    ) -> Result<(i32, String, String), Error> {
        let output = tokio::time::timeout(
            timeout,
            tokio::process::Command::new(&self.executable)
                .args(args)
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| Error::Timeout {
            args: owned_args(args),
            timeout,
        })?
        .map_err(Error::Spawn)?;

        Ok((
            // 信号终止的进程拿不到退出码, 记 -1 (仍非零, 错误判定语义不变)。
            output.status.code().unwrap_or(-1),
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        ))
    }

    /// `adb devices -l` 解析 — 跳过表头与空行, 解析 serial/state/model。
    /// `adb` 本身失败 (rc≠0) 返回空列表 (adbtools.py:27-29 语义: server 未起不算错误)。
    ///
    /// # Errors
    /// 仅 spawn/timeout 层错误。
    pub async fn devices(&self) -> Result<Vec<DeviceInfo>, Error> {
        let out = self.run(&["devices", "-l"], COMMAND_TIMEOUT).await?;
        if out.exit_code != 0 {
            return Ok(Vec::new());
        }
        Ok(parse_devices(&out.text))
    }

    /// `adb -s <serial> get-state` — device/offline/unauthorized; 其余输出或非零 =
    /// [`DeviceState::Missing`] (adbtools.py:53-55 语义: 拿不到状态 = 不在线)。
    ///
    /// # Errors
    /// 仅 spawn/timeout 层错误。
    pub async fn get_state(&self, serial: &str) -> Result<DeviceState, Error> {
        let out = self
            .run(&["-s", serial, "get-state"], COMMAND_TIMEOUT)
            .await?;
        if out.exit_code != 0 {
            return Ok(DeviceState::Missing);
        }
        Ok(state_from(&out.text))
    }

    /// `adb -s <udid> get-serialno` — 把 IP/mDNS 形式的 udid 解析成物理序列号,
    /// 供发现层合并同一设备的多个 transport 条目。
    ///
    /// # Errors
    /// [`Error::CommandFailed`] / spawn / timeout (设备不可达或 udid 非法)。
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
        let mut full_args: Vec<&str> = Vec::with_capacity(args.len() + 3);
        full_args.extend(["-s", serial, "shell"]);
        full_args.extend_from_slice(args);
        let out = self.run(&full_args, timeout).await?;
        if out.is_error() {
            return Err(command_failed(&full_args, &out));
        }
        Ok(out.text)
    }

    /// `adb connect <addr>` — 返回合并文本; 成功判断 = rc==0 且文本含 "connected"
    /// 且不含 "cannot" / "failed" (小写化; adbtools.py:58-62)。
    ///
    /// # Errors
    /// 判定为失败时 [`Error::CommandFailed`]。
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

    /// adb server 自愈: `kill-server` + 短暂等待 + `start-server` (joyrun_up.sh:28-31)。
    ///
    /// # Errors
    /// spawn/timeout。
    pub async fn restart_server(&self) -> Result<(), Error> {
        self.run(&["kill-server"], COMMAND_TIMEOUT).await?;
        tokio::time::sleep(Duration::from_secs(1)).await;
        self.run(&["start-server"], COMMAND_TIMEOUT).await?;
        Ok(())
    }

    /// `adb mdns services` — 无线调试 (mDNS) 服务列表。
    /// adb 不可用/daemon 未启/rc≠0 一律返回空列表 (发现是 advisory, 不影响主链路)。
    ///
    /// # Errors
    /// 仅 spawn/timeout 层错误。
    pub async fn mdns_services(&self) -> Result<Vec<MdnsService>, Error> {
        let out = self.run(&["mdns", "services"], COMMAND_TIMEOUT).await?;
        if out.exit_code != 0 {
            return Ok(Vec::new());
        }
        Ok(parse_mdns_services(&out.text))
    }

    /// `adb pair <addr> <code>` — 无线调试配对 (Android 11+; 配对码 6 位)。
    /// 配对码不写入错误文本 (android.py:94-95 语义)。
    ///
    /// # Errors
    /// 码非法 → [`Error::CommandFailed`]; 配对失败原样 CommandFailed。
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
        self.exit_code != 0 || sniff_error(&self.text)
    }
}

/// 分离 stdout/stderr 的原始输出 ([`Adb::run_split`])。
#[derive(Debug, Clone)]
pub struct SplitOutput {
    pub exit_code: i32,
    /// utf8 lossy, 尾部空白 trim。
    pub stdout: String,
    /// 同上。
    pub stderr: String,
}

/// mDNS 无线调试服务类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MdnsKind {
    /// `_adb-tls-connect._tcp.` — 已配对, 可直接连接。
    Connect,
    /// `_adb-tls-pairing._tcp.` — 待配对 (需 6 位配对码)。
    Pairing,
    /// `_adb._tcp.` — 旧式 tcpip 广播 (无 TLS)。
    Legacy,
    Other,
}

/// `adb mdns services` 一行: `<name> <service_type> <addr:port>`。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MdnsService {
    pub name: String,
    pub kind: MdnsKind,
    pub address: String,
}

/// `adb mdns services` 输出解析 — 3 列空白分隔; 非 3 列行忽略。
fn parse_mdns_services(text: &str) -> Vec<MdnsService> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let name = parts.next()?.to_owned();
            let service_type = parts.next()?.to_owned();
            let address = parts.next()?.to_owned();
            // 只接受 mDNS 服务类型行 (跳过 "List of discovered mdns services" 等表头/提示行)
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

/// `adb devices -l` 中的单设备信息。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    pub serial: String,
    pub state: DeviceState,
    pub model: String,
}

/// 设备在线状态。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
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
}

/// `RUNST_ADB` 候选: 已设置且指向真实文件才生效 (空值/坏路径回落后续链路)。
fn env_candidate() -> Option<PathBuf> {
    let raw = std::env::var_os("RUNST_ADB")?;
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    path.is_file().then_some(path)
}

/// 逐 `PATH` 目录探测 adb。
fn path_candidate() -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    std::env::split_paths(&paths)
        .map(|dir| dir.join(ADB_FILE))
        .find(|candidate| candidate.is_file())
}

/// `~/.local/bin/adb` 候选 (joyrun 环境的常规安装位)。
fn home_candidate() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let path = PathBuf::from(home).join(".local/bin").join(ADB_FILE);
    path.is_file().then_some(path)
}

/// 小写化子串嗅探 — android.py:92-93。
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

/// `adb devices -l` 解析 — adbtools.py:25-46: 跳过首行表头与空行, 少于两列的行丢弃。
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

/// 状态映射 — contract: device/offline/unauthorized 之外一律 Missing。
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
