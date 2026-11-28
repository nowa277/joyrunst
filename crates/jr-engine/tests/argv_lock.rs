//! Byte-exact ADB argv contract tests for both `settings` and `testprovider` channels using a
//! recording fake-ADB shell script, verifying wire parity without physical hardware.

use std::{path::PathBuf, sync::Arc};

use jr_adb::Adb;
use jr_core::Point;
use jr_engine::{AndroidOptions, ChannelMode, Target, connect};

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Fake ADB wrapper: appends each invocation's argv to a log file baked into the script (no env
/// dependencies) and synthesizes probe stdout according to `help_mode`.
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
    // Serialize fake-script creation and exec across tests to avoid ETXTBSY.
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
    // Realism accuracy drift: factor 1.5 -> 5.0 * 1.5 = 7.5 (Python str() format).
    channel
        .set_point(point(), 1.5, false)
        .await
        .expect("set drift");
    channel.clear().await.expect("clear");

    let lines = fake.lines();
    // Connect probe: `help` lacks test-provider -> selects settings channel.
    assert!(lines.iter().any(|l| l == "-s fake get-state"));
    assert!(lines.iter().any(|l| l == "-s fake shell cmd location help"));
    assert!(lines.iter().any(|l| l == "-s fake shell pm list packages"));
    assert!(lines.iter().any(|l| {
        l == "-s fake shell appops set com.joyrunworld.app android:mock_location allow"
    }));
    // Arm: `jrgps_feed=1` (exact wire format).
    assert!(
        lines
            .iter()
            .any(|l| l == "-s fake shell settings put global jrgps_feed 1")
    );
    // set_point: 8 decimal places + accuracy "5.0" (Python str() format).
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
    // Clear: sets `jrgps_feed=0` and deletes `jrpos`.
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
    // Serialize fake-script creation and exec across tests to avoid ETXTBSY.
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
    // Connect probe: `help` advertises `set-test-provider-location` -> selects testprovider channel.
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
    // First set_point: add provider (with all 4 capability flags) + enable + set location.
    assert!(lines.iter().any(|l| {
        l == "-s fake shell cmd location providers add-test-provider gps --requiresSatellite --supportsAltitude --supportsSpeed --supportsBearing"
    }));
    assert!(lines.iter().any(|l| {
        l == "-s fake shell cmd location providers set-test-provider-enabled gps true"
    }));
    assert!(lines.iter().any(|l| {
        l == "-s fake shell cmd location providers set-test-provider-location gps --location 22.93012346,113.85800000 --accuracy 5.0"
    }));
    // Second set_point reuses the already-registered provider without re-adding.
    assert_eq!(
        lines
            .iter()
            .filter(|l| l.contains("add-test-provider"))
            .count(),
        1
    );
    // Clear removes the registered test provider.
    assert!(
        lines
            .iter()
            .any(|l| { l == "-s fake shell cmd location providers remove-test-provider gps" })
    );
    // Shutdown restores the original `mock_location` appop ("default") captured at connect.
    assert!(lines.iter().any(|l| {
        l == "-s fake shell appops set com.android.shell android:mock_location default"
    }));
}
