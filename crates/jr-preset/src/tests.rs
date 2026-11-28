//! jr-preset tests — fake `adb` / `magick` argv recording for preset and face-push flows.
//!
//! Both fakes are self-contained shell scripts with paths baked in (no env mutation),
//! following the `FakeAdb` pattern in `crates/jr-engine/tests/argv_lock.rs`.
#![cfg(unix)]

use std::path::{Path, PathBuf};

use jr_adb::Adb;

use super::{PresetParams, device_identity, preset, push_face_with_magick};

static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Configurable fake `adb` responses (defaults: empty `jrdevice`, `stat` = 4096, `cmd location` succeeds).
struct FakeConfig {
    jrdevice: String,
    stat_size: u64,
    cmd_location_fails: bool,
}

impl Default for FakeConfig {
    fn default() -> Self {
        Self {
            jrdevice: String::new(),
            stat_size: 4096,
            cmd_location_fails: false,
        }
    }
}

/// Fake `adb` shim: logs every invocation's argv, mocks `settings get global jrdevice`
/// and `stat -c %s`, and optionally injects a non-zero exit for `cmd location`.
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
    fn new(label: &str, config: &FakeConfig) -> Self {
        let id = format!("jr-preset-{}-{label}", std::process::id());
        let record = std::env::temp_dir().join(format!("{id}.log"));
        let script = std::env::temp_dir().join(format!("{id}.sh"));
        let _ = std::fs::remove_file(&record);

        let cmd_body = if config.cmd_location_fails {
            "echo 'cmd: Failure calling service location' >&2\nexit 1"
        } else {
            "exit 0"
        };
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\n\
                 printf '%s\\n' \"$*\" >> '{record}'\n\
                 if [ \"$3\" = \"shell\" ]; then\n\
                   case \"$4\" in\n\
                     settings)\n\
                       if [ \"$5\" = \"get\" ] && [ \"$7\" = \"jrdevice\" ]; then echo '{jrdevice}'; fi\n\
                       ;;\n\
                     stat)\n\
                       echo '{stat_size}'\n\
                       ;;\n\
                     cmd)\n\
                       {cmd_body}\n\
                       ;;\n\
                   esac\n\
                 fi\n\
                 exit 0\n",
                record = record.display(),
                jrdevice = config.jrdevice,
                stat_size = config.stat_size,
                cmd_body = cmd_body,
            ),
        )
        .expect("write fake adb script");
        chmod_executable(&script);

        Self { record, script }
    }

    fn adb(&self) -> Adb {
        Adb::from_path(self.script.clone())
    }

    /// Log file is created lazily on first invocation; absent file means zero calls.
    fn lines(&self) -> Vec<String> {
        std::fs::read_to_string(&self.record)
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}

/// Fake `magick` shim: records argv then copies the first arg (source) to the last arg (output).
struct FakeMagick {
    script: PathBuf,
    record: PathBuf,
}

impl FakeMagick {
    fn passing(dir: &Path) -> Self {
        let record = dir.join("magick.log");
        let _ = std::fs::remove_file(&record);
        let body = format!(
            "printf '%s\\n' \"$*\" >> '{record}'\n\
             last=\"\"\n\
             for arg in \"$@\"; do last=\"$arg\"; done\n\
             cp \"$1\" \"$last\"\n",
            record = record.display(),
        );
        Self {
            script: write_script(&dir.join("magick"), &body),
            record,
        }
    }

    fn failing(dir: &Path) -> Self {
        Self {
            script: write_script(
                &dir.join("magick-fail"),
                "echo 'boom: bad image' >&2\nexit 3\n",
            ),
            record: dir.join("magick-fail.log"),
        }
    }

    fn args(&self) -> Vec<String> {
        std::fs::read_to_string(&self.record)
            .expect("magick argv record exists")
            .lines()
            .next()
            .expect("magick was invoked")
            .split_whitespace()
            .map(str::to_owned)
            .collect()
    }
}

fn write_script(path: &Path, body: &str) -> PathBuf {
    std::fs::write(path, format!("#!/bin/sh\n{body}")).expect("write fake script");
    chmod_executable(path);
    path.to_owned()
}

fn chmod_executable(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
        .expect("chmod fake script");
}

// ---- preset pipeline ----

#[tokio::test]
async fn preset_command_sequence_matches_adbtools() {
    // Serialize script creation + spawn across the test process to prevent Linux ETXTBSY.
    let _guard = TEST_LOCK.lock().await;
    let fake = FakeAdb::new("preset-seq", &FakeConfig::default());
    let steps = preset(&fake.adb(), "fake", &PresetParams::default())
        .await
        .expect("preset");

    let names: Vec<&str> = steps.iter().map(|step| step.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "appops mock_location clean",
            "cmd location set-location-enabled",
            "jrstep_cadence",
            "jrstep_on",
            "jrface_on",
            "清 jrgps_feed/jrpos 残留",
            "device identity (jrdevice)",
        ],
        "testprovider 机型 7 步 (无 location_mode, 不给 app 挂 mock_location)"
    );
    assert!(steps.iter().all(|step| step.ok), "steps: {steps:?}");

    assert_eq!(
        fake.lines(),
        vec![
            "-s fake shell appops set com.joyrunworld.app android:mock_location default",
            "-s fake shell cmd location set-location-enabled true",
            "-s fake shell settings put global jrstep_cadence 131",
            "-s fake shell settings put global jrstep_on 1",
            "-s fake shell settings put global jrface_on 1",
            "-s fake shell settings put global jrgps_feed 0",
            "-s fake shell settings delete global jrpos",
            "-s fake shell settings get global jrdevice",
            "-s fake shell settings put global jrdevice_rand 0",
        ]
    );
}

#[tokio::test]
async fn preset_settings_mode_adds_location_mode_step() {
    // Serialize script creation + spawn across the test process to prevent Linux ETXTBSY.
    let _guard = TEST_LOCK.lock().await;
    let fake = FakeAdb::new("preset-settings", &FakeConfig::default());
    let params = PresetParams {
        mode: "settings".to_owned(),
        cadence: 200,
        ..PresetParams::default()
    };
    let steps = preset(&fake.adb(), "fake", &params).await.expect("preset");

    assert_eq!(steps.len(), 8, "settings 机型 8 步: {steps:?}");
    assert!(steps.iter().all(|step| step.ok), "steps: {steps:?}");
    assert!(
        steps
            .iter()
            .any(|step| step.name == "settings secure location_mode 3"),
        "steps: {steps:?}"
    );

    assert_eq!(
        fake.lines(),
        vec![
            "-s fake shell appops set com.joyrunworld.app android:mock_location allow",
            "-s fake shell cmd location set-location-enabled true",
            "-s fake shell settings put secure location_mode 3",
            "-s fake shell settings put global jrstep_cadence 200",
            "-s fake shell settings put global jrstep_on 1",
            "-s fake shell settings put global jrface_on 1",
            "-s fake shell settings put global jrgps_feed 0",
            "-s fake shell settings delete global jrpos",
            "-s fake shell settings get global jrdevice",
            "-s fake shell settings put global jrdevice_rand 0",
        ],
        "location_mode 应在 cadence 之前, cadence 来自 PresetParams"
    );
}

#[tokio::test]
async fn preset_cmd_location_failure_is_swallowed() {
    // Serialize script creation + spawn across the test process to prevent Linux ETXTBSY.
    let _guard = TEST_LOCK.lock().await;
    let fake = FakeAdb::new(
        "preset-cmd-fail",
        &FakeConfig {
            cmd_location_fails: true,
            ..FakeConfig::default()
        },
    );
    let steps = preset(&fake.adb(), "fake", &PresetParams::default())
        .await
        .expect("preset");

    let location = steps
        .iter()
        .find(|step| step.name == "cmd location set-location-enabled")
        .expect("cmd location step");
    assert!(location.ok, "失败必须吞掉: {location:?}");
    assert_eq!(location.detail, "cmd location unavailable (吞错)");
    assert!(
        steps
            .iter()
            .filter(|step| step.name != "cmd location set-location-enabled")
            .all(|step| step.ok),
        "其余步骤不受影响: {steps:?}"
    );

    let lines = fake.lines();
    assert!(
        lines
            .iter()
            .any(|line| line == "-s fake shell settings put global jrstep_cadence 131"),
        "cmd location 失败后仍应继续: {lines:?}"
    );
}

// ---- device identity ----

#[tokio::test]
async fn device_identity_keeps_existing_value_even_on_registry_mismatch() {
    // Serialize script creation + spawn across the test process to prevent Linux ETXTBSY.
    let _guard = TEST_LOCK.lock().await;
    let mismatch = FakeAdb::new(
        "identity-keep-mismatch",
        &FakeConfig {
            jrdevice: "abc123".to_owned(),
            ..FakeConfig::default()
        },
    );
    let params = PresetParams {
        jrdevice: "xyz789".to_owned(),
        ..PresetParams::default()
    };
    let step = device_identity(&mismatch.adb(), "fake", &params)
        .await
        .expect("identity");
    assert!(step.ok, "step: {step:?}");
    assert_eq!(step.name, "device identity (jrdevice)");
    assert_eq!(
        step.detail,
        "keep existing jrdevice=abc123 (registry 配置 xyz789 不一致, 未覆盖), rand=0"
    );
    let lines = mismatch.lines();
    assert!(
        !lines
            .iter()
            .any(|line| line.contains("put global jrdevice xyz789")),
        "已值绝不覆盖: {lines:?}"
    );
    assert_eq!(
        lines.last().map(String::as_str),
        Some("-s fake shell settings put global jrdevice_rand 0"),
        "rand 恒写 0: {lines:?}"
    );

    let plain = FakeAdb::new(
        "identity-keep-plain",
        &FakeConfig {
            jrdevice: "abc123".to_owned(),
            ..FakeConfig::default()
        },
    );
    let step = device_identity(&plain.adb(), "fake", &PresetParams::default())
        .await
        .expect("identity");
    assert!(step.ok, "step: {step:?}");
    assert_eq!(step.detail, "keep existing jrdevice=abc123, rand=0");
}

#[tokio::test]
async fn device_identity_writes_jrdevice_only_when_absent() {
    // Serialize script creation + spawn across the test process to prevent Linux ETXTBSY.
    let _guard = TEST_LOCK.lock().await;
    let fake = FakeAdb::new("identity-set", &FakeConfig::default());
    let params = PresetParams {
        jrdevice: "xyz789".to_owned(),
        ..PresetParams::default()
    };
    let step = device_identity(&fake.adb(), "fake", &params)
        .await
        .expect("identity");

    assert!(step.ok, "step: {step:?}");
    assert_eq!(step.detail, "set jrdevice=xyz789 (registry 配置), rand=0");
    assert_eq!(
        fake.lines(),
        vec![
            "-s fake shell settings get global jrdevice",
            "-s fake shell settings put global jrdevice xyz789",
            "-s fake shell settings put global jrdevice_rand 0",
        ]
    );
}

#[tokio::test]
async fn device_identity_passthrough_when_null_and_unconfigured() {
    // Serialize script creation + spawn across the test process to prevent Linux ETXTBSY.
    let _guard = TEST_LOCK.lock().await;
    let fake = FakeAdb::new(
        "identity-passthrough",
        &FakeConfig {
            jrdevice: "null".to_owned(),
            ..FakeConfig::default()
        },
    );
    let step = device_identity(&fake.adb(), "fake", &PresetParams::default())
        .await
        .expect("identity");

    assert!(step.ok, "step: {step:?}");
    assert_eq!(
        step.detail,
        "jrdevice 未设置且 registry 未配置, 保持原样 (rand=0)"
    );
    assert_eq!(
        fake.lines(),
        vec![
            "-s fake shell settings get global jrdevice",
            "-s fake shell settings put global jrdevice_rand 0",
        ]
    );
}

// ---- face push ----

#[tokio::test]
async fn push_face_processes_pushes_and_verifies_size() {
    // Serialize script creation + spawn across the test process to prevent Linux ETXTBSY.
    let _guard = TEST_LOCK.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let source = dir.path().join("face.png");
    std::fs::write(&source, b"fake image bytes").expect("write source");
    let magick = FakeMagick::passing(dir.path());
    let fake = FakeAdb::new(
        "push",
        &FakeConfig {
            stat_size: 2048,
            ..FakeConfig::default()
        },
    );
    let adb = fake.adb();

    let diagnostic = push_face_with_magick(&adb, "fake", &source, &magick.script)
        .await
        .expect("push face");
    assert!(diagnostic.contains("2048 B"), "diagnostic: {diagnostic}");
    assert!(diagnostic.contains("face.png"), "diagnostic: {diagnostic}");

    let expected_source = source.to_string_lossy().into_owned();
    let expected_target = std::env::temp_dir()
        .join(std::process::id().to_string())
        .join("face_use.jpg")
        .to_string_lossy()
        .into_owned();
    let magick_args = magick.args();
    assert_eq!(
        magick_args.first(),
        Some(&expected_source),
        "源图应是 magick 首个参数: {magick_args:?}"
    );
    assert_eq!(
        magick_args.last(),
        Some(&expected_target),
        "输出应是 magick 末个参数: {magick_args:?}"
    );
    for flag in [
        "-auto-orient",
        "1080x1920^",
        "-gravity",
        "center",
        "-extent",
        "1080x1920",
        "-strip",
        "-quality",
        "92",
    ] {
        assert!(
            magick_args.iter().any(|arg| arg == flag),
            "缺少 magick 参数 {flag}: {magick_args:?}"
        );
    }
    assert!(
        !Path::new(&expected_target).exists(),
        "成功后临时文件应清理"
    );

    let device_path = "/sdcard/Android/data/com.joyrunworld.app/files/face_use.jpg";
    assert_eq!(
        fake.lines(),
        vec![
            "-s fake shell mkdir -p /sdcard/Android/data/com.joyrunworld.app/files".to_owned(),
            format!("-s fake push {expected_target} {device_path}"),
            format!("-s fake shell stat -c %s {device_path}"),
        ]
    );

    let failing = FakeMagick::failing(dir.path());
    let error = push_face_with_magick(&adb, "fake", &source, &failing.script)
        .await
        .expect_err("magick 失败应报错");
    assert!(
        error.to_string().contains("magick 处理失败"),
        "error: {error}"
    );
    assert!(
        !Path::new(&expected_target).exists(),
        "失败后临时文件也应清理"
    );
}

#[tokio::test]
async fn push_face_missing_source_errors_before_adb() {
    // Serialize script creation + spawn across the test process to prevent Linux ETXTBSY.
    let _guard = TEST_LOCK.lock().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let magick = FakeMagick::passing(dir.path());
    let fake = FakeAdb::new("push-missing", &FakeConfig::default());
    let missing = dir.path().join("absent.jpg");

    let error = push_face_with_magick(&fake.adb(), "fake", &missing, &magick.script)
        .await
        .expect_err("缺源图应报错");
    assert!(error.to_string().contains("人脸图不存在"), "error: {error}");
    assert!(fake.lines().is_empty(), "缺源图不应触碰 adb");
    assert!(
        !dir.path().join("magick.log").exists(),
        "缺源图不应调用 magick"
    );
}
