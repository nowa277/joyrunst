//! jr-guard 测试 — 节点解析 / 弹窗判定 / 确定按钮选择 / 假 adb 整轮 (对照 face_watch.py)。

use super::*;

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 样例 uiautomator dump — text 节点 / desc 节点 / 双「确定」/ 无 bounds 节点俱全。
/// 期望解析结果:
///   node0 ("", "", (540, 1200)) — 根节点, 空文案;
///   node1 ("请完成本人验证以继续", "", (540, 940));
///   node2 ("", "取消", (320, 1560));
///   node3 ("", "确定", (760, 1560));
///   node4 ("确定", "", (200, 2050));
///   node5 无 bounds → 丢弃。
const SAMPLE_XML: &str = r#"<?xml version='1.0' encoding='UTF-8' standalone='yes' ?>
<hierarchy rotation="0">
  <node index="0" text="" class="android.widget.FrameLayout" content-desc="" bounds="[0,0][1080,2400]"/>
  <node index="1" text="请完成本人验证以继续" class="android.widget.TextView" content-desc="" bounds="[200,900][880,980]"/>
  <node index="2" text="" class="android.widget.Button" content-desc="取消" bounds="[120,1500][520,1620]"/>
  <node index="3" text="" class="android.widget.Button" content-desc="确定" bounds="[560,1500][960,1620]"/>
  <node index="4" text="确定" class="android.widget.Button" content-desc="" bounds="[100,2000][300,2100]"/>
  <node index="5" text="" class="android.view.View" content-desc=""/>
</hierarchy>
"#;

/// 假 adb 对 `cat jrpatch.log` 的固定回读 (两行非空日志)。
const FAKE_LOG_TAIL: &str =
    "2026-01-01 10:00:00 patch loaded\n2026-01-01 10:00:01 dialog dismissed";

#[test]
fn parse_nodes_extracts_text_desc_and_centers() {
    let nodes = parse_nodes(SAMPLE_XML);
    assert_eq!(nodes.len(), 5, "无 bounds 节点应被丢弃: {nodes:?}");
    assert_eq!(nodes[0], (String::new(), String::new(), (540, 1200)));
    assert_eq!(
        nodes[1],
        (
            "请完成本人验证以继续".to_string(),
            String::new(),
            (540, 940)
        )
    );
    assert_eq!(nodes[2], (String::new(), "取消".to_string(), (320, 1560)));
    assert_eq!(nodes[3], (String::new(), "确定".to_string(), (760, 1560)));
    assert_eq!(nodes[4], ("确定".to_string(), String::new(), (200, 2050)));
}

#[test]
fn parse_nodes_drops_nodes_without_bounds_and_empty_input() {
    assert!(
        parse_nodes("<node text=\"孤立\" content-desc=\"无框\"/>").is_empty(),
        "缺 bounds 的节点不应产出"
    );
    assert!(parse_nodes("").is_empty(), "空输入应得空节点集");
}

#[test]
fn has_verify_dialog_matches_text_or_desc_substring() {
    let node = |text: &str, desc: &str| vec![(text.to_string(), desc.to_string(), (0, 0))];
    assert!(
        has_verify_dialog(&node("请完成本人验证以继续", "")),
        "text 方向应命中"
    );
    assert!(
        has_verify_dialog(&node("", "本人验证提示")),
        "desc 方向应命中"
    );
    assert!(
        !has_verify_dialog(&node("健康跑步", "确定")),
        "无关文案不应命中"
    );
    assert!(!has_verify_dialog(&[]), "空节点集不应命中");
}

#[test]
fn confirm_center_picks_lowest_confirm_button() {
    let nodes = parse_nodes(SAMPLE_XML);
    assert_eq!(
        confirm_center(&nodes),
        Some((200, 2050)),
        "样例中最下方「确定」胜出"
    );

    let manual = vec![
        (String::new(), "确定".to_string(), (100, 500)),
        (String::new(), "取消".to_string(), (300, 900)),
        ("确定".to_string(), String::new(), (200, 900)),
    ];
    assert_eq!(confirm_center(&manual), Some((200, 900)), "y 最大者胜出");
}

#[test]
fn confirm_center_tie_keeps_first_and_none_when_absent() {
    // face_watch.py:76 严格大于: 同 cy 保留先出现者。
    let tie = vec![
        (String::new(), "确定".to_string(), (100, 800)),
        ("确定".to_string(), String::new(), (200, 800)),
    ];
    assert_eq!(confirm_center(&tie), Some((100, 800)), "同 cy 先出现者保留");
    assert_eq!(confirm_center(&[]), None, "无「确定」节点返回 None");
}

/// 假 adb 整轮 — 依赖可执行 shell 脚本 (unix)。
#[cfg(unix)]
mod fake_adb_round {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use super::*;

    /// 生成假 adb 可执行脚本。`stop_after_tap=true`: 首次 tap 后 dump 开始失败,
    /// 冻结后续轮次使 taps 恰为 1; `false`: dump 恒失败 (整轮跳过容错路径)。
    /// 返回 (脚本路径, tap 记录文件路径)。
    fn write_fake_adb(dir: &Path, stop_after_tap: bool) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;

        let xml_file = dir.join("ui_face.xml");
        std::fs::write(&xml_file, SAMPLE_XML).expect("写入样例 XML");
        let tap_file = dir.join("taps.txt");
        // 模板插值需要 Display — 路径以字符串形式进脚本 (tempdir 路径无引号)。
        let xml_path = xml_file.display().to_string();
        let tap_path = tap_file.display().to_string();
        let dump_branch = if stop_after_tap {
            format!("if [ -f '{tap_path}' ]; then\n      exit 1\n    fi")
        } else {
            "exit 1".to_string()
        };
        let fake_log = FAKE_LOG_TAIL;
        let script_path = dir.join("fake-adb.sh");
        let script = format!(
            r#"#!/bin/sh
case "$*" in
  *"uiautomator dump"*)
    {dump_branch}
    ;;
  *"cat /sdcard/ui_face.xml"*)
    cat '{xml_path}'
    ;;
  *"input tap"*)
    printf '%s\n' "$*" >> '{tap_path}'
    ;;
  *"jrpatch.log"*)
    printf '%s\n' '{fake_log}'
    ;;
  *)
    ;;
esac
"#
        );
        std::fs::write(&script_path, script).expect("写入假 adb 脚本");
        let mut perms = std::fs::metadata(&script_path)
            .expect("stat 假 adb 脚本")
            .permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script_path, perms).expect("chmod 假 adb 脚本");
        (script_path, tap_file)
    }

    /// watch 等待谓词成立, 超时 panic。borrow 不跨 await — 避免与守卫任务的
    /// send_modify 互锁。
    async fn wait_for(
        report_rx: &mut tokio::sync::watch::Receiver<GuardReport>,
        ready: impl Fn(&GuardReport) -> bool,
        what: &str,
    ) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if ready(&report_rx.borrow().clone()) {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(remaining > Duration::ZERO, "等待超时: {what}");
            tokio::time::timeout(remaining, report_rx.changed())
                .await
                .unwrap_or_else(|_| panic!("等待 watch 变化超时: {what}"))
                .unwrap_or_else(|_| panic!("report watch 意外关闭: {what}"));
        }
    }

    #[tokio::test]
    async fn spawn_taps_lowest_confirm_and_records_log_tail() {
        // ETXTBSY 防护: 假脚本创建与 spawn 全进程串行
        let _guard = TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().expect("创建临时目录");
        let (adb_script, tap_log) = write_fake_adb(dir.path(), true);

        let handle = spawn(
            Arc::new(Adb::from_path(adb_script)),
            "FAKE".to_string(),
            Duration::from_millis(50),
        );
        let mut report_rx = handle.subscribe();
        wait_for(&mut report_rx, |report| report.taps != 0, "首轮 tap").await;

        let report = handle.report();
        assert_eq!(report.taps, 1, "首轮应恰好点击一次: {report:?}");
        assert!(report.last_hit_ts.is_some(), "命中时间戳缺失: {report:?}");
        assert_eq!(
            report.last_log_tail.as_deref(),
            Some(FAKE_LOG_TAIL),
            "日志尾应为 cat MODULE_LOG 的非空行: {report:?}"
        );

        handle.stop();
        wait_for(&mut report_rx, |report| !report.running, "停止守卫").await;
        assert!(!handle.report().running, "退出后 running 应为 false");

        // 首条 tap 记录: 最下方「确定」中心 (bounds [100,2000][300,2100] → 200,2050)。
        let taps = std::fs::read_to_string(&tap_log).expect("读取 tap 记录");
        let first_tap = taps.lines().next().expect("tap 记录不应为空");
        assert_eq!(
            first_tap, "-s FAKE shell input tap 200 2050",
            "tap 坐标错误"
        );
    }

    #[tokio::test]
    async fn spawn_skips_round_when_dump_fails() {
        // ETXTBSY 防护: 假脚本创建与 spawn 全进程串行
        let _guard = TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().expect("创建临时目录");
        let (adb_script, _tap_log) = write_fake_adb(dir.path(), false);

        let handle = spawn(
            Arc::new(Adb::from_path(adb_script)),
            "FAKE".to_string(),
            Duration::from_millis(50),
        );
        // 跑过数轮后仍应零点击、无命中记录。
        tokio::time::sleep(Duration::from_millis(400)).await;
        let report = handle.report();
        assert_eq!(report.taps, 0, "dump 失败轮次不应点击: {report:?}");
        assert_eq!(report.last_hit_ts, None, "不应记录命中时间: {report:?}");
        assert_eq!(report.last_log_tail, None, "不应记录日志尾: {report:?}");
        handle.stop();
    }
}
