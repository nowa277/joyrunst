//! jr-core — 纯逻辑内核 (零 IO, 零 adb)。
//!
//! 行为基准: `reference/mockrunning/src/ios_location_controller/motion.py` 与 `gpx.py`。
//! 本 crate 的一切数值语义必须与该快照一致 (golden 测试锁定)。

use serde::{Deserialize, Serialize};

pub mod gpx;
pub mod pyrandom;

/// GPS 点 (十进制度)。约定与 RS 一致: 校验范围 lat -85..85 (route_points), 写设备 -90..90。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub latitude: f64,
    pub longitude: f64,
}

impl Point {
    /// 构造点 (不做范围校验; 范围校验只发生在 [`route_points`] 与注入边界)。
    pub fn new(latitude: f64, longitude: f64) -> Self {
        Self { latitude, longitude }
    }
}

/// 地球半径 (米) — gpx.py:17。
pub const EARTH_RADIUS_M: f64 = 6_371_000.0;

/// 大圆距离 (米), haversine — gpx.py:20-26。
#[must_use]
pub fn distance_meters(a: Point, b: Point) -> f64 {
    todo!()
}

/// 线性插值, fraction 截断到 0..1 — gpx.py:29-34。
#[must_use]
pub fn interpolate(a: Point, b: Point, fraction: f64) -> Point {
    todo!()
}

/// 本地北/东米偏移换算为经纬度 — gpx.py:37-45 (注意 lon_scale 下限 0.01)。
#[must_use]
pub fn offset_point(point: Point, north_m: f64, east_m: f64) -> Point {
    todo!()
}

/// a→b 初始方位角 (弧度) — gpx.py:48-52。
#[must_use]
pub fn bearing_radians(a: Point, b: Point) -> f64 {
    todo!()
}

/// 路线校验错误 — 消息文本与 RS 对齐 (前端显示原文)。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RouteError {
    #[error("Route must contain 2 to 10000 nodes")]
    NodeCount,
    #[error("Coordinates out of range (latitude -85..85, longitude -180..180)")]
    CoordinateRange,
    #[error("Route must have a non-zero length")]
    ZeroLength,
}

/// 校验并规范化路线 — motion.py:8-19。
/// 规则: 2..=10000 点; lat ∈ [-85, 85]; lng ∈ [-180, 180]; 全线总长 ≥ 0.1 m; 全部值有限。
///
/// # Errors
/// 任一规则不满足即 [`RouteError`]。
pub fn route_points(items: &[Point]) -> Result<Vec<Point>, RouteError> {
    todo!()
}

/// 播放设置 7 字段 — motion.py:22-49。
///
/// JSON 语义 = RS 整包替换: 缺字段回落默认值 (motion.py:36 `asdict | data`), 未知字段报错。
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Settings {
    pub speed_kmh: f64,
    pub interval: f64,
    pub speed_variation_pct: f64,
    pub lateral_variation_m: f64,
    pub variation_period: f64,
    #[serde(rename = "loop")]
    pub loop_: bool,
    pub random_seed: i64,
}

impl Default for Settings {
    /// motion.py:23-30 默认值 (5.0 / 1.0 / 10.0 / 1.0 / 12.0 / false / 42)。
    fn default() -> Self {
        Self {
            speed_kmh: 5.0,
            interval: 1.0,
            speed_variation_pct: 10.0,
            lateral_variation_m: 1.0,
            variation_period: 12.0,
            loop_: false,
            random_seed: 42,
        }
    }
}

impl Settings {
    /// 按边界校验 — motion.py:37-48:
    /// speed_kmh 0.1..300 / interval 0.1..10 / speed_variation_pct 0..80 /
    /// lateral_variation_m 0..20 / variation_period 2..120 / loop 必为 bool /
    /// random_seed 整数 0..=2147483647。全部值要求有限 (非 NaN/Inf)。
    ///
    /// # Errors
    /// 越界或非法类型时返回 [`SettingsError`], 文本含字段名与允许区间。
    pub fn validate(&self) -> Result<(), SettingsError> {
        todo!()
    }

    /// RS 整包替换语义: JSON 对象合并到默认值上再校验 (缺字段回落默认, 未知字段报错)。
    ///
    /// # Errors
    /// 非对象 / 未知字段 / 类型不符 / 越界时返回 [`SettingsError`]。
    pub fn parse(value: &serde_json::Value) -> Result<Self, SettingsError> {
        todo!()
    }
}

/// 设置校验错误。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SettingsError {
    #[error("Unknown settings")]
    UnknownField,
    #[error("{0}")]
    Invalid(String),
    #[error("loop must be boolean")]
    LoopNotBool,
    #[error("random_seed must be an integer in 0..2147483647")]
    SeedNotInt,
}

/// [`Motion::advance`] 单步输出。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    pub point: Point,
    pub speed_kmh: f64,
    pub done: bool,
}

/// 运动引擎 — motion.py:70-107 语义 1:1 (确定性: 相位与横向噪声仅由 random_seed 决定)。
pub struct Motion {
    /* points, lengths, total, distance, elapsed, laps, phase, lateral */
}

impl Motion {
    /// 新建引擎; phase = pyrandom(seed).random() * τ, lateral = [`pyrandom`] 字符串种子 "lateral:{seed}"。
    #[must_use]
    pub fn new(points: &[Point], settings: &Settings) -> Self {
        todo!()
    }

    /// 推进 dt 秒, 返回下一个注入点。dt 允许 > interval (调用方已按
    /// `min(pending, 2*interval)` 截断 — playback.py:243-244 语义)。
    pub fn advance(&mut self, dt: f64, settings: &Settings) -> Step {
        todo!()
    }

    /// 路线总长 (米)。
    #[must_use]
    pub fn total(&self) -> f64 {
        todo!()
    }

    /// 已行驶距离 (米; loop 模式为圈内位置)。
    #[must_use]
    pub fn distance(&self) -> f64 {
        todo!()
    }

    /// 模拟耗时 (秒)。
    #[must_use]
    pub fn elapsed(&self) -> f64 {
        todo!()
    }

    /// 循环圈数 (loop 模式累计)。
    #[must_use]
    pub fn laps(&self) -> u64 {
        todo!()
    }
}

/// GPX 解析入口与错误定义在 [`gpx`] 模块。
pub use gpx::{parse_gpx, GpxError};

#[cfg(test)]
mod tests;
