//! RS 兼容 DTO — `docs/background/protocol.md` §1.1 的 JSON 形态
//! (字段序与 playback.py:83-94 一致)。

use jr_adb::{DeviceInfo, DeviceState};
use jr_core::{Point, Settings};
use jr_engine::{Diagnostics, Status};
use serde::Serialize;

/// `/api/status` 响应 (playback.py:83-94)。
#[derive(Debug, Serialize)]
pub(crate) struct StatusDto {
    state: &'static str,
    connected: bool,
    udid: Option<String>,
    platform: &'static str,
    diagnostics: Option<Diagnostics>,
    devices: Vec<DeviceDto>,
    discovery_error: Option<String>,
    error: Option<String>,
    route: RouteDto,
    /// Android 恒 null (android.py:249-250)。
    real_current: Option<()>,
    /// Android 恒 null (android.py:249-250)。
    wda_error: Option<()>,
    settings: Settings,
    current: Option<Coord>,
    speed_kmh: f64,
    distance_m: f64,
    elapsed_s: f64,
    total_m: f64,
    laps: u64,
}

impl StatusDto {
    pub(crate) fn new(status: Status) -> Self {
        Self {
            state: status.state.as_str(),
            connected: status.connected,
            udid: status.udid,
            platform: status.platform,
            diagnostics: status.diagnostics,
            devices: status
                .devices
                .iter()
                .filter(|device| device.state != DeviceState::Missing)
                .map(DeviceDto::new)
                .collect(),
            discovery_error: status.discovery_error,
            error: status.error,
            route: RouteDto::new(status.route.name, status.route.points),
            real_current: None,
            wda_error: None,
            settings: status.settings,
            current: status.current.map(Coord::new),
            speed_kmh: status.speed_kmh,
            distance_m: status.distance_m,
            elapsed_s: status.elapsed_s,
            total_m: status.total_m,
            laps: status.laps,
        }
    }
}

/// 坐标 — RS JSON 键 `lat`/`lng` (非 [`Point`] 的 latitude/longitude 字段名)。
#[derive(Debug, Serialize)]
struct Coord {
    lat: f64,
    lng: f64,
}

impl Coord {
    fn new(point: Point) -> Self {
        Self {
            lat: point.latitude,
            lng: point.longitude,
        }
    }
}

/// 路线段 (playback.py:88)。
#[derive(Debug, Serialize)]
struct RouteDto {
    name: String,
    points: Vec<Coord>,
}

impl RouteDto {
    fn new(name: String, points: Vec<Point>) -> Self {
        Self {
            name,
            points: points.into_iter().map(Coord::new).collect(),
        }
    }
}

/// 发现列表单设备 (playback.py:258-275); `Missing` 状态已被上游过滤。
#[derive(Debug, Serialize)]
pub(crate) struct DeviceDto {
    udid: String,
    platform: &'static str,
    #[serde(rename = "type")]
    kind: String,
    /// 物理序列号 (`get-serialno`; 供前端把 IP/mDNS 条目合并成同一设备)。
    #[serde(skip_serializing_if = "Option::is_none")]
    serial: Option<String>,
}

impl DeviceDto {
    /// RS `devices` 单项映射 (fleet `discovered` 复用同一形态)。
    pub(crate) fn new(info: &DeviceInfo) -> Self {
        Self {
            udid: info.serial.clone(),
            platform: "android",
            kind: format!("ADB / {}", device_state_str(info.state)),
            serial: None,
        }
    }

    /// 附加已解析的物理序列号 (discovery 缓存命中时)。
    pub(crate) fn with_serial(mut self, serial: Option<String>) -> Self {
        self.serial = serial;
        self
    }
}

/// [`DeviceState`] → RS 文本 (webui adbtools.py 状态词)。
fn device_state_str(state: DeviceState) -> &'static str {
    match state {
        DeviceState::Device => "device",
        DeviceState::Offline => "offline",
        DeviceState::Unauthorized => "unauthorized",
        DeviceState::Missing => "missing",
    }
}

/// `/api/import` 响应 (web.py:92-93)。
#[derive(Debug, Serialize)]
pub(crate) struct ImportDto {
    points: Vec<Coord>,
    name: String,
}

impl ImportDto {
    pub(crate) fn new(points: Vec<Point>, name: String) -> Self {
        Self {
            points: points.into_iter().map(Coord::new).collect(),
            name,
        }
    }
}
