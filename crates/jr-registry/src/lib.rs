//! jr-registry — 设备登记事实源 (`devices.json`) 读写。
//!
//! 行为基准: `reference/webui/store.py` (校验/备份) 与 `reference/devices.json` (格式)。
//! 兼容差异: mode 额外接受 `"auto"` (joyrun_new_device.sh 会写入该值, store.py 会在
//! 下次保存时拒绝 — 这里放宽为合法值并在 connect 时探测)。
//! 兼容差异: 备份名为 `devices.json.bak-<unix 秒>` — store.py 用 `%Y%m%d-%H%M%S`
//! 本地时间, std 无历法且不引新依赖, 故改用 unix 秒 (unix 秒 10 位定长, 名字典序即时间序)。

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

/// 备份保留份数 (store.py `MAX_BACKUPS = 10`)。
const MAX_BACKUPS: usize = 10;
/// 备份文件名前缀 (store.py:81)。
const BAK_PREFIX: &str = "devices.json.bak-";
/// 空表 [`RegistryDoc::next_port`] 基线 (store.py:106 `default=8764`)。
const PORT_BASE: u16 = 8764;
/// 合法 mode 集合 — store.py 只认前两个, `"auto"` 为本实现的放宽值。
const VALID_MODES: [&str; 3] = ["testprovider", "settings", "auto"];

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

    /// jrdevice 写策略 (pitfalls #11 固化): **已值绝不覆盖** — 仅当设备当前值为空
    /// 且 registry 配置了才写; `jrdevice_rand` 恒归 0。
    /// 返回 (写入动作是否成功, 诊断文本)。adb 交互由调用方注入 — 本 crate 纯数据。
    #[must_use]
    pub fn plan_device_identity(&self, device_current: &str) -> DeviceIdentityPlan {
        // adbtools.py:118-119: 设备取值已 strip, 空串与 "null" 同为"未设置"。
        let current = device_current.trim();
        if !current.is_empty() && current != "null" {
            // 坑 #11: 绝不覆盖设备现值 — registry 配置与现值不一致也一样 Keep;
            // 不一致诊断 (adbtools.py:123 "registry 配置 X 不一致, 未覆盖") 由
            // 执行器结合 self.jrdevice 与 plan 的 current 拼装, 本 crate 纯数据。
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

    /// 登记文件路径 (调用方可据此定位同目录的伴随配置, 如 `mockapps.txt`)。
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 读取并校验整表 — `_` 前缀键原样保留 (元数据), 其余键过 alias 正则
    /// `^[a-z][a-z0-9_]*$` (store.py:14)。
    ///
    /// # Errors
    /// 文件/JSON/校验错误。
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

    /// 保存整表 — 先备份 (devices.json.bak-<时间戳>, 最多留 10 份, store.py:79-85)。
    ///
    /// # Errors
    /// 校验/备份/写入失败。
    pub fn save(&self, doc: &RegistryDoc) -> Result<(), RegistryError> {
        // store.py:76-77 — save 先整体 _validate, 校验不过不产生备份也不落盘。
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

        // 备份 (store.py:79-85) — 名字用 unix 秒, 差异见 crate 文档。
        fs::create_dir_all(&self.backup_dir)?;
        if self.path.exists() {
            let stamp = unix_secs();
            fs::copy(
                &self.path,
                self.backup_dir.join(format!("{BAK_PREFIX}{stamp}")),
            )?;
            prune_backups(&self.backup_dir)?;
        }

        // 内容 = meta 原样 + entries 序列化; 末尾换行对齐 store.py 的 json.dumps(...) + "\n"。
        let mut out = serde_json::Map::new();
        out.extend(doc.meta.iter().cloned());
        for (alias, entry) in &doc.entries {
            out.insert(alias.clone(), serde_json::to_value(entry)?);
        }
        let mut text = serde_json::to_string_pretty(&serde_json::Value::Object(out))?;
        text.push('\n');

        // 原子写: 同目录临时文件 → rename (同文件系统保证 rename 原子性)。
        // 无跨进程锁 — store.py 的 LOCK 仅保护其 webui 进程内线程, 并发保存由调用方串行化。
        let tmp = self
            .path
            .with_extension(format!("tmp-{}", std::process::id()));
        fs::write(&tmp, text)?;
        fs::rename(&tmp, &self.path)?;
        Ok(())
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
        self.entries
            .iter()
            .find(|(a, _)| a == alias)
            .map(|(_, e)| e)
    }

    /// upsert 一条 (存在则替换, 否则追加; alias 校验在此处)。
    ///
    /// # Errors
    /// alias 非法时 [`RegistryError::Invalid`]。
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

    /// 端口占用查重 (store.py:56-58) — 返回重复端口 (若有)。
    #[must_use]
    pub fn duplicate_port(&self) -> Option<u16> {
        let mut seen = HashSet::new();
        self.entries
            .iter()
            .map(|(_, e)| e.port)
            .find(|p| !seen.insert(*p))
    }

    /// 下一个空闲端口 — store.py:104-109: `max(used, default=8764) + 1`。
    #[must_use]
    pub fn next_port(&self) -> u16 {
        // store.py:104-109 — max+1 按定义不在 used 中 (store.py 的 while 循环不可达);
        // 端口耗尽 (u16::MAX 已占) 时饱和返回, 实际登记表规模不可达。
        self.entries
            .iter()
            .map(|(_, e)| e.port)
            .max()
            .map_or(PORT_BASE + 1, |m| m.saturating_add(1))
    }
}

/// store.py:14 的 alias 正则 `^[a-z][a-z0-9_]*$` — 手写等价判断, 不引 regex 依赖。
fn is_ascii_lowercase_snake(s: &str) -> bool {
    let mut chars = s.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_lowercase())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// 反序列化/normalize 错误补 `[alias]` 前缀 — 对齐 store.py 报错文案。
fn with_alias(alias: &str, err: RegistryError) -> RegistryError {
    match err {
        RegistryError::Invalid(msg) => RegistryError::Invalid(format!("[{alias}] {msg}")),
        other => other,
    }
}

/// 当前 unix 秒 — 备份文件名时间戳 (std 无本地历法, 见 crate 文档兼容差异)。
fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// 按名字典序轮换备份, 只留最新 [`MAX_BACKUPS`] 份 (store.py:83-85)。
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
        // missing_ok=True 对齐 store.py — 列表与删除间的竞态不算失败。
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
