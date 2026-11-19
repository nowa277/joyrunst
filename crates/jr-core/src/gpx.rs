//! GPX 解析 — 对照 `reference/mockrunning/src/ios_location_controller/web.py:18-29`。

use crate::{Point, route_points};

/// GPX 解析错误 — 文本与 RS 对齐。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum GpxError {
    #[error("GPX exceeds 2 MB")]
    TooLarge,
    #[error("XML entities are not supported")]
    EntityRejected,
    #[error("Invalid GPX: {0}")]
    Xml(String),
    #[error("GPX contains no track points")]
    NoPoints,
    #[error(transparent)]
    Route(#[from] crate::RouteError),
}

/// GPX 长度上限 — web.py:19 `len(text) > 2_000_000` (Unicode 字符数, 非 UTF-8 字节数)。
const MAX_GPX_CHARS: usize = 2_000_000;

/// 解析 GPX 文本。
///
/// 规则 (web.py:18-29): 长度 ≤ 2,000,000 字符; 大小写不敏感拒绝 `<!DOCTYPE` / `<!ENTITY`
/// (子串判断, 不做完整 XML 前置检查); `<trkpt>` 优先, 无则 `<rtept>`;
/// 命名空间无关 (`tag.split('}').last()`); 只取 lat/lon 属性, 忽略 `<time>`;
/// 提取结果经 [`route_points`] 校验。
///
/// # Errors
/// 见 [`GpxError`]。
pub fn parse_gpx(text: &str) -> Result<Vec<Point>, GpxError> {
    // Python len(text) 按 Unicode 码点计数, 与 UTF-8 字节数不同。
    if text.chars().count() > MAX_GPX_CHARS {
        return Err(GpxError::TooLarge);
    }
    let upper = text.to_uppercase();
    if upper.contains("<!DOCTYPE") || upper.contains("<!ENTITY") {
        return Err(GpxError::EntityRejected);
    }
    let document =
        roxmltree::Document::parse(text).map_err(|error| GpxError::Xml(error.to_string()))?;
    let mut track = Vec::new();
    let mut route = Vec::new();
    for node in document.root().descendants() {
        if !node.is_element() {
            continue;
        }
        // 命名空间无关: tag_name().name() 即 `tag.split('}')[-1]`。
        let tag = node.tag_name().name();
        let target = match tag {
            "trkpt" => &mut track,
            "rtept" => &mut route,
            _ => continue,
        };
        target.push(point_of(node, tag)?);
    }
    // trkpt 优先, 无则 rtept 兜底; 两者皆空交给 route_points 报错 (web.py:24-28)。
    let points = if track.is_empty() { route } else { track };
    let points = route_points(&points)?;
    Ok(points)
}

/// 提取一个 trkpt/rtept 的 lat/lon 属性并按 Python `float()` 语义转换。
fn point_of(node: roxmltree::Node<'_, '_>, tag: &str) -> Result<Point, GpxError> {
    let latitude = coordinate(node, tag, "lat")?;
    let longitude = coordinate(node, tag, "lon")?;
    Ok(Point::new(latitude, longitude))
}

/// 读取单个坐标属性; 缺失属性按 Python `KeyError` 语义报 `Xml` 错。
fn coordinate(node: roxmltree::Node<'_, '_>, tag: &str, attribute: &str) -> Result<f64, GpxError> {
    let Some(raw) = node.attribute(attribute) else {
        return Err(GpxError::Xml(format!(
            "{tag} is missing a {attribute} attribute"
        )));
    };
    // Python float() 剥离首尾空白; 错误文本镜像 `float(str)` 的 ValueError (单引号 repr)。
    raw.trim()
        .parse::<f64>()
        .map_err(|_| GpxError::Xml(format!("could not convert string to float: '{raw}'")))
}
