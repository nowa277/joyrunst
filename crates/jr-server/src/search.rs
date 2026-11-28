//! Place search — Nominatim geocoding proxy (`POST /api/search`, RS `web.py:94-105`).
//!
//! Contract: expects `{"query": "..."}` (1..=200 chars after trimming, else 400);
//! maps upstream hits to `{"results":[{"name","lat","lng"}]}` with `name` truncated
//! to 300 chars and at most 5 entries (`limit=5`). Used solely for map panning and
//! point positioning without mutating the active route.

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::guard::ApiError;

/// Default Nominatim base URL (`web.py:99`); overridable via [`crate::AppState`] for tests.
pub(crate) const NOMINATIM_BASE: &str = "https://nominatim.openstreetmap.org";
/// Maximum trimmed query length in characters (`web.py:96`).
pub(crate) const MAX_QUERY_CHARS: usize = 200;
/// Maximum upstream response payload size (`web.py:102`).
pub(crate) const MAX_RESPONSE_BYTES: usize = 1_000_000;
/// Fixed User-Agent required by Nominatim usage policy (`web.py:100`).
pub(crate) const USER_AGENT: &str = "RouteStudio/2.0 local location test tool";
/// Upstream HTTP request timeout (`web.py:101`).
const TIMEOUT: Duration = Duration::from_secs(10);
/// Maximum result display-name length in characters (`web.py:103`).
const NAME_LIMIT: usize = 300;

/// Subset of Nominatim `jsonv2` result fields consumed by the RS contract.
#[derive(Debug, Deserialize)]
struct NominatimItem {
    #[serde(default)]
    display_name: String,
    lat: String,
    lon: String,
}

/// Validates `query` to be a string of 1..=200 chars after trimming.
///
/// Intentional divergence from Python RS (`str(data.get("query", ""))`): non-string
/// JSON types are rejected rather than coerced (documented in `protocol.md` §8).
pub(crate) fn validate_query(value: Option<&Value>) -> Result<String, ApiError> {
    let raw = match value {
        Some(Value::String(text)) => text.as_str(),
        _ => "",
    };
    let query = raw.trim();
    if query.is_empty() || query.chars().count() > MAX_QUERY_CHARS {
        return Err(ApiError::bad_request("请输入有效地点"));
    }
    Ok(query.to_owned())
}

/// Queries Nominatim and normalizes the response to `{"results":[{name,lat,lng}]}`.
pub(crate) async fn search(base: &str, query: &str) -> Result<Value, ApiError> {
    let client = reqwest::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(TIMEOUT)
        .build()
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    let response = client
        .get(format!("{}/search", base.trim_end_matches('/')))
        .query(&[
            ("q", query),
            ("format", "jsonv2"),
            ("limit", "5"),
            ("addressdetails", "1"),
        ])
        .send()
        .await
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    let status = response.status();
    if !status.is_success() {
        // Match Python urllib HTTPError format ("HTTP Error <code>: <reason>").
        let reason = status.canonical_reason().unwrap_or_default();
        return Err(ApiError::bad_request(format!(
            "HTTP Error {}: {reason}",
            status.as_u16()
        )));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|error| ApiError::bad_request(error.to_string()))?;
    // Cap payload at 1 MB; reject explicitly instead of failing mid-JSON on truncation.
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(ApiError::bad_request(
            "search response exceeds 1 MB".to_owned(),
        ));
    }
    let items: Vec<NominatimItem> =
        serde_json::from_slice(&bytes).map_err(|error| ApiError::bad_request(error.to_string()))?;
    let mut results = Vec::with_capacity(items.len());
    for item in items {
        // Mirror Python float(item["lat"]) / float(item["lon"]) -> 400 on non-numeric strings.
        let lat = item
            .lat
            .parse::<f64>()
            .map_err(|_| ApiError::bad_request("Invalid search result coordinates".to_owned()))?;
        let lng = item
            .lon
            .parse::<f64>()
            .map_err(|_| ApiError::bad_request("Invalid search result coordinates".to_owned()))?;
        let name: String = item.display_name.chars().take(NAME_LIMIT).collect();
        results.push(json!({ "name": name, "lat": lat, "lng": lng }));
    }
    Ok(json!({ "results": results }))
}
