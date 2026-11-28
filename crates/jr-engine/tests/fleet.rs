//! Multi-device `Fleet` ownership and watchdog recovery tests using `MockSpawner`.

use std::{path::PathBuf, sync::Arc, time::Duration};

use jr_core::{Point, Settings};
use jr_engine::{
    AndroidOptions, ChannelMode, Command, Fleet, Target, WatchdogPolicy, mock::MockSpawner,
};

fn point(lat: f64, lng: f64) -> Point {
    Point::new(lat, lng)
}

fn campus_route() -> Vec<Point> {
    vec![
        point(22.93, 113.858),
        point(22.9309, 113.858),
        point(22.9309, 113.8589),
    ]
}

fn fast_settings() -> Settings {
    Settings {
        speed_kmh: 300.0,
        interval: 0.1,
        speed_variation_pct: 0.0,
        lateral_variation_m: 0.0,
        variation_period: 10.0,
        loop_: false,
        random_seed: 1,
    }
}

fn fleet_with_dir(name: &str, watchdog_retries: u32) -> (Arc<Fleet>, jr_engine::mock::MockProbe) {
    let dir = std::env::temp_dir().join(format!("jr-fleet-{name}-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let spawner = Arc::new(MockSpawner::new(ChannelMode::Settings));
    let probe = spawner.probe();
    let adb = Arc::new(jr_adb::Adb::from_path(PathBuf::from("/nonexistent")));
    let fleet = Fleet::new(
        spawner,
        adb,
        Some(dir),
        WatchdogPolicy {
            retries: watchdog_retries,
        },
    );
    (fleet, probe)
}

async fn route_and_settings(handle: &jr_engine::Handle) {
    handle
        .call(|r| Command::Route {
            points: campus_route(),
            name: "F".into(),
            reply: r,
        })
        .await
        .expect("route");
    handle
        .call(|r| Command::Settings {
            settings: fast_settings(),
            reply: r,
        })
        .await
        .expect("settings");
}

#[tokio::test]
async fn duplicate_session_is_structurally_rejected() {
    let (fleet, _probe) = fleet_with_dir("dup", 0);
    let t = Target::Udid("dev-a".into());
    fleet
        .connect(t.clone(), AndroidOptions::default())
        .await
        .expect("first connect");
    // Structural single-owner guarantee: a second session for the same target is rejected.
    let err = match fleet.connect(t.clone(), AndroidOptions::default()).await {
        Err(e) => e,
        Ok(_) => panic!("duplicate session must be rejected"),
    };
    assert!(err.to_string().contains("already has an active session"));
    assert_eq!(fleet.sessions().len(), 1);
}

#[tokio::test]
async fn two_devices_run_in_parallel() {
    let (fleet, _probe) = fleet_with_dir("parallel", 0);
    let (k1, h1) = fleet
        .connect(Target::Udid("dev-a".into()), AndroidOptions::default())
        .await
        .expect("connect a");
    let (k2, h2) = fleet
        .connect(Target::Udid("dev-b".into()), AndroidOptions::default())
        .await
        .expect("connect b");
    assert_ne!(k1, k2);
    route_and_settings(&h1).await;
    route_and_settings(&h2).await;
    h1.call(|r| Command::Start { reply: r })
        .await
        .expect("start a");
    // Second device runs in an independent session concurrently.
    h2.call(|r| Command::Start { reply: r })
        .await
        .expect("start b");
    let sessions = fleet.sessions();
    assert_eq!(sessions.len(), 2);
    assert!(
        sessions
            .iter()
            .all(|s| s.status.state == jr_engine::State::Playing)
    );
    // Active session tracks the most recently connected key.
    assert_eq!(fleet.active_key().as_deref(), Some(k2.as_str()));
}

#[tokio::test]
async fn disconnect_is_idempotent_and_removes_session() {
    let (fleet, _probe) = fleet_with_dir("disc", 0);
    let (k, _h) = fleet
        .connect(Target::Udid("dev-a".into()), AndroidOptions::default())
        .await
        .expect("connect");
    fleet.disconnect(&k).await.expect("disconnect");
    assert!(fleet.sessions().is_empty());
    assert_eq!(fleet.active_key(), None, "活动 key 已清");
    // Disconnect is idempotent.
    fleet.disconnect(&k).await.expect("disconnect again");
}

#[tokio::test]
async fn playing_device_blocks_prepare() {
    let (fleet, _probe) = fleet_with_dir("prepare", 0);
    let (_k, h) = fleet
        .connect(Target::Udid("dev-a".into()), AndroidOptions::default())
        .await
        .expect("connect");
    route_and_settings(&h).await;
    h.call(|r| Command::Start { reply: r })
        .await
        .expect("start");
    // Playing devices must reject prepare operations that would clear `jrgps_feed`.
    let conflict = fleet.playing_conflict("dev-a").expect("playing conflict");
    assert!(conflict.contains("预置会清 jrgps_feed"));
    // Stopping playback clears the conflict.
    h.call(|r| Command::Stop { reply: r }).await.expect("stop");
    assert!(fleet.playing_conflict("dev-a").is_none());
}

#[tokio::test]
async fn watchdog_auto_recovers_injection_after_failure() {
    let (fleet, probe) = fleet_with_dir("watchdog", 3);
    let (_k, h) = fleet
        .connect(Target::Udid("dev-a".into()), AndroidOptions::default())
        .await
        .expect("connect");
    route_and_settings(&h).await;
    h.call(|r| Command::Start { reply: r })
        .await
        .expect("start");
    assert_eq!(h.status().state, jr_engine::State::Playing);

    // Inject fault -> tick transitions to Error -> watchdog reconnects within retry budget;
    // clearing the fault before retry finishes should restore Playing state.
    probe.set_fail(true);
    let mut saw_error = false;
    for _ in 0..50 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        if h.status().state == jr_engine::State::Error {
            saw_error = true;
            break;
        }
    }
    assert!(saw_error, "注入故障应把会话推入 error");
    probe.set_fail(false); // Clear fault during the watchdog's 2 s backoff.
    let mut healed = false;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(200)).await;
        if h.status().state == jr_engine::State::Playing {
            healed = true;
            break;
        }
    }
    assert!(healed, "看门狗应自动重连并恢复播放");
}

#[tokio::test]
async fn fleet_persistence_and_recovery_candidates() {
    let name = "persist";
    let dir = std::env::temp_dir().join(format!("jr-fleet-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("dir");
    let make = || {
        let spawner = Arc::new(MockSpawner::new(ChannelMode::Settings));
        let adb = Arc::new(jr_adb::Adb::from_path(PathBuf::from("/nonexistent")));
        Fleet::new(
            spawner,
            adb,
            Some(dir.clone()),
            WatchdogPolicy { retries: 0 },
        )
    };
    let fleet = make();
    let (k, _h) = fleet
        .connect(Target::Udid("dev-a".into()), AndroidOptions::default())
        .await
        .expect("connect");
    fleet.set_guard(&k, true);
    // Ledger persisted: includes session entry and guard flag.
    let text = std::fs::read_to_string(dir.join("fleet.json")).expect("fleet.json");
    assert!(text.contains("dev-a"), "台账内容: {text}");
    assert!(text.contains("\"guard\": true"), "守卫标志: {text}");
    fleet.disconnect(&k).await.expect("disconnect");
    let text =
        std::fs::read_to_string(dir.join("fleet.json")).expect("fleet.json after disconnect");
    assert!(!text.contains("dev-a"), "断开后应清空: {text}");

    // Rebuilding Fleet exposes recovery candidates exactly once.
    let _ = fleet
        .connect(Target::Udid("dev-b".into()), AndroidOptions::default())
        .await
        .expect("connect b");
    drop(fleet); // Simulate process exit while retaining the ledger on disk.
    let fleet2 = make();
    let candidates = fleet2.take_recovery_candidates();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].key, "dev-b");
    assert!(fleet2.take_recovery_candidates().is_empty(), "候选只取一次");
    // Recovery reconnects using the persisted target.
    let (recovered, _h) = fleet2
        .connect(candidates[0].target.to_target(), AndroidOptions::default())
        .await
        .expect("recover connect");
    assert_eq!(recovered, "dev-b");
    let _ = std::fs::remove_dir_all(&dir);
}

#[tokio::test]
async fn saved_sessions_track_playing_state() {
    let (fleet, _probe) = fleet_with_dir("playing-state", 0);
    let (_k, h) = fleet
        .connect(Target::Udid("dev-a".into()), AndroidOptions::default())
        .await
        .expect("connect");
    route_and_settings(&h).await;
    assert!(
        !fleet.saved_sessions()[0].playing,
        "ready 态不应标记 playing"
    );
    h.call(|r| Command::Start { reply: r })
        .await
        .expect("start");
    assert!(
        fleet.saved_sessions()[0].playing,
        "playing 态需进入台账 (崩溃恢复续跑依据)"
    );
    h.call(|r| Command::Stop { reply: r }).await.expect("stop");
    assert!(!fleet.saved_sessions()[0].playing, "stop 后清除 playing");
}
