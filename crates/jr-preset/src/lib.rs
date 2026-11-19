//! jr-preset — 设备预置流水线 (对照 `reference/webui/adbtools.py:84-128`) 与
//! 人脸推送 (`reference/webui/runner.py:95-122`)。
//!
//! 预置是一等公民流程 (pitfalls #1/#10): 每步幂等可重入; 步骤产出
//! [`PresetStep`] 列表供 GUI 流水线展示。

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
pub async fn preset(
    adb: &Adb,
    serial: &str,
    params: &PresetParams,
) -> Result<Vec<PresetStep>, PresetError> {
    todo!()
}

/// 设备标识写入 (adbtools.py:113-128, 坑#11): `jrdevice_rand` 恒归 0;
/// jrdevice 仅当设备当前值为空且 params.jrdevice 非空才写 — **已值绝不覆盖**。
/// 返回该步的 (ok, detail)。
pub async fn device_identity(
    adb: &Adb,
    serial: &str,
    params: &PresetParams,
) -> Result<PresetStep, PresetError> {
    todo!()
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
    todo!()
}

/// com.joyrunworld.app 包名 (与 jr-engine::PACKAGE 一致; 独立常量避免 crate 依赖)。
pub const PACKAGE: &str = "com.joyrunworld.app";

#[cfg(test)]
mod tests;
