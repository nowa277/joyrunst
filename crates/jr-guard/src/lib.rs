//! jr-guard — 人脸验证弹窗守卫 (对照 `reference/scripts/face_watch.py`)。
//!
//! 每 interval 秒: `uiautomator dump /sdcard/ui_face.xml` → cat 回读 → 解析节点
//! (text/content-desc/bounds 中心) → 出现「本人验证」且可见「确定」→ tap **最下方**
//! 的确定按钮 (face_watch.py:71-78) → 回读模块日志尾部。
//! 真实传感器/注入不归本模块 — 只做弹窗应答。

use std::time::Duration;

use jr_adb::Adb;
use serde::Serialize;

/// 模块日志路径 (设备侧) — face_watch.py:15。
pub const MODULE_LOG: &str = "/sdcard/Android/data/com.joyrunworld.app/files/jrpatch.log";
/// 弹窗判定文案 — face_watch.py:16-17。
pub const TXT_VERIFY: &str = "本人验证";
pub const DESC_CONFIRM: &str = "确定";
/// uiautomator dump 输出路径 (face_watch.py:49)。
pub const UI_DUMP: &str = "/sdcard/ui_face.xml";

/// 守卫运行快照 — GUI 展示用。
#[derive(Debug, Clone, Default, Serialize)]
pub struct GuardReport {
    pub running: bool,
    /// 累计点击次数。
    pub taps: u64,
    /// 最近一次命中弹窗的 Unix 时间戳 (无则 None)。
    pub last_hit_ts: Option<i64>,
    /// 最近一次模块日志尾部 (命中后回读)。
    pub last_log_tail: Option<String>,
}

/// 守卫句柄 — 停止 + 状态查询。
#[derive(Clone)]
pub struct GuardHandle {
    stop: tokio::sync::watch::Sender<bool>,
    report: tokio::sync::watch::Receiver<GuardReport>,
}

impl GuardHandle {
    /// 请求停止 (异步生效, 当轮 dump 完成后退出)。
    pub fn stop(&self) {
        let _ = self.stop.send(true);
    }

    /// 当前快照。
    #[must_use]
    pub fn report(&self) -> GuardReport {
        self.report.borrow().clone()
    }

    /// 订阅快照变化 (GUI 推送用)。
    #[must_use]
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<GuardReport> {
        self.report.clone()
    }
}

/// 启动守卫任务 (face_watch.py 主循环)。
///
/// # Panics
/// 必须在 tokio runtime 上下文中调用。
#[must_use]
pub fn spawn(adb: std::sync::Arc<Adb>, serial: String, interval: Duration) -> GuardHandle {
    let (stop_tx, mut stop_rx) = tokio::sync::watch::channel(false);
    let (report_tx, report_rx) = tokio::sync::watch::channel(GuardReport::default());
    // running=true 先于任务启动置位 — spawn 返回后任何 report() 均可见运行态。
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
            // 单轮: dump → parse → 命中则 tap + 回读日志; 更新 report。
            // (实现者: 错误静默计数, 不打断循环 — 与 face_watch.py 的容错一致)
            if adb
                .shell_checked(&serial, &["uiautomator", "dump", UI_DUMP], SHELL_TIMEOUT)
                .await
                .is_err()
            {
                continue; // dump 失败 → 本轮跳过 (face_watch.py 容错: 空文本 → 空节点集)
            }
            let Ok(xml) = adb
                .shell_checked(&serial, &["cat", UI_DUMP], SHELL_TIMEOUT)
                .await
            else {
                continue; // cat 失败 → 本轮跳过
            };
            let nodes = parse_nodes(&xml);
            if !has_verify_dialog(&nodes) {
                continue; // 无「本人验证」弹窗 — face_watch.py:110-112
            }
            let Some((cx, cy)) = confirm_center(&nodes) else {
                continue; // 有弹窗但无「确定」 — face_watch.py:112 同条件
            };
            let cx = cx.to_string();
            let cy = cy.to_string();
            // face_watch.py:116-117: 点击计数不计 adb 层成败。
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

/// 解析 uiautomator XML 的一行式节点集合 — face_watch.py:53-68:
/// 每个 `<node ...>` 提取 text/content-desc 与 bounds 四元组, 中心点 = 中点。
/// 返回 (text, desc, (cx, cy))。
#[must_use]
pub fn parse_nodes(xml: &str) -> Vec<(String, String, (i64, i64))> {
    const NODE_OPEN: &str = "<node";
    let mut nodes = Vec::new();
    let mut rest = xml;
    while let Some(pos) = rest.find(NODE_OPEN) {
        let after_open = &rest[pos + NODE_OPEN.len()..];
        // 标签体截至首个 '>' — 对应 face_watch.py:55 的 `<node[^>]*>`。
        let Some(tag_end) = after_open.find('>') else {
            rest = after_open; // 未闭合标签 — 跳过, 继续向后找 (re.finditer 语义)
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

/// 弹窗判定 — face_watch.py:71-78: 任一节点 text/desc 含「本人验证」→ true。
#[must_use]
pub fn has_verify_dialog(nodes: &[(String, String, (i64, i64))]) -> bool {
    nodes
        .iter()
        .any(|(text, desc, _)| text.contains(TXT_VERIFY) || desc.contains(TXT_VERIFY))
}

/// 「确定」按钮中心坐标 — face_watch.py:74-77: text/desc 为「确定」的节点中
/// 取 **y 最大** (最下方) 者。
#[must_use]
pub fn confirm_center(nodes: &[(String, String, (i64, i64))]) -> Option<(i64, i64)> {
    let mut picked: Option<(i64, i64)> = None;
    for (text, desc, center) in nodes {
        if text != DESC_CONFIRM && desc != DESC_CONFIRM {
            continue;
        }
        // face_watch.py:76 严格大于 — 同 cy 时保留先出现者。
        if picked.is_none_or(|best| center.1 > best.1) {
            picked = Some(*center);
        }
    }
    picked
}

/// 单次 adb shell 子命令超时 — face_watch.py:36 的 25s。
const SHELL_TIMEOUT: Duration = Duration::from_secs(25);
/// 日志尾部保留行数 — face_watch.py:81 `tail_log` 默认 n=8。
const LOG_TAIL_LINES: usize = 8;
/// 日志不可读时的占位文案 — face_watch.py:84。
const NO_LOG: &str = "(无日志)";

/// 回读模块日志末 [`LOG_TAIL_LINES`] 行 — face_watch.py:81-86 `tail_log`:
/// cat 失败 / 空输出 / 缺失文件 → [`NO_LOG`], 空行过滤后取末段。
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

/// 当前 Unix 秒 — 时钟早于纪元等异常记 0。
fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs() as i64)
        .unwrap_or(0)
}

/// 标签内首个 `name="value"` 的 value — face_watch.py:57-58 的
/// `re.search(r'name="([^"]*)"', tag)`: 逐出现位置扫描, 取首个带闭合引号者;
/// 值保持字节原样 (不反转义 XML 实体)。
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

/// 标签内首个 `bounds="[x1,y1][x2,y2]"` — face_watch.py:59 的 re.search 语义:
/// 逐出现位置做严格格式匹配, 首个完整匹配生效。
fn find_bounds(tag: &str) -> Option<(i64, i64, i64, i64)> {
    const BOUNDS_OPEN: &str = "bounds=\"";
    for (pos, _) in tag.match_indices(BOUNDS_OPEN) {
        if let Some(bounds) = parse_bounds(&tag[pos + BOUNDS_OPEN.len()..]) {
            return Some(bounds);
        }
    }
    None
}

/// 严格匹配 `[d,d][d,d]"` — 对应 `\[(\d+),(\d+)\]\[(\d+),(\d+)\]"`,
/// 缺一处或夹带非 ASCII 数字即不匹配 (该节点被丢弃)。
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

/// 取前导 ASCII 数字段并返回其值与剩余部分; 空段或超出 i64 视为不匹配。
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
