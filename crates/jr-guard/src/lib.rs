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
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = stop_rx.changed() => {
                    if *stop_rx.borrow() { break; }
                }
                _ = ticker.tick() => {}
            }
            // 单轮: dump → parse → 命中则 tap + 回读日志; 更新 report。
            // (实现者: 错误静默计数, 不打断循环 — 与 face_watch.py 的容错一致)
            todo!()
        }
    });
    GuardHandle { stop: stop_tx, report: report_rx }
}

/// 解析 uiautomator XML 的一行式节点集合 — face_watch.py:53-68:
/// 每个 `<node ...>` 提取 text/content-desc 与 bounds 四元组, 中心点 = 中点。
/// 返回 (text, desc, (cx, cy))。
#[must_use]
pub fn parse_nodes(xml: &str) -> Vec<(String, String, (i64, i64))> {
    todo!()
}

/// 弹窗判定 — face_watch.py:71-78: 任一节点 text/desc 含「本人验证」→ true。
#[must_use]
pub fn has_verify_dialog(nodes: &[(String, String, (i64, i64))]) -> bool {
    todo!()
}

/// 「确定」按钮中心坐标 — face_watch.py:74-77: text/desc 为「确定」的节点中
/// 取 **y 最大** (最下方) 者。
#[must_use]
pub fn confirm_center(nodes: &[(String, String, (i64, i64))]) -> Option<(i64, i64)> {
    todo!()
}

#[cfg(test)]
mod tests;
