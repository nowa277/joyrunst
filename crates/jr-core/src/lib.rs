//! jr-core — 纯逻辑内核 (零 IO, 零 adb)。
//!
//! 行为基准: `reference/mockrunning/src/ios_location_controller/motion.py` 与 `gpx.py`。
//! 本 crate 的一切数值语义必须与该快照一致 (golden 测试锁定)。

use serde::{Deserialize, Serialize};
use std::f64::consts::{PI, TAU};

pub mod gpx;
pub mod pyrandom;

use pyrandom::PyRandom;

/// GPS 点 (十进制度)。约定与 RS 一致: 校验范围 lat -85..85 (route_points), 写设备 -90..90。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub latitude: f64,
    pub longitude: f64,
}

impl Point {
    /// 构造点 (不做范围校验; 范围校验只发生在 [`route_points`] 与注入边界)。
    pub fn new(latitude: f64, longitude: f64) -> Self {
        Self {
            latitude,
            longitude,
        }
    }
}

/// 地球半径 (米) — gpx.py:17。
pub const EARTH_RADIUS_M: f64 = 6_371_000.0;

/// 大圆距离 (米), haversine — gpx.py:20-26。
#[must_use]
pub fn distance_meters(a: Point, b: Point) -> f64 {
    let lat1 = a.latitude.to_radians();
    let lat2 = b.latitude.to_radians();
    let dlat = lat2 - lat1;
    let dlon = (b.longitude - a.longitude).to_radians();
    // 乘法结合顺序与 gpx.py:25 逐项一致, 保证浮点结果逐位一致。
    let sin_dlat_half = (dlat / 2.0).sin();
    let sin_dlon_half = (dlon / 2.0).sin();
    let hav =
        sin_dlat_half * sin_dlat_half + lat1.cos() * lat2.cos() * (sin_dlon_half * sin_dlon_half);
    2.0 * EARTH_RADIUS_M * hav.sqrt().min(1.0).asin()
}

/// 线性插值, fraction 截断到 0..1 — gpx.py:29-34。
#[must_use]
pub fn interpolate(a: Point, b: Point, fraction: f64) -> Point {
    // Python max(0.0, min(1.0, fraction)): NaN 会被 min(1.0, ·) 吸收为 1.0。
    let fraction = 0.0f64.max(1.0f64.min(fraction));
    Point::new(
        a.latitude + (b.latitude - a.latitude) * fraction,
        a.longitude + (b.longitude - a.longitude) * fraction,
    )
}

/// 本地北/东米偏移换算为经纬度 — gpx.py:37-45 (注意 lon_scale 下限 0.01)。
#[must_use]
pub fn offset_point(point: Point, north_m: f64, east_m: f64) -> Point {
    let lat_delta = north_m / EARTH_RADIUS_M;
    let lon_scale = 0.01f64.max(point.latitude.to_radians().cos());
    let lon_delta = east_m / (EARTH_RADIUS_M * lon_scale);
    // 3.141592653589793 与 f64::consts::PI 是同一个双精度值; 保持先乘后除的顺序。
    Point::new(
        point.latitude + lat_delta * 180.0 / PI,
        point.longitude + lon_delta * 180.0 / PI,
    )
}

/// a→b 初始方位角 (弧度) — gpx.py:48-52。
#[must_use]
pub fn bearing_radians(a: Point, b: Point) -> f64 {
    let lat1 = a.latitude.to_radians();
    let lat2 = b.latitude.to_radians();
    let dlon = (b.longitude - a.longitude).to_radians();
    (dlon.sin() * lat2.cos()).atan2(lat1.cos() * lat2.sin() - lat1.sin() * lat2.cos() * dlon.cos())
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
    if !(2..=10000).contains(&items.len()) {
        return Err(RouteError::NodeCount);
    }
    for item in items {
        let (lat, lon) = (item.latitude, item.longitude);
        if !lat.is_finite()
            || !lon.is_finite()
            || !(-85.0..=85.0).contains(&lat)
            || !(-180.0..=180.0).contains(&lon)
        {
            return Err(RouteError::CoordinateRange);
        }
    }
    let total: f64 = items
        .windows(2)
        .map(|pair| distance_meters(pair[0], pair[1]))
        .sum();
    if total < 0.1 {
        return Err(RouteError::ZeroLength);
    }
    Ok(items.to_vec())
}

/// 播放设置 7 字段 — motion.py:22-49。
///
/// JSON 语义 = RS 整包替换: 缺字段回落默认值 (motion.py:36 `asdict | data`), 未知字段报错。
/// 不变式: 传给 [`Motion::new`] / [`Motion::advance`] 前必须经 [`Settings::validate`]
/// (crate 内部所有入口都先校验); 绕过校验手工构造时, 边界行为未定义。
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
        for (value, low, high, name) in [
            (self.speed_kmh, 0.1, 300.0, "speed_kmh"),
            (self.interval, 0.1, 10.0, "interval"),
            (self.speed_variation_pct, 0.0, 80.0, "speed_variation_pct"),
            (self.lateral_variation_m, 0.0, 20.0, "lateral_variation_m"),
            (self.variation_period, 2.0, 120.0, "variation_period"),
        ] {
            if !value.is_finite() || !(low..=high).contains(&value) {
                // Rust f64 Display 与 Python str(float) 同为最短表示 (300.0 → "300")。
                return Err(SettingsError::Invalid(format!(
                    "{name} must be within {low}..{high}"
                )));
            }
        }
        if !(0..=2147483647).contains(&self.random_seed) {
            return Err(SettingsError::SeedNotInt);
        }
        Ok(())
    }

    /// RS 整包替换语义: JSON 对象合并到默认值上再校验 (缺字段回落默认, 未知字段报错)。
    ///
    /// # Errors
    /// 非对象 / 未知字段 / 类型不符 / 越界时返回 [`SettingsError`]。
    pub fn parse(value: &serde_json::Value) -> Result<Self, SettingsError> {
        let object = value.as_object().ok_or(SettingsError::UnknownField)?;
        const KEYS: [&str; 7] = [
            "speed_kmh",
            "interval",
            "speed_variation_pct",
            "lateral_variation_m",
            "variation_period",
            "loop",
            "random_seed",
        ];
        if object.keys().any(|key| !KEYS.contains(&key.as_str())) {
            return Err(SettingsError::UnknownField);
        }
        // 结构体字段按书写顺序求值, 与 motion.py:37-48 的检查顺序一致
        // (五个数值字段 → loop → random_seed)。
        let settings = Self {
            speed_kmh: json_f64(object, "speed_kmh", 5.0, 0.1, 300.0)?,
            interval: json_f64(object, "interval", 1.0, 0.1, 10.0)?,
            speed_variation_pct: json_f64(object, "speed_variation_pct", 10.0, 0.0, 80.0)?,
            lateral_variation_m: json_f64(object, "lateral_variation_m", 1.0, 0.0, 20.0)?,
            variation_period: json_f64(object, "variation_period", 12.0, 2.0, 120.0)?,
            loop_: json_loop(object)?,
            random_seed: json_seed(object)?,
        };
        settings.validate()?;
        Ok(settings)
    }
}

/// 提取数值字段: 缺省回落默认值, 再按 Python `float()` 语义转换并校验区间
/// (motion.py:37-42)。字符串走 `float(str)` 通道; bool 虽被 Python `float(True)`
/// 接受, 但按契约 "类型不符" 报错 (见 PORTING.md)。
fn json_f64(
    object: &serde_json::Map<String, serde_json::Value>,
    key: &str,
    default: f64,
    low: f64,
    high: f64,
) -> Result<f64, SettingsError> {
    let Some(raw) = object.get(key) else {
        return Ok(default);
    };
    let value = match raw {
        serde_json::Value::Number(number) => match number.as_f64() {
            Some(value) => value,
            None => return Err(SettingsError::Invalid(format!("{key} must be a number"))),
        },
        serde_json::Value::String(text) => {
            match text.trim().parse::<f64>() {
                Ok(value) => value,
                // 文本镜像 Python `float(str)` 的 ValueError 消息 (repr 用单引号)。
                Err(_) => {
                    return Err(SettingsError::Invalid(format!(
                        "could not convert string to float: '{text}'"
                    )));
                }
            }
        }
        other => {
            return Err(SettingsError::Invalid(format!(
                "float() argument must be a string or a real number, not '{}'",
                python_type_name(other)
            )));
        }
    };
    if !value.is_finite() || !(low..=high).contains(&value) {
        return Err(SettingsError::Invalid(format!(
            "{key} must be within {low}..{high}"
        )));
    }
    Ok(value)
}

/// JSON 值对应的 Python 类型名 (用于镜像 TypeError 消息文本)。
fn python_type_name(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "NoneType",
        serde_json::Value::Bool(_) => "bool",
        serde_json::Value::Number(_) => "int",
        serde_json::Value::String(_) => "str",
        serde_json::Value::Array(_) => "list",
        serde_json::Value::Object(_) => "dict",
    }
}

/// 提取 loop 字段: 缺省回落 false, 非 bool 报 `LoopNotBool` (motion.py:44-45)。
fn json_loop(object: &serde_json::Map<String, serde_json::Value>) -> Result<bool, SettingsError> {
    match object.get("loop") {
        Some(serde_json::Value::Bool(value)) => Ok(*value),
        Some(_) => Err(SettingsError::LoopNotBool),
        None => Ok(false),
    }
}

/// 提取 random_seed 字段: 缺省回落 42, 非 JSON 整数或越界报 `SeedNotInt` (motion.py:46-48)。
fn json_seed(object: &serde_json::Map<String, serde_json::Value>) -> Result<i64, SettingsError> {
    let Some(raw) = object.get("random_seed") else {
        return Ok(42);
    };
    let in_range = match raw {
        serde_json::Value::Number(number) => {
            number
                .as_i64()
                .is_some_and(|seed| (0..=2147483647).contains(&seed))
                || number.as_u64().is_some_and(|seed| seed <= 2147483647)
        }
        _ => false,
    };
    if !in_range {
        return Err(SettingsError::SeedNotInt);
    }
    Ok(raw.as_i64().expect("in-range seed fits i64"))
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

/// 横向噪声 — motion.py:52-67。目标值由 `uniform(0.35, 0.9)` / `uniform(-1, 1)` 生成,
/// smoothstep 在段内插值, 拐点处斜率连续。
struct LateralNoise {
    rng: PyRandom,
    start: f64,
    end: f64,
    left: f64,
    right: f64,
}

impl LateralNoise {
    /// motion.py:53-57: 字符串种子 "lateral:{seed}"。
    fn new(seed: i64) -> Self {
        let mut rng = PyRandom::from_str_seed(&format!("lateral:{seed}"));
        let start = 0.0;
        let end = 0.35 + (0.9 - 0.35) * rng.random();
        let left = 0.0;
        let right = -1.0 + (1.0 - -1.0) * rng.random();
        Self {
            rng,
            start,
            end,
            left,
            right,
        }
    }

    /// motion.py:59-67。
    fn sample(&mut self, time: f64) -> f64 {
        while time >= self.end {
            self.start = self.end;
            self.end += 0.35 + (0.9 - 0.35) * self.rng.random();
            self.left = self.right;
            self.right = -1.0 + (1.0 - -1.0) * self.rng.random();
        }
        let fraction = (time - self.start) / (self.end - self.start);
        // Smoothstep joins random targets without a sharp change in slope.
        let blend = fraction * fraction * (3.0 - 2.0 * fraction);
        self.left + (self.right - self.left) * blend
    }
}

/// 运动引擎 — motion.py:70-107 语义 1:1 (确定性: 相位与横向噪声仅由 random_seed 决定)。
pub struct Motion {
    points: Vec<Point>,
    lengths: Vec<f64>,
    total: f64,
    distance: f64,
    elapsed: f64,
    laps: u64,
    phase: f64,
    lateral: LateralNoise,
    lateral_time: f64,
}

impl Motion {
    /// 新建引擎; phase = pyrandom(seed).random() * τ, lateral = [`pyrandom`] 字符串种子 "lateral:{seed}"。
    #[must_use]
    pub fn new(points: &[Point], settings: &Settings) -> Self {
        let points = points.to_vec();
        let lengths: Vec<f64> = points
            .windows(2)
            .map(|pair| distance_meters(pair[0], pair[1]))
            .collect();
        let total: f64 = lengths.iter().sum();
        // INVARIANT: random_seed 已由 validate() 校验在 0..=2^31-1, cast 无损
        let phase = PyRandom::new(settings.random_seed as u32).random() * TAU;
        let lateral = LateralNoise::new(settings.random_seed);
        Self {
            points,
            lengths,
            total,
            distance: 0.0,
            elapsed: 0.0,
            laps: 0,
            phase,
            lateral,
            lateral_time: 0.0,
        }
    }

    /// 从持久化的播放进度恢复: 距离/耗时/圈数用于续跑, 相位与横向噪声
    /// 按耗时推进到同一时点, 避免重启后从起点重新开始。
    #[must_use]
    pub fn resume(
        points: &[Point],
        settings: &Settings,
        distance: f64,
        elapsed: f64,
        laps: u64,
    ) -> Self {
        let mut motion = Self::new(points, settings);
        let elapsed = if elapsed.is_finite() && elapsed > 0.0 {
            elapsed
        } else {
            0.0
        };
        let distance = if distance.is_finite() && distance > 0.0 {
            distance
        } else {
            0.0
        };
        motion.distance = if settings.loop_ && motion.total > 0.0 {
            distance % motion.total
        } else {
            distance.min(motion.total)
        };
        motion.elapsed = elapsed;
        motion.laps = laps;
        let turns = elapsed / settings.variation_period;
        motion.phase = (motion.phase + turns * TAU).rem_euclid(TAU);
        motion.lateral_time = turns;
        motion
    }

    /// 推进 dt 秒, 返回下一个注入点。dt 允许 > interval (调用方已按
    /// `min(pending, 2*interval)` 截断 — playback.py:243-244 语义)。
    pub fn advance(&mut self, dt: f64, settings: &Settings) -> Step {
        self.elapsed += dt;
        self.lateral_time += dt / settings.variation_period;
        let wave = (self.elapsed * TAU / settings.variation_period + self.phase).sin();
        let speed = settings.speed_kmh * (1.0 + settings.speed_variation_pct / 100.0 * wave);
        self.distance += speed / 3.6 * dt;
        let done = self.distance >= self.total && !settings.loop_;
        if settings.loop_ {
            // Python int() 向零截断; 里程非负 (speed > 0, dt >= 0) 时与 floor 相同。
            self.laps += (self.distance / self.total) as u64;
            self.distance %= self.total;
        } else {
            self.distance = self.distance.min(self.total);
        }
        let mut remaining = self.distance;
        for (index, length) in self.lengths.iter().enumerate() {
            if remaining <= *length && *length > 0.0 {
                let fraction = remaining / *length;
                let (a, b) = (self.points[index], self.points[index + 1]);
                let mut point = interpolate(a, b, fraction);
                // Taper at nodes so corners and endpoints remain on the route.
                if settings.lateral_variation_m != 0.0 && 0.0 < fraction && fraction < 1.0 {
                    let sway = settings.lateral_variation_m
                        * self.lateral.sample(self.lateral_time)
                        * (PI * fraction).sin();
                    let bearing = bearing_radians(a, b);
                    point = offset_point(point, -bearing.sin() * sway, bearing.cos() * sway);
                }
                return Step {
                    point,
                    speed_kmh: speed,
                    done,
                };
            }
            remaining -= *length;
        }
        Step {
            point: self
                .points
                .last()
                .copied()
                .expect("route has at least 2 points"),
            speed_kmh: speed,
            done,
        }
    }

    /// 路线总长 (米)。
    #[must_use]
    pub fn total(&self) -> f64 {
        self.total
    }

    /// 已行驶距离 (米; loop 模式为圈内位置)。
    #[must_use]
    pub fn distance(&self) -> f64 {
        self.distance
    }

    /// 模拟耗时 (秒)。
    #[must_use]
    pub fn elapsed(&self) -> f64 {
        self.elapsed
    }

    /// 循环圈数 (loop 模式累计)。
    #[must_use]
    pub fn laps(&self) -> u64 {
        self.laps
    }
}

/// GPX 解析入口与错误定义在 [`gpx`] 模块。
pub use gpx::{GpxError, parse_gpx};

#[cfg(test)]
mod tests;
