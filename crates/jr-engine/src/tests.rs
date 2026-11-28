//! Device-free state-machine tests (`MockSpawner`) locking transition semantics and
//! `jrgps_feed` lifecycle invariants.

use std::{path::PathBuf, sync::Arc, time::Duration};

use jr_core::{Point, Settings};
use tokio::time::sleep;

use crate::{
    AndroidOptions, ChannelMode, Command, DeviceActor, Discovery, EngineError, State, Target,
    mock::MockSpawner,
};

fn point(lat: f64, lng: f64) -> Point {
    Point::new(lat, lng)
}

fn campus_route() -> Vec<Point> {
    vec![
        point(22.930_000, 113.858_000),
        point(22.930_900, 113.858_000),
        point(22.930_900, 113.858_900),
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

fn spawn(mode: ChannelMode) -> (crate::Handle, crate::mock::MockProbe) {
    let spawner = Arc::new(MockSpawner::new(mode));
    let probe = spawner.probe();
    let adb = Arc::new(jr_adb::Adb::from_path(PathBuf::from("/nonexistent")));
    let handle = DeviceActor::spawn(spawner, adb, Discovery::offline(), None);
    (handle, probe)
}

async fn ok(
    handle: &crate::Handle,
    cmd: impl FnOnce(tokio::sync::oneshot::Sender<Result<(), EngineError>>) -> Command,
) {
    handle.call(cmd).await.expect("command should succeed");
}

async fn connect(handle: &crate::Handle) {
    ok(handle, |r| Command::Connect {
        target: Target::Udid("mock-device".into()),
        options: AndroidOptions::default(),
        reply: r,
    })
    .await;
}

#[tokio::test]
async fn settings_mode_full_lifecycle_with_feed_invariant() {
    let (handle, probe) = spawn(ChannelMode::Settings);
    assert_eq!(handle.status().state, State::Idle);
    assert_eq!(probe.feed(), 0, "未连接时 feed 必须为 0");

    connect(&handle).await;
    assert_eq!(handle.status().state, State::Ready);
    assert!(handle.status().connected);
    assert_eq!(probe.feed(), 1, "connect 即 arm (RS _connect_via_app 语义)");

    ok(&handle, |r| Command::Route {
        points: campus_route(),
        name: "测试路线".into(),
        reply: r,
    })
    .await;
    ok(&handle, |r| Command::Settings {
        settings: fast_settings(),
        reply: r,
    })
    .await;

    ok(&handle, |r| Command::Start { reply: r }).await;
    assert_eq!(handle.status().state, State::Playing);
    assert_eq!(probe.feed(), 1);

    sleep(Duration::from_millis(300)).await;
    let st = handle.status();
    assert!(st.distance_m > 0.0, "playing 后应有里程");
    assert!(st.current.is_some(), "playing 后应有 current");
    // Verify 8-decimal `jrpos` format (`protocol.md` §2.3).
    let jrpos = probe.jrpos().expect("settings 通道应写 jrpos");
    let parts: Vec<&str> = jrpos.split(',').collect();
    assert_eq!(parts.len(), 3);
    assert!(
        parts[0].split('.').nth(1).is_some_and(|f| f.len() == 8),
        "jrpos lat 须 8 位小数: {jrpos}"
    );
    assert!(
        parts[1].split('.').nth(1).is_some_and(|f| f.len() == 8),
        "jrpos lng 须 8 位小数: {jrpos}"
    );

    ok(&handle, |r| Command::Pause { reply: r }).await;
    assert_eq!(handle.status().state, State::Paused);

    ok(&handle, |r| Command::Stop { reply: r }).await;
    assert_eq!(handle.status().state, State::Ready);
    assert_eq!(probe.feed(), 0, "stop 必须 clear feed");
    assert_eq!(probe.jrpos(), None, "stop 必须删 jrpos");

    // Regression check: `stop -> start` must re-arm `jrgps_feed` back to 1.
    ok(&handle, |r| Command::Start { reply: r }).await;
    assert_eq!(handle.status().state, State::Playing);
    assert_eq!(probe.feed(), 1, "start 必须 re-arm feed");

    ok(&handle, |r| Command::Disconnect { reply: r }).await;
    let st = handle.status();
    assert_eq!(st.state, State::Idle);
    assert!(!st.connected);
    assert!(probe.closed(), "disconnect 必须 shutdown 通道");
    assert_eq!(probe.feed(), 0);
}

#[tokio::test]
async fn playing_locks_route_settings_connect() {
    let (handle, _probe) = spawn(ChannelMode::Settings);
    connect(&handle).await;
    ok(&handle, |r| Command::Route {
        points: campus_route(),
        name: String::new(),
        reply: r,
    })
    .await;
    ok(&handle, |r| Command::Settings {
        settings: fast_settings(),
        reply: r,
    })
    .await;
    ok(&handle, |r| Command::Start { reply: r }).await;

    let e1 = handle
        .call(|r| Command::Route {
            points: campus_route(),
            name: String::new(),
            reply: r,
        })
        .await
        .unwrap_err();
    assert!(e1.is_invalid());
    assert_eq!(e1.to_string(), "Stop playback before replacing the route");

    let e2 = handle
        .call(|r| Command::Settings {
            settings: fast_settings(),
            reply: r,
        })
        .await
        .unwrap_err();
    assert_eq!(e2.to_string(), "Pause before changing parameters");

    let e3 = handle
        .call(|r| Command::Connect {
            target: Target::Udid("other".into()),
            options: AndroidOptions::default(),
            reply: r,
        })
        .await
        .unwrap_err();
    assert_eq!(e3.to_string(), "Stop before changing the device");
    assert_eq!(
        handle.status().state,
        State::Playing,
        "Invalid 类错误不改状态"
    );
}

#[tokio::test]
async fn start_requires_device_and_route() {
    let (handle, _probe) = spawn(ChannelMode::Settings);
    let e = handle
        .call(|r| Command::Start { reply: r })
        .await
        .unwrap_err();
    assert_eq!(e.to_string(), "Connect a phone and import a route first");

    connect(&handle).await;
    let e = handle
        .call(|r| Command::Start { reply: r })
        .await
        .unwrap_err();
    assert_eq!(e.to_string(), "Connect a phone and import a route first");
    assert_eq!(
        handle.status().state,
        State::Ready,
        "Invalid 类错误不改状态"
    );
}

#[tokio::test]
async fn route_validation_errors() {
    let (handle, _probe) = spawn(ChannelMode::Settings);
    connect(&handle).await;
    // Single node -> NodeCount error
    let e = handle
        .call(|r| Command::Route {
            points: vec![point(22.93, 113.858)],
            name: String::new(),
            reply: r,
        })
        .await
        .unwrap_err();
    assert_eq!(e.to_string(), "Route must contain 2 to 10000 nodes");
    // Latitude out of route bounds (±85)
    let e = handle
        .call(|r| Command::Route {
            points: vec![point(88.0, 113.858), point(88.001, 113.858)],
            name: String::new(),
            reply: r,
        })
        .await
        .unwrap_err();
    assert_eq!(
        e.to_string(),
        "Coordinates out of range (latitude -85..85, longitude -180..180)"
    );
    // Zero-length route
    let e = handle
        .call(|r| Command::Route {
            points: vec![point(22.93, 113.858), point(22.93, 113.858)],
            name: String::new(),
            reply: r,
        })
        .await
        .unwrap_err();
    assert_eq!(e.to_string(), "Route must have a non-zero length");
}

#[tokio::test]
async fn completed_state_after_route_end() {
    let (handle, _probe) = spawn(ChannelMode::Settings);
    connect(&handle).await;
    ok(&handle, |r| Command::Route {
        points: vec![point(22.93, 113.858), point(22.930_002, 113.858)],
        name: String::new(),
        reply: r,
    })
    .await;
    ok(&handle, |r| Command::Settings {
        settings: fast_settings(),
        reply: r,
    })
    .await;
    ok(&handle, |r| Command::Start { reply: r }).await;
    for _ in 0..40 {
        if handle.status().state == State::Completed {
            return;
        }
        sleep(Duration::from_millis(50)).await;
    }
    panic!("expected Completed, got {:?}", handle.status().state);
}

#[tokio::test]
async fn send_failure_drives_error_state_and_closes_device() {
    let (handle, probe) = spawn(ChannelMode::Settings);
    connect(&handle).await;
    ok(&handle, |r| Command::Route {
        points: campus_route(),
        name: String::new(),
        reply: r,
    })
    .await;
    ok(&handle, |r| Command::Settings {
        settings: fast_settings(),
        reply: r,
    })
    .await;
    ok(&handle, |r| Command::Start { reply: r }).await;
    probe.set_fail(true);
    for _ in 0..40 {
        if handle.status().state == State::Error {
            let st = handle.status();
            assert_eq!(st.error.as_deref(), Some("mock send failed"));
            assert!(!st.connected, "tick 错误路径必须关闭设备");
            assert!(probe.closed());
            return;
        }
        sleep(Duration::from_millis(50)).await;
    }
    panic!("expected Error state, got {:?}", handle.status().state);
}

#[tokio::test]
async fn position_bounds_and_locks() {
    let (handle, _probe) = spawn(ChannelMode::Settings);
    // Rejected when disconnected
    let e = handle
        .call(|r| Command::Position {
            point: point(22.0, 113.0),
            reply: r,
        })
        .await
        .unwrap_err();
    assert_eq!(e.to_string(), "Connect a phone first");
    connect(&handle).await;
    let e = handle
        .call(|r| Command::Position {
            point: point(86.0, 113.0),
            reply: r,
        })
        .await
        .unwrap_err();
    assert_eq!(e.to_string(), "Invalid coordinates");
    ok(&handle, |r| Command::Position {
        point: point(22.92, 113.86),
        reply: r,
    })
    .await;
    assert_eq!(handle.status().state, State::Ready);
    assert_eq!(handle.status().current, Some(point(22.92, 113.86)));
}

#[tokio::test]
async fn testprovider_mode_arm_is_noop_and_clear_removes_providers() {
    let (handle, probe) = spawn(ChannelMode::TestProvider);
    connect(&handle).await;
    assert_eq!(handle.status().state, State::Ready);
    assert_eq!(probe.feed(), 0, "testprovider 通道无 feed 开关");
    ok(&handle, |r| Command::Route {
        points: campus_route(),
        name: String::new(),
        reply: r,
    })
    .await;
    ok(&handle, |r| Command::Settings {
        settings: fast_settings(),
        reply: r,
    })
    .await;
    ok(&handle, |r| Command::Start { reply: r }).await;
    sleep(Duration::from_millis(250)).await;
    assert!(
        probe.set_point_count() > 0,
        "testprovider 通道须持续 set_point"
    );
    ok(&handle, |r| Command::Disconnect { reply: r }).await;
    assert!(probe.clear_count() >= 1);
    assert!(probe.closed());
}

#[tokio::test]
async fn session_round_trip() {
    let dir = std::env::temp_dir().join(format!("jr-engine-test-{}", std::process::id()));
    let path = dir.join("session.json");
    let _ = std::fs::remove_file(&path);
    let spawner = Arc::new(MockSpawner::new(ChannelMode::Settings));
    let adb = Arc::new(jr_adb::Adb::from_path(PathBuf::from("/nonexistent")));
    let handle = DeviceActor::spawn(
        spawner,
        adb.clone(),
        Discovery::offline(),
        Some(path.clone()),
    );
    ok(&handle, |r| Command::Route {
        points: campus_route(),
        name: "往返路线".into(),
        reply: r,
    })
    .await;
    ok(&handle, |r| Command::Settings {
        settings: fast_settings(),
        reply: r,
    })
    .await;
    // Verify persisted session JSON schema (`name`, `points[{lat, lng}]`, `settings`).
    let text = std::fs::read_to_string(&path).expect("session file saved");
    let doc: serde_json::Value = serde_json::from_str(&text).expect("valid json");
    assert_eq!(doc["name"], "往返路线");
    assert_eq!(doc["points"].as_array().unwrap().len(), 3);
    assert!(doc["points"][0]["lat"].is_f64());
    assert!(doc["settings"]["loop"].is_boolean());
    // New actor restores route and settings from disk.
    let spawner2 = Arc::new(MockSpawner::new(ChannelMode::Settings));
    let handle2 = DeviceActor::spawn(spawner2, adb, Discovery::offline(), Some(path.clone()));
    let st = handle2.status();
    assert_eq!(st.route.name, "往返路线");
    assert_eq!(st.route.points.len(), 3);
    assert_eq!(st.settings.speed_kmh, 300.0);
    let _ = std::fs::remove_dir_all(&dir);
}

// ---- realism: accuracy walk and pace dips (deterministic, bounded, seed-sensitive) ----

#[test]
fn realism_accuracy_walk_is_deterministic_bounded_and_idempotent() {
    use crate::realism::Realism;
    let mut a = Realism::new(7);
    let mut b = Realism::new(7);
    let mut t = 0.0;
    while t <= 900.0 {
        let va = a.accuracy_factor(t);
        assert_eq!(va, b.accuracy_factor(t), "同种子必须同曲线");
        assert!((0.7 - 1e-9..=1.9 + 1e-9).contains(&va), "因子出界: {va}");
        assert_eq!(
            a.accuracy_factor(t),
            va,
            "同 t 重复采样不得变值 (tick/send 各采一次)"
        );
        t += 0.5;
    }
}

#[test]
fn realism_dips_start_late_stay_in_band_and_vary_by_seed() {
    use crate::realism::Realism;
    let mut r = Realism::new(11);
    let mut t = 0.0;
    let mut min_factor = 1.0_f64;
    let mut dip_steps = 0_u32;
    while t <= 3600.0 {
        let f = r.speed_factor(t);
        assert!(f > 0.0 && f <= 1.0, "倍率出界: {f}");
        assert!(f >= 0.45 - 1e-9, "带深不得深于 0.45: {f}");
        if t < 180.0 {
            assert_eq!(f, 1.0, "首带不得早于 180s (起跑热身)");
        }
        if f < 0.999 {
            dip_steps += 1;
        }
        min_factor = min_factor.min(f);
        t += 0.5;
    }
    assert!(min_factor < 0.8, "一小时内必出现减速带: min={min_factor}");
    assert!(dip_steps > 10, "减速带应有时长 (≥25s): steps={dip_steps}");
    // Distinct seeds must produce distinct dip schedules across repeat runs.
    let mut r1 = Realism::new(3);
    let mut r2 = Realism::new(4);
    let differs = (0..=120).any(|i| {
        let t = f64::from(i) * 30.0;
        (r1.speed_factor(t) - r2.speed_factor(t)).abs() > 1e-9
    });
    assert!(differs, "不同种子的减速带排布必须不同");
}
