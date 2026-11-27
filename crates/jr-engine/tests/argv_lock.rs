//! 两通道 adb 命令序列逐字节锁定 — 假 adb 脚本记录 argv, 与
//! `reference/mockrunning/src/ios_location_controller/android.py` 对照。
//! 无真机也能保证 testprovider 序列与 RS 一致 (单 settings 通道设备调试时的兜底)。

use std::{path::PathBuf, sync::Arc};

use jr_adb::Adb;
use jr_core::Point;
use jr_engine::{AndroidOptions, ChannelMode, Target, connect};

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// 假 adb: 每次收到的 argv 追加进记录文件 (路径烘进脚本, 无 env 依赖);
/// 按参数回显状态探测所需输出, help 形态由 `help_mode` 决定。
struct FakeAdb {
    record: PathBuf,
    script: PathBuf,
}

impl Drop for FakeAdb {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.script);
        let _ = std::fs::remove_file(&self.record);
    }
}

impl FakeAdb {
    fn new(help_mode: &str) -> Self {
        let id = format!("jr-argv-{}-{help_mode}", std::process::id());
        let record = std::env::temp_dir().join(format!("{id}.log"));
        let script = std::env::temp_dir().join(format!("{id}.sh"));
        let _ = std::fs::remove_file(&record);
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> '{record}'\n\
                 case \"$3\" in get-state) echo device ;; esac\n\
                 case \"$5\" in get) echo '    mock_location: default' ;; list) echo package:com.joyrunworld.app ;; esac\n\
                 if [ \"$6\" = \"is-location-enabled\" ]; then echo true; fi\n\
                 if [ \"$6\" = \"help\" ] && [ '{help_mode}' = \"testprovider\" ]; then\n\
                   echo 'Location service commands:'\n\
                   echo '  set-test-provider-location'\n\
                 fi\n\
                 exit 0\n",
                record = record.display(),
                help_mode = help_mode,
            ),
        )
        .expect("write fake adb script");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("chmod fake adb");
        }
        Self { record, script }
    }

    fn adb(&self) -> Arc<Adb> {
        Arc::new(Adb::from_path(self.script.clone()))
    }

    fn lines(&self) -> Vec<String> {
        std::fs::read_to_string(&self.record)
            .expect("argv record exists")
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

fn point() -> Point {
    Point::new(22.930_123_456, 113.858)
}

#[tokio::test]
async fn settings_channel_argv_matches_rs() {
    // ETXTBSY 防护: 假脚本创建与 spawn 全进程串行
    let _guard = TEST_LOCK.lock().await;
    let fake = FakeAdb::new("settings");
    let mut channel = connect(
        fake.adb(),
        Target::Udid("fake".into()),
        AndroidOptions::default(),
    )
    .await
    .unwrap_or_else(|e| panic!("settings connect: {e}; argv: {:?}", fake.lines()));

    channel.arm().await.expect("arm");
    channel.set_point(point(), 1.0, false).await.expect("set");
    // 拟真精度漂移: 因子 1.5 → accuracy 5.0*1.5=7.5 (Python str() 格式)
    channel
        .set_point(point(), 1.5, false)
        .await
        .expect("set drift");
    channel.clear().await.expect("clear");

    let lines = fake.lines();
    // connect: 探测 (huawei 形态: help 无 test-provider → settings 分支)
    assert!(lines.iter().any(|l| l == "-s fake get-state"));
    assert!(lines.iter().any(|l| l == "-s fake shell cmd location help"));
    assert!(lines.iter().any(|l| l == "-s fake shell pm list packages"));
    assert!(lines.iter().any(|l| {
        l == "-s fake shell appops set com.joyrunworld.app android:mock_location allow"
    }));
    // arm: feed=1 (字节精确 — protocol.md §2.3)
    assert!(
        lines
            .iter()
            .any(|l| l == "-s fake shell settings put global jrgps_feed 1")
    );
    // set_point: 8 位小数 + accuracy "5.0" (Python str() 格式)
    assert!(
        lines
            .iter()
            .any(|l| l == "-s fake shell settings put global jrpos 22.93012346,113.85800000,5.0")
    );
    assert!(
        lines
            .iter()
            .any(|l| l == "-s fake shell settings put global jrpos 22.93012346,113.85800000,7.5")
    );
    // clear: feed=0 + 删 jrpos, 两步都在
    assert!(
        lines
            .iter()
            .any(|l| l == "-s fake shell settings put global jrgps_feed 0")
    );
    assert!(
        lines
            .iter()
            .any(|l| l == "-s fake shell settings delete global jrpos")
    );
}

#[tokio::test]
async fn testprovider_channel_argv_matches_rs() {
    // ETXTBSY 防护: 假脚本创建与 spawn 全进程串行
    let _guard = TEST_LOCK.lock().await;
    let fake = FakeAdb::new("testprovider");
    let mut channel = connect(
        fake.adb(),
        Target::Udid("fake".into()),
        AndroidOptions::default(),
    )
    .await
    .expect("testprovider connect");
    assert_eq!(channel.mode(), ChannelMode::TestProvider);

    channel.set_point(point(), 1.0, false).await.expect("set");
    channel
        .set_point(point(), 1.0, false)
        .await
        .expect("set again");
    channel.clear().await.expect("clear");
    channel.shutdown().await.expect("shutdown");

    let lines = fake.lines();
    // connect: help 含 set-test-provider-location → testprovider 分支
    assert!(lines.iter().any(|l| l == "-s fake shell cmd location help"));
    assert!(
        lines
            .iter()
            .any(|l| l == "-s fake shell cmd location is-location-enabled")
    );
    assert!(
        lines
            .iter()
            .any(|l| { l == "-s fake shell appops get com.android.shell android:mock_location" })
    );
    assert!(lines.iter().any(|l| {
        l == "-s fake shell appops set com.android.shell android:mock_location allow"
    }));
    // set_point 首次: add (带 4 个能力旗标, android.py:201) + enable + location
    assert!(lines.iter().any(|l| {
        l == "-s fake shell cmd location providers add-test-provider gps --requiresSatellite --supportsAltitude --supportsSpeed --supportsBearing"
    }));
    assert!(lines.iter().any(|l| {
        l == "-s fake shell cmd location providers set-test-provider-enabled gps true"
    }));
    assert!(lines.iter().any(|l| {
        l == "-s fake shell cmd location providers set-test-provider-location gps --location 22.93012346,113.85800000 --accuracy 5.0"
    }));
    // 第二次 set_point 不再 add (provider 已注册, android.py:200-203)
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.contains("add-test-provider"))
            .count(),
        1
    );
    // clear: 拆 provider
    assert!(
        lines
            .iter()
            .any(|l| { l == "-s fake shell cmd location providers remove-test-provider gps" })
    );
    // shutdown: 还原 connect 前记录的 appops 原值 "default" (android.py:244-245)
    assert!(lines.iter().any(|l| {
        l == "-s fake shell appops set com.android.shell android:mock_location default"
    }));
}
