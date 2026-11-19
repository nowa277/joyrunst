//! jr-registry — 设备登记事实源 (`devices.json`) 读写。
//!
//! 行为基准: `reference/webui/store.py` (校验/备份) 与 `reference/devices.json` (格式)。
//! 兼容差异: mode 额外接受 `"auto"` (joyrun_new_device.sh 会写入该值, store.py 会在
//! 下次保存时拒绝 — 这里放宽为合法值并在 connect 时探测)。

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// 登记条目 — 字段与 paceghost devices.json 一致。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceEntry {
    pub serial: String,
    /// WiFi adb 地址 `ip:5555` (空 = 未开通)。
    #[serde(default)]
    pub wifi: String,
    #[serde(default)]
    pub port: u16,
    /// `"testprovider" | "settings" | "auto"` (auto = connect 时探测)。
    #[serde(default = "default_mode")]
    pub mode: String,
    /// 步频 (步/分), 预置写入 jrstep_cadence。
    #[serde(default = "default_cadence")]
    pub cadence: u32,
    /// 目标配速 km/h。
    #[serde(default = "default_speed")]
    pub speed_kmh: f64,
    /// 人脸源图路径 (PC 侧)。
    #[serde(default)]
    pub face: String,
    /// ANDROID_ID 覆盖值 (16 hex; opt-in — 见 [`DeviceEntry::normalize_device_identity`])。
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

/// 登记错误 — 文本尽量对齐 store.py。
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
    /// 规范化单条记录 (store.py `_norm_entry`): serial 必填; port 1..=65535;
    /// mode ∈ {testprovider, settings, auto}; wifi 缺端口自动补 `:5555`。
    ///
    /// # Errors
    /// 校验失败时 [`RegistryError::Invalid`]。
    pub fn normalize(mut self) -> Result<Self, RegistryError> {
        todo!()
    }

    /// jrdevice 写策略 (pitfalls #11 固化): **已值绝不覆盖** — 仅当设备当前值为空
    /// 且 registry 配置了才写; `jrdevice_rand` 恒归 0。
    /// 返回 (写入动作是否成功, 诊断文本)。adb 交互由调用方注入 — 本 crate 纯数据。
    #[must_use]
    pub fn plan_device_identity(&self, device_current: &str) -> DeviceIdentityPlan {
        todo!()
    }
}

/// [`DeviceEntry::plan_device_identity`] 的产出 — 执行器 (jr-preset) 照此下发 adb。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceIdentityPlan {
    /// 保持设备现值, 不写 jrdevice。
    Keep { current: String },
    /// 写 registry 配置值 (设备当前为空)。
    Write { value: String },
    /// registry 未配置且设备为空 — 保持原样。
    Passthrough,
}

/// 登记文件句柄 — 路径 + 备份目录。
#[derive(Debug, Clone)]
pub struct Registry {
    path: PathBuf,
    backup_dir: PathBuf,
}

impl Registry {
    /// 默认位置: `<repo>/devices.json`, 备份 `<repo>/backups/` — 与 paceghost 同布局。
    #[must_use]
    pub fn at(path: PathBuf) -> Self {
        let backup_dir = path
            .parent()
            .map(|p| p.join("backups"))
            .unwrap_or_else(|| PathBuf::from("backups"));
        Self { path, backup_dir }
    }

    /// 备份目录。
    #[must_use]
    pub fn backup_dir(&self) -> &Path {
        &self.backup_dir
    }

    /// 读取并校验整表 — `_` 前缀键原样保留 (元数据), 其余键过 alias 正则
    /// `^[a-z][a-z0-9_]*$` (store.py:14)。
    ///
    /// # Errors
    /// 文件/JSON/校验错误。
    pub fn load(&self) -> Result<RegistryDoc, RegistryError> {
        todo!()
    }

    /// 保存整表 — 先备份 (devices.json.bak-<时间戳>, 最多留 10 份, store.py:79-85)。
    ///
    /// # Errors
    /// 校验/备份/写入失败。
    pub fn save(&self, doc: &RegistryDoc) -> Result<(), RegistryError> {
        todo!()
    }
}

/// 整表: alias → 条目; `_` 前缀键为元数据 (原样透传)。
#[derive(Debug, Clone, Default)]
pub struct RegistryDoc {
    pub entries: Vec<(String, DeviceEntry)>,
    /// `_` 前缀元数据键 (json 原值)。
    pub meta: Vec<(String, serde_json::Value)>,
}

impl RegistryDoc {
    /// 按 alias 取条目。
    #[must_use]
    pub fn get(&self, alias: &str) -> Option<&DeviceEntry> {
        self.entries.iter().find(|(a, _)| a == alias).map(|(_, e)| e)
    }

    /// upsert 一条 (存在则替换, 否则追加; alias 校验在此处)。
    ///
    /// # Errors
    /// alias 非法时 [`RegistryError::Invalid`]。
    pub fn upsert(&mut self, alias: &str, entry: DeviceEntry) -> Result<(), RegistryError> {
        todo!()
    }

    /// 端口占用查重 (store.py:56-58) — 返回重复端口 (若有)。
    #[must_use]
    pub fn duplicate_port(&self) -> Option<u16> {
        todo!()
    }

    /// 下一个空闲端口 — store.py:104-109: `max(used, default=8764) + 1`。
    #[must_use]
    pub fn next_port(&self) -> u16 {
        todo!()
    }
}

#[cfg(test)]
mod tests;
