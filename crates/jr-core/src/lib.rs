//! Pure kinematics core for joyrunst (zero I/O, zero adb).
//!
//! Behavioral baseline: `reference/mockrunning/src/ios_location_controller/motion.py`
//! and `gpx.py`. All numerical semantics must remain bit-exact against that snapshot
//! (enforced by golden fixtures).

use serde::{Deserialize, Serialize};
use std::f64::consts::{PI, TAU};

pub mod gpx;
pub mod pyrandom;

use pyrandom::PyRandom;

/// WGS84 coordinate in decimal degrees. Route validation bounds latitude to `-85..=85`
/// ([`route_points`]); device injection permits `-90..=90`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Point {
    pub latitude: f64,
    pub longitude: f64,
}

impl Point {
    /// Constructs a point without bounds checking; validation is enforced at [`route_points`] and injection boundaries.
    pub fn new(latitude: f64, longitude: f64) -> Self {
        Self {
            latitude,
            longitude,
        }
    }
}

/// Mean Earth radius in meters (`gpx.py:17`).
pub const EARTH_RADIUS_M: f64 = 6_371_000.0;

/// Great-circle distance in meters via the haversine formula (`gpx.py:20-26`).
#[must_use]
pub fn distance_meters(a: Point, b: Point) -> f64 {
    let lat1 = a.latitude.to_radians();
    let lat2 = b.latitude.to_radians();
    let dlat = lat2 - lat1;
    let dlon = (b.longitude - a.longitude).to_radians();
    // Preserve gpx.py:25 multiplication associativity for bit-exact IEEE 754 results.
    let sin_dlat_half = (dlat / 2.0).sin();
    let sin_dlon_half = (dlon / 2.0).sin();
    let hav =
        sin_dlat_half * sin_dlat_half + lat1.cos() * lat2.cos() * (sin_dlon_half * sin_dlon_half);
    2.0 * EARTH_RADIUS_M * hav.sqrt().min(1.0).asin()
}

/// Linearly interpolates between `a` and `b`, clamping `fraction` to `0.0..=1.0` (`gpx.py:29-34`).
#[must_use]
pub fn interpolate(a: Point, b: Point, fraction: f64) -> Point {
    // Mirrors Python max(0.0, min(1.0, fraction)): NaN is absorbed as 1.0 by min(1.0, .).
    let fraction = 0.0f64.max(1.0f64.min(fraction));
    Point::new(
        a.latitude + (b.latitude - a.latitude) * fraction,
        a.longitude + (b.longitude - a.longitude) * fraction,
    )
}

/// Offsets a point by local north/east meters (`gpx.py:37-45`; clamps `lon_scale >= 0.01` near poles).
#[must_use]
pub fn offset_point(point: Point, north_m: f64, east_m: f64) -> Point {
    let lat_delta = north_m / EARTH_RADIUS_M;
    let lon_scale = 0.01f64.max(point.latitude.to_radians().cos());
    let lon_delta = east_m / (EARTH_RADIUS_M * lon_scale);
    // Keep multiply-before-divide order to match gpx.py IEEE 754 rounding.
    Point::new(
        point.latitude + lat_delta * 180.0 / PI,
        point.longitude + lon_delta * 180.0 / PI,
    )
}

/// Initial forward azimuth from `a` to `b` in radians (`gpx.py:48-52`).
#[must_use]
pub fn bearing_radians(a: Point, b: Point) -> f64 {
    let lat1 = a.latitude.to_radians();
    let lat2 = b.latitude.to_radians();
    let dlon = (b.longitude - a.longitude).to_radians();
    (dlon.sin() * lat2.cos()).atan2(lat1.cos() * lat2.sin() - lat1.sin() * lat2.cos() * dlon.cos())
}

/// Route validation errors; messages match the reference implementation verbatim (surfaced to the UI).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RouteError {
    #[error("Route must contain 2 to 10000 nodes")]
    NodeCount,
    #[error("Coordinates out of range (latitude -85..85, longitude -180..180)")]
    CoordinateRange,
    #[error("Route must have a non-zero length")]
    ZeroLength,
}

/// Validates a route polyline (`motion.py:8-19`).
///
/// Enforces: 2..=10,000 finite points, latitude in `-85..=85`, longitude in `-180..=180`,
/// and total length >= 0.1 m.
///
/// # Errors
/// Returns [`RouteError`] if any constraint fails.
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

/// Playback configuration parameters (`motion.py:22-49`).
///
/// JSON parsing follows whole-object merge semantics: omitted fields fall back to
/// defaults (`asdict | data` in `motion.py:36`), and unknown keys are rejected.
/// Invariant: callers must pass [`Settings::validate`] before constructing or stepping
/// [`Motion`] (enforced by all crate entry points); unvalidated structs have undefined
/// boundary behavior.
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
    /// Reference defaults from `motion.py:23-30` (5.0 / 1.0 / 10.0 / 1.0 / 12.0 / false / 42).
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
    /// Validates field bounds (`motion.py:37-48`):
    /// `speed_kmh` 0.1..=300, `interval` 0.1..=10, `speed_variation_pct` 0..=80,
    /// `lateral_variation_m` 0..=20, `variation_period` 2..=120, `random_seed` 0..=2147483647.
    /// All floating-point fields must be finite.
    ///
    /// # Errors
    /// Returns [`SettingsError`] naming the offending field and allowed range.
    pub fn validate(&self) -> Result<(), SettingsError> {
        for (value, low, high, name) in [
            (self.speed_kmh, 0.1, 300.0, "speed_kmh"),
            (self.interval, 0.1, 10.0, "interval"),
            (self.speed_variation_pct, 0.0, 80.0, "speed_variation_pct"),
            (self.lateral_variation_m, 0.0, 20.0, "lateral_variation_m"),
            (self.variation_period, 2.0, 120.0, "variation_period"),
        ] {
            if !value.is_finite() || !(low..=high).contains(&value) {
                // Rust f64 Display matches Python shortest form for integer-valued floats (e.g. 300.0 -> "300").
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

    /// Parses a JSON settings object by merging onto defaults and validating.
    ///
    /// # Errors
    /// Returns [`SettingsError`] on non-object input, unknown keys, type mismatch, or out-of-range values.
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
        // Struct fields evaluate in declaration order, matching motion.py:37-48
        // (five numeric fields, then loop, then random_seed).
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

/// Extracts a numeric field with default fallback, Python `float()` string parsing,
/// and range validation (`motion.py:37-42`). Unlike Python's `float(True)`, booleans
/// are rejected as type mismatches (per PORTING.md).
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
                // Mirror Python float(str) ValueError text (single-quoted repr).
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

/// Maps a JSON value to its Python type name for TypeError message parity.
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

/// Extracts `loop` with `false` default; rejects non-booleans with `LoopNotBool` (`motion.py:44-45`).
fn json_loop(object: &serde_json::Map<String, serde_json::Value>) -> Result<bool, SettingsError> {
    match object.get("loop") {
        Some(serde_json::Value::Bool(value)) => Ok(*value),
        Some(_) => Err(SettingsError::LoopNotBool),
        None => Ok(false),
    }
}

/// Extracts `random_seed` with `42` default; rejects non-integers or out-of-range values (`motion.py:46-48`).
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

/// Settings parsing and validation errors.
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

/// Output of a single [`Motion::advance`] step.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Step {
    pub point: Point,
    pub speed_kmh: f64,
    pub done: bool,
}

/// Piecewise smoothstep lateral noise (`motion.py:52-67`). Segment durations draw from
/// `uniform(0.35, 0.9)` and targets from `uniform(-1, 1)` for C1 continuity at knots.
struct LateralNoise {
    rng: PyRandom,
    start: f64,
    end: f64,
    left: f64,
    right: f64,
}

impl LateralNoise {
    /// Seeds lateral noise from `"lateral:{seed}"` (`motion.py:53-57`).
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

    /// Evaluates lateral noise at normalized time (`motion.py:59-67`).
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

/// Deterministic route kinematics engine (`motion.py:70-107`); phase and lateral drift depend solely on `random_seed`.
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
    /// Initializes motion state with `phase = PyRandom(seed).random() * TAU` and lateral seed `"lateral:{seed}"`.
    #[must_use]
    pub fn new(points: &[Point], settings: &Settings) -> Self {
        let points = points.to_vec();
        let lengths: Vec<f64> = points
            .windows(2)
            .map(|pair| distance_meters(pair[0], pair[1]))
            .collect();
        let total: f64 = lengths.iter().sum();
        // INVARIANT: validate() restricts random_seed to 0..=2^31-1, so the cast is lossless.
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

    /// Restores motion from persisted progress, advancing phase and lateral noise to `elapsed`
    /// so restarts resume continuously instead of resetting to the route origin.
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

    /// Advances simulation by `dt` seconds and returns the next position.
    /// Callers clamp `dt` to `min(pending, 2 * interval)` (`playback.py:243-244`).
    pub fn advance(&mut self, dt: f64, settings: &Settings) -> Step {
        self.elapsed += dt;
        self.lateral_time += dt / settings.variation_period;
        let wave = (self.elapsed * TAU / settings.variation_period + self.phase).sin();
        let speed = settings.speed_kmh * (1.0 + settings.speed_variation_pct / 100.0 * wave);
        self.distance += speed / 3.6 * dt;
        let done = self.distance >= self.total && !settings.loop_;
        if settings.loop_ {
            // Python int() truncates toward zero; equivalent to floor here since distance >= 0 (speed > 0, dt >= 0).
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

    /// Total route length in meters.
    #[must_use]
    pub fn total(&self) -> f64 {
        self.total
    }

    /// Traveled distance in meters (wrapped within the current lap when looping).
    #[must_use]
    pub fn distance(&self) -> f64 {
        self.distance
    }

    /// Simulated elapsed time in seconds.
    #[must_use]
    pub fn elapsed(&self) -> f64 {
        self.elapsed
    }

    /// Completed lap count in loop mode.
    #[must_use]
    pub fn laps(&self) -> u64 {
        self.laps
    }
}

/// Re-exported GPX parser and error type from [`gpx`].
pub use gpx::{GpxError, parse_gpx};

#[cfg(test)]
mod tests;
