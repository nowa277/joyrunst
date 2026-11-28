//! jr-guard — Face-verification dialog guard (mirrors `reference/scripts/face_watch.py`).
//!
//! Every `interval`: runs `uiautomator dump /sdcard/ui_face.xml`, reads it back via `cat`,
//! parses node bounds/text/content-desc centers, and if a verification dialog (`TXT_VERIFY`)
//! and confirm button (`DESC_CONFIRM`) are present, taps the **bottom-most** confirm button
//! (`face_watch.py:71-78`) then tails the device-side module log.
//! Sensor injection is out of scope here — this crate only dismisses dialogs.

use std::time::Duration;

use jr_adb::Adb;
use serde::Serialize;

/// Device-side module log path (`face_watch.py:15`).
pub const MODULE_LOG: &str = "/sdcard/Android/data/com.joyrunworld.app/files/jrpatch.log";
/// Dialog matching strings (`face_watch.py:16-17`).
pub const TXT_VERIFY: &str = "本人验证";
pub const DESC_CONFIRM: &str = "确定";
/// `uiautomator dump` output path (`face_watch.py:49`).
pub const UI_DUMP: &str = "/sdcard/ui_face.xml";

/// Guard runtime snapshot for GUI display.
#[derive(Debug, Clone, Default, Serialize)]
pub struct GuardReport {
    pub running: bool,
    /// Cumulative confirm taps issued.
    pub taps: u64,
    /// Unix timestamp (seconds) of the last dialog hit, if any.
    pub last_hit_ts: Option<i64>,
    /// Tail of the module log read back after the last hit.
    pub last_log_tail: Option<String>,
}

/// Handle to a running guard task (stop signaling + status queries).
#[derive(Clone)]
pub struct GuardHandle {
    stop: tokio::sync::watch::Sender<bool>,
    report: tokio::sync::watch::Receiver<GuardReport>,
}

impl GuardHandle {
    /// Requests graceful shutdown (takes effect asynchronously once the current poll finishes).
    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }

    /// Returns the latest status snapshot.
    #[must_use]
    pub fn report(&self) -> GuardReport {
        self.report.borrow().clone()
    }

    /// Subscribes to status snapshot updates (for GUI push).
    #[must_use]
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<GuardReport> {
        self.report.clone()
    }
}

/// Spawns the guard polling loop (`face_watch.py` main loop).
///
/// # Panics
/// Must be called within a Tokio runtime context.
#[must_use]
pub fn spawn(adb: std::sync::Arc<Adb>, serial: String, interval: Duration) -> GuardHandle {
    let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
    let (report_tx, report_rx) = tokio::sync::watch::channel(GuardReport::default());
    // Set running=true before spawning so any immediate report() observes the active state.
    report_tx.send_modify(|report| report.running = true);
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut taps: u64 = 0;
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() { break; }
                }
                _ = ticker.tick() => {}
            }
            // Single poll cycle: dump -> parse -> tap on match + read log tail -> update report.
            // Errors are silently skipped so the loop never aborts (matches face_watch.py fault tolerance).
            if adb
                .shell_checked(&serial, &["uiautomator", "dump", UI_DUMP], SHELL_TIMEOUT)
                .await
                .is_err()
            {
                continue; // dump failed -> skip cycle (matches face_watch.py empty-text fallback)
            }
            let Ok(xml) = adb
                .shell_checked(&serial, &["cat", UI_DUMP], SHELL_TIMEOUT)
                .await
            else {
                continue; // cat failed -> skip cycle
            };
            let nodes = parse_nodes(&xml);
            if !has_verify_dialog(&nodes) {
                continue; // no verify dialog present (face_watch.py:110-112)
            }
            let Some((cx, cy)) = confirm_center(&nodes) else {
                continue; // dialog visible but no confirm button (face_watch.py:112)
            };
            let cx = cx.to_string();
            let cy = cy.to_string();
            // face_watch.py:116-117: tap counter increments regardless of adb exit status.
            let _ = adb
                .shell_checked(
                    &serial,
                    &["input", "tap", cx.as_str(), cy.as_str()],
                    SHELL_TIMEOUT,
                )
                .await;
            taps += 1;
            let tail = read_log_tail(&adb, &serial).await;
            let hit_ts = unix_now();
            report_tx.send_modify(|report| {
                report.taps = taps;
                report.last_hit_ts = Some(hit_ts);
                report.last_log_tail = Some(tail);
            });
        }
        report_tx.send_modify(|report| report.running = false);
    });
    GuardHandle {
        stop: stop_tx,
        report: report_rx,
    }
}

/// Parses `<node ...>` elements from uiautomator XML (`face_watch.py:53-68`).
/// Extracts `text`, `content-desc`, and `bounds` midpoint for each valid node.
/// Returns `(text, content_desc, (cx, cy))`.
#[must_use]
pub fn parse_nodes(xml: &str) -> Vec<(String, String, (i64, i64))> {
    const NODE_OPEN: &str = "<node";
    let mut nodes = Vec::new();
    let mut rest = xml;
    while let Some(pos) = rest.find(NODE_OPEN) {
        let after_open = &rest[pos + NODE_OPEN.len()..];
        // Tag spans up to the first '>' — matches face_watch.py:55 `<node[^>]*>`.
        let Some(tag_end) = after_open.find('>') else {
            rest = after_open; // unclosed tag — skip and keep scanning (re.finditer semantics)
            continue;
        };
        let tag = &after_open[..tag_end];
        if let Some((x1, y1, x2, y2)) = find_bounds(tag) {
            let text = find_attr(tag, "text").unwrap_or("");
            let desc = find_attr(tag, "content-desc").unwrap_or("");
            nodes.push((
                text.to_string(),
                desc.to_string(),
                ((x1 + x2) / 2, (y1 + y2) / 2),
            ));
        }
        rest = &after_open[tag_end..];
    }
    nodes
}

/// Returns `true` if any node's text or content-desc contains [`TXT_VERIFY`] (`face_watch.py:71-78`).
#[must_use]
pub fn has_verify_dialog(nodes: &[(String, String, (i64, i64))]) -> bool {
    nodes
        .iter()
        .any(|(text, desc, _)| text.contains(TXT_VERIFY) || desc.contains(TXT_VERIFY))
}

/// Returns the center `(cx, cy)` of the bottom-most (largest `y`) node whose
/// text or content-desc equals [`DESC_CONFIRM`] (`face_watch.py:74-77`).
#[must_use]
pub fn confirm_center(nodes: &[(String, String, (i64, i64))]) -> Option<(i64, i64)> {
    let mut picked: Option<(i64, i64)> = None;
    for (text, desc, center) in nodes {
        if text != DESC_CONFIRM && desc != DESC_CONFIRM {
            continue;
        }
        // face_watch.py:76 uses strict `>`: on equal `cy`, keep the first match.
        if picked.is_none_or(|best| center.1 > best.1) {
            picked = Some(*center);
        }
    }
    picked
}

/// Per-command `adb shell` timeout (25s in `face_watch.py:36`).
const SHELL_TIMEOUT: Duration = Duration::from_secs(25);
/// Number of trailing non-empty log lines to keep (`face_watch.py:81` `tail_log`, default n=8).
const LOG_TAIL_LINES: usize = 8;
/// Placeholder returned when the module log is unreadable (`face_watch.py:84`).
const NO_LOG: &str = "(无日志)";

/// Reads the last [`LOG_TAIL_LINES`] non-empty lines of [`MODULE_LOG`] (`face_watch.py:81-86`).
/// Returns [`NO_LOG`] on `cat` failure, empty output, or missing file.
async fn read_log_tail(adb: &Adb, serial: &str) -> String {
    match adb
        .shell_checked(serial, &["cat", MODULE_LOG], SHELL_TIMEOUT)
        .await
    {
        Ok(text) if !text.is_empty() && !text.contains("No such file") => {
            let lines: Vec<&str> = text
                .lines()
                .filter(|line| !line.trim().is_empty())
                .collect();
            let start = lines.len().saturating_sub(LOG_TAIL_LINES);
            lines[start..].join("\n")
        }
        _ => NO_LOG.to_string(),
    }
}

/// Current Unix timestamp in seconds; returns `0` if the system clock precedes the epoch.
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// Extracts the first `name="value"` attribute in `tag` (`face_watch.py:57-58`
/// `re.search(r'name="([^"]*)"', tag)`): scans occurrences in order, picks the first
/// with a closing quote, and preserves raw bytes without XML entity unescaping.
fn find_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!("{name}=\"");
    for (pos, _) in tag.match_indices(needle.as_str()) {
        let rest = &tag[pos + needle.len()..];
        if let Some(end) = rest.find('"') {
            return Some(&rest[..end]);
        }
    }
    None
}

/// Extracts the first well-formed `bounds="[x1,y1][x2,y2]"` in `tag` (`face_watch.py:59`
/// `re.search` semantics): scans candidates in order and takes the first strict match.
fn find_bounds(tag: &str) -> Option<(i64, i64, i64, i64)> {
    const BOUNDS_OPEN: &str = "bounds=\"";
    for (pos, _) in tag.match_indices(BOUNDS_OPEN) {
        if let Some(bounds) = parse_bounds(&tag[pos + BOUNDS_OPEN.len()..]) {
            return Some(bounds);
        }
    }
    None
}

/// Strictly matches `[d,d][d,d]"` (`\[(\d+),(\d+)\]\[(\d+),(\d+)\]"`).
/// Any missing delimiter or non-ASCII digit rejects the candidate (node is dropped).
fn parse_bounds(rest: &str) -> Option<(i64, i64, i64, i64)> {
    let rest = rest.strip_prefix('[')?;
    let (x1, rest) = take_digits(rest)?;
    let rest = rest.strip_prefix(',')?;
    let (y1, rest) = take_digits(rest)?;
    let rest = rest.strip_prefix(']')?.strip_prefix('[')?;
    let (x2, rest) = take_digits(rest)?;
    let rest = rest.strip_prefix(',')?;
    let (y2, rest) = take_digits(rest)?;
    let rest = rest.strip_prefix(']')?;
    rest.starts_with('"').then_some((x1, y1, x2, y2))
}

/// Parses leading ASCII digits into `i64` and returns `(value, remainder)`; rejects empty or overflowing runs.
fn take_digits(segment: &str) -> Option<(i64, &str)> {
    let end = segment
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(segment.len());
    if end == 0 {
        return None;
    }
    let value = segment[..end].parse::<i64>().ok()?;
    Some((value, &segment[end..]))
}

#[cfg(test)]
mod tests;
