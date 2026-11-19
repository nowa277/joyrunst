//! GPX 解析 — 对照 `reference/mockrunning/src/ios_location_controller/web.py:18-29`。

use crate::{route_points, Point};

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
    todo!()
}
