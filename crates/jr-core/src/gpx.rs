//! GPX parser matching `reference/mockrunning/src/ios_location_controller/web.py:18-29`.

use crate::{Point, route_points};

/// GPX parsing errors; Display strings match the reference implementation verbatim.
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

/// Maximum GPX input length in Unicode scalar values (mirrors `web.py:19` `len(text) > 2_000_000`, not UTF-8 bytes).
const MAX_GPX_CHARS: usize = 2_000_000;

/// Parses a GPX document into validated route points.
///
/// Matches `web.py:18-29`: rejects inputs exceeding 2,000,000 Unicode scalar values;
/// rejects `<!DOCTYPE` / `<!ENTITY` via case-insensitive substring match (without full
/// XML prolog validation); prefers `<trkpt>` and falls back to `<rtept>`; ignores XML
/// namespaces (`tag.split('}')[-1]`); reads only `lat`/`lon` attributes (ignoring `<time>`);
/// and validates the extracted track through [`route_points`].
///
/// # Errors
/// Returns [`GpxError`] on size, entity, XML, or route validation failure.
pub fn parse_gpx(text: &str) -> Result<Vec<Point>, GpxError> {
    // Python len(text) counts Unicode code points, not UTF-8 bytes.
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
        // Namespace-agnostic local name, equivalent to Python `tag.split('}')[-1]`.
        let tag = node.tag_name().name();
        let target = match tag {
            "trkpt" => &mut track,
            "rtept" => &mut route,
            _ => continue,
        };
        target.push(point_of(node, tag)?);
    }
    // Prefer <trkpt>, fall back to <rtept>; empty tracks are rejected by route_points (web.py:24-28).
    let points = if track.is_empty() { route } else { track };
    let points = route_points(&points)?;
    Ok(points)
}

/// Extracts `lat`/`lon` attributes from a `trkpt`/`rtept` element with Python `float()` semantics.
fn point_of(node: roxmltree::Node<'_, '_>, tag: &str) -> Result<Point, GpxError> {
    let latitude = coordinate(node, tag, "lat")?;
    let longitude = coordinate(node, tag, "lon")?;
    Ok(Point::new(latitude, longitude))
}

/// Parses a single coordinate attribute; missing attributes map to `GpxError::Xml` (matching Python `KeyError`).
fn coordinate(node: roxmltree::Node<'_, '_>, tag: &str, attribute: &str) -> Result<f64, GpxError> {
    let Some(raw) = node.attribute(attribute) else {
        return Err(GpxError::Xml(format!(
            "{tag} is missing a {attribute} attribute"
        )));
    };
    // Python float() strips leading/trailing whitespace; error text mirrors ValueError repr.
    raw.trim()
        .parse::<f64>()
        .map_err(|_| GpxError::Xml(format!("could not convert string to float: '{raw}'")))
}
