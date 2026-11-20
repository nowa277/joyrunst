//! 地点搜索 — RS `web.py:94-105` 的 Nominatim 代理 (`POST /api/search`)。
//!
//! 契约: 请求 `{"query": "..."}` (去空白后 1..=200 字符, 否则 400
//! `请输入有效地点`); 上游结果映射为 `{"results":[{"name","lat","lng"}]}`
//! (name 截断 300 字符, 与 Python 切片一致; 最多 5 条由上游 limit 保证)。
//! 前端只用于平移地图与 `position` 切定位, 不改路线 (RS 同款 UX)。

use std::time::Duration;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::guard::ApiError;

/// Nominatim 端点 — RS web.py:99 固定地址; 测试经 [`crate::AppState`] 覆盖。
pub(crate) const NOMINATIM_BASE: &str = "https://nominatim.openstreetmap.org";
/// 查询长度上限 — RS web.py:96 (`len(query) > 200`)。
pub(crate) const MAX_QUERY_CHARS: usize = 200;
/// 上游响应读取上限 — RS web.py:102 (`read(1_000_000)`)。
pub(crate) const MAX_RESPONSE_BYTES: usize = 1_000_000;
/// 固定 User-Agent — RS web.py:100 (Nominatim 使用条款要求可识别客户端)。
pub(crate) const USER_AGENT: &str = "RouteStudio/2.0 local location test tool";
/// 请求超时 — RS web.py:101 (`urlopen(..., timeout=10)`)。
const TIMEOUT: Duration = Duration::from_secs(10);
/// 结果名截断长度 — RS web.py:103 (`str(...)[:300]`)。
const NAME_LIMIT: usize = 300;

/// Nominatim 单条结果 — 只取 RS 用到的三个字段。
#[derive(Debug, Deserialize)]
struct NominatimItem {
    #[serde(default)]
    display_name: String,
    lat: String,
    lon: String,
}

/// 查询校验 — RS `str(data.get("query", "")).strip()` 后 1..=200 字符。
///
/// 与 RS 的偏差: Python `str()` 会把数字/布尔等转文本 (如 `123` → `"123"`),
/// 这里只接受字符串, 其它类型按无效地点拒绝 (记录于 protocol.md §8)。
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

/// 调 Nominatim 并映射为 RS 响应体 `{"results":[{name,lat,lng}]}`。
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
        // Python urlopen 抛 HTTPError("HTTP Error <code>: <reason>")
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
    // RS 只 read 1MB; 超出时 Python 会在截断的 JSON 上解析失败 — 这里显式报错。
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(ApiError::bad_request(
            "search response exceeds 1 MB".to_owned(),
        ));
    }
    let items: Vec<NominatimItem> =
        serde_json::from_slice(&bytes).map_err(|error| ApiError::bad_request(error.to_string()))?;
    let mut results = Vec::with_capacity(items.len());
    for item in items {
        // RS: float(item["lat"]) / float(item["lon"]) — 非数值是 ValueError → 400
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
