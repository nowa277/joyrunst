//! Unit tests for jr-adb: `devices -l` parsing, state mapping, error classification, and detection chain.
//! All tests use unique per-test POSIX shell scripts under `std::env::temp_dir` (PID + counter)
//! with no real device or system `adb` dependency.
//!
//! Tests that write scripts, spawn children, or mutate env vars serialize on [`TEST_LOCK`]:
//! concurrent forks can inherit an open write fd from another thread writing a script
//! (`posix_spawn` does not close foreign fds without `O_CLOEXEC`), triggering `ETXTBSY` on exec,
//! and mutated `PATH` values would leak into concurrent children.

use super::*;
use std::ffi::{OsStr, OsString};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

// ---- Fake adb test harness ----

static NEXT_ID: AtomicUsize = AtomicUsize::new(0);

/// Serializes tests that write executables, spawn children, or mutate process env (see module doc).
/// Uses `tokio::sync::Mutex` so the guard can be held across `.await` without triggering `await_holding_lock`.
static TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn unique_temp_path(name: &str) -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("jr-adb-test-{}-{name}-{id}", std::process::id()))
}

fn make_executable(_path: &std::path::Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(_path, std::fs::Permissions::from_mode(0o755))
            .expect("chmod fake adb script");
    }
}

/// Unique temporary path guard; best-effort cleanup of file or directory on drop.
struct TempPath(PathBuf);

impl TempPath {
    fn unique(name: &str) -> Self {
        Self(unique_temp_path(name))
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempPath {
    fn drop(&mut self) {
        if std::fs::remove_file(&self.0).is_err() {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// Fake `adb` implemented as a POSIX `/bin/sh` script using builtins only (independent of `PATH`).
struct TempScript(TempPath);

impl TempScript {
    fn new(name: &str, body: &str) -> Self {
        let inner = TempPath::unique(name);
        std::fs::write(inner.path(), format!("#!/bin/sh\n{body}\n"))
            .expect("write fake adb script");
        make_executable(inner.path());
        Self(inner)
    }

    fn path(&self) -> &std::path::Path {
        self.0.path()
    }

    fn adb(&self) -> Adb {
        Adb::from_path(self.0.path().to_path_buf())
    }
}

/// Plants a stub executable at `path` for `Adb::detect` probing (requires `is_file`).
fn plant_file(path: &std::path::Path) {
    std::fs::create_dir_all(path.parent().expect("planted path has parent"))
        .expect("create fake adb dir");
    std::fs::write(path, "#!/bin/sh\ntrue\n").expect("plant fake adb file");
    make_executable(path);
}

// ---- Environment variable helpers (detect tests only; caller must hold TEST_LOCK) ----

fn set_env_var(key: &str, value: Option<&OsStr>) {
    // SAFETY: Caller holds TEST_LOCK to serialize process-wide env mutations; with_env restores prior values.
    unsafe {
        match value {
            Some(v) => std::env::set_var(key, v),
            None => std::env::remove_var(key),
        }
    }
}

/// Temporarily overrides process environment variables while running `f`, restoring prior values on exit.
fn with_env(vars: &[(&str, Option<&str>)], f: impl FnOnce()) {
    let saved: Vec<(&str, Option<OsString>)> = vars
        .iter()
        .map(|(key, _)| (*key, std::env::var_os(key)))
        .collect();
    for (key, value) in vars {
        set_env_var(key, value.map(OsStr::new));
    }
    f();
    for (key, value) in &saved {
        set_env_var(key, value.as_deref());
    }
}

// ---- Raw execution layer (run / run_split) ----

#[tokio::test]
async fn run_merges_streams_and_exit_code() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new(
        "merge",
        r"
printf 'out-1\n'
printf 'err-1\n' >&2
exit 7
",
    );
    let out = script
        .adb()
        .run(&["x"], Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(out.exit_code, 7);
    assert_eq!(
        out.text, "out-1\nerr-1",
        "stdout 先、stderr 后, 合并后 trim"
    );
}

#[tokio::test]
async fn run_passes_args_without_shell() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new(
        "args",
        r#"printf '[%s]' "$@"
printf '\n'
"#,
    );
    let out = script
        .adb()
        .run(
            &["-s", "dev 1", "shell", "cmd; echo pwned"],
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(
        out.text, "[-s][dev 1][shell][cmd; echo pwned]",
        "每个参数按 argv 原样到达; 走 shell 会把 ';' 拆开执行"
    );
}

#[tokio::test]
async fn run_split_separates_streams() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new(
        "split",
        r"
printf 'out-1\n'
printf 'err-1\n' >&2
exit 7
",
    );
    let out = script
        .adb()
        .run_split(&["x"], Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(out.exit_code, 7);
    assert_eq!(out.stdout, "out-1");
    assert_eq!(out.stderr, "err-1");
}

#[tokio::test]
async fn run_times_out_and_reports() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new("hang", "sleep 5");
    let started = Instant::now();
    let err = script
        .adb()
        .run(&["--hang"], Duration::from_millis(300))
        .await
        .unwrap_err();
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "超时应立即返回而非等满脚本, took {:?}",
        started.elapsed()
    );
    match err {
        Error::Timeout { args, timeout } => {
            assert_eq!(args, vec!["--hang"]);
            assert_eq!(timeout, Duration::from_millis(300));
        }
        other => panic!("want Timeout, got {other:?}"),
    }
}

#[tokio::test]
async fn run_reports_spawn_error_for_missing_executable() {
    let _guard = TEST_LOCK.lock().await;
    let adb = Adb::from_path(PathBuf::from("/nonexistent-jr-adb-test/adb"));
    let err = adb.run(&["x"], Duration::from_secs(5)).await.unwrap_err();
    assert!(matches!(err, Error::Spawn(_)), "got {err:?}");
}

// ---- devices parsing ----

#[tokio::test]
async fn devices_parses_rows_skips_header_and_blank() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new(
        "devices",
        r#"printf 'List of devices attached\n\nABC123 device usb:1-1 model:Pixel_6 product:raven\nXYZ789 offline transport_id:4\nDEF unauthorized\nQQQ weird model:Foo\n'"#,
    );
    let devs = script.adb().devices().await.unwrap();
    assert_eq!(devs.len(), 4, "rows: {devs:?}");
    assert_eq!(
        devs[0],
        DeviceInfo {
            serial: "ABC123".into(),
            state: DeviceState::Device,
            model: "Pixel_6".into(),
        }
    );
    assert_eq!(devs[1].state, DeviceState::Offline);
    assert_eq!(devs[1].model, "", "无 model: kv 时为空串");
    assert_eq!(devs[2].state, DeviceState::Unauthorized);
    assert_eq!(devs[3].state, DeviceState::Missing, "未知状态 → Missing");
    assert_eq!(devs[3].model, "Foo");
}

#[tokio::test]
async fn devices_nonzero_exit_returns_empty() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new("devices-fail", "exit 1");
    let devs = script.adb().devices().await.unwrap();
    assert!(devs.is_empty(), "rc≠0 = server 未起, 空列表不算错误");
}

// ---- get_state ----

#[tokio::test]
async fn get_state_maps_known_and_unknown() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new(
        "get-state",
        r#"case "$2" in
serA) echo device ;;
serB) echo offline ;;
serC) echo unauthorized ;;
serD) echo garbage ;;
esac"#,
    );
    let adb = script.adb();
    assert_eq!(adb.get_state("serA").await.unwrap(), DeviceState::Device);
    assert_eq!(adb.get_state("serB").await.unwrap(), DeviceState::Offline);
    assert_eq!(
        adb.get_state("serC").await.unwrap(),
        DeviceState::Unauthorized
    );
    assert_eq!(adb.get_state("serD").await.unwrap(), DeviceState::Missing);
}

#[tokio::test]
async fn get_state_nonzero_exit_is_missing() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new("get-state-fail", "echo device\nexit 1");
    assert_eq!(
        script.adb().get_state("x").await.unwrap(),
        DeviceState::Missing,
        "非零退出码优先于文本内容"
    );
}

// ---- shell_checked ----

#[tokio::test]
async fn shell_checked_returns_text_and_passes_args() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new("shell-ok", r#"printf '%s\n' "$@""#);
    let text = script
        .adb()
        .shell_checked("dev", &["cmd", "x y"], Duration::from_secs(5))
        .await
        .unwrap();
    assert_eq!(text, "-s\ndev\nshell\ncmd\nx y", "argv 按列表透传");
}

#[tokio::test]
async fn shell_checked_exit_failure_reports_fields() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new("shell-fail", "echo boom\nexit 3");
    let err = script
        .adb()
        .shell_checked("dev", &["ls"], Duration::from_secs(5))
        .await
        .unwrap_err();
    match err {
        Error::CommandFailed { args, exit, text } => {
            assert_eq!(args, vec!["-s", "dev", "shell", "ls"]);
            assert_eq!(exit, 3);
            assert_eq!(text, "boom");
        }
        other => panic!("want CommandFailed, got {other:?}"),
    }
}

#[tokio::test]
async fn shell_checked_sniffs_error_text() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new("shell-sniff", "echo 'Error: device offline'");
    let err = script
        .adb()
        .shell_checked("dev", &["status"], Duration::from_secs(5))
        .await
        .unwrap_err();
    match err {
        Error::CommandFailed { exit, text, .. } => {
            assert_eq!(exit, 0, "rc=0 但文本命中嗅探标记也判失败");
            assert_eq!(text, "Error: device offline");
        }
        other => panic!("want CommandFailed, got {other:?}"),
    }
}

// ---- connect_wifi ----

#[tokio::test]
async fn connect_wifi_success() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new("connect-ok", "echo connected to 1.2.3.4:5555");
    let adb = script.adb();
    let text = adb.connect_wifi("1.2.3.4:5555").await.unwrap();
    assert_eq!(text, "connected to 1.2.3.4:5555");
}

#[tokio::test]
async fn connect_wifi_cannot_connect_fails() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new("connect-cannot", "echo 'cannot connect to 1.2.3.4:5555'");
    let err = script.adb().connect_wifi("1.2.3.4:5555").await.unwrap_err();
    assert!(matches!(err, Error::CommandFailed { .. }), "got {err:?}");
}

#[tokio::test]
async fn connect_wifi_failed_fails() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new("connect-failed", "echo 'failed to authenticate to 1.2.3.4'");
    let err = script.adb().connect_wifi("1.2.3.4").await.unwrap_err();
    assert!(matches!(err, Error::CommandFailed { .. }), "got {err:?}");
}

#[tokio::test]
async fn connect_wifi_nonzero_exit_fails() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new("connect-exit", "echo connected\nexit 1");
    let err = script.adb().connect_wifi("1.2.3.4:5555").await.unwrap_err();
    assert!(matches!(err, Error::CommandFailed { .. }), "got {err:?}");
}

#[tokio::test]
async fn connect_wifi_accepts_already_connected() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new(
        "connect-already",
        "echo 'already connected to 1.2.3.4:5555'",
    );
    let text = script.adb().connect_wifi("1.2.3.4:5555").await.unwrap();
    assert_eq!(
        text, "already connected to 1.2.3.4:5555",
        "子串语义与 adbtools 一致"
    );
}

// ---- restart_server recovery sequence ----

#[tokio::test]
async fn restart_server_kill_then_start_with_pause() {
    let _guard = TEST_LOCK.lock().await;
    let log = TempPath::unique("restart-log");
    let log_path = log.path().to_string_lossy().into_owned();
    let body = format!(r#"printf '%s\n' "$1" >> '{log_path}'"#);
    let script = TempScript::new("restart", &body);
    let started = Instant::now();
    script.adb().restart_server().await.unwrap();
    let elapsed = started.elapsed();
    let order = std::fs::read_to_string(log.path()).expect("read invocation log");
    assert_eq!(order, "kill-server\nstart-server\n", "调用顺序");
    assert!(
        elapsed >= Duration::from_millis(900),
        "两步之间应有 ~1s 停顿, got {elapsed:?}"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "不应有多余的长等待, got {elapsed:?}"
    );
}

// ---- is_error classification (pure logic, all branches, no subprocess) ----

#[test]
fn run_output_is_error_table() {
    let cases: &[(i32, &str, bool)] = &[
        (0, "", false),
        (0, "all good", false),
        (0, "reconnected fine", false),
        (1, "clean output", true),
        (255, "", true),
        (0, "error: device offline", true),
        (0, "java.lang.Exception: boom", true),
        (0, "operation failed", true),
        (0, "cannot connect to 1.2.3.4:5555", true),
        (0, "unknown command: foo", true),
        (0, "ERROR: uppercase still matches", true),
    ];
    for &(exit_code, text, want) in cases {
        let out = RunOutput {
            exit_code,
            text: text.to_string(),
        };
        assert_eq!(out.is_error(), want, "exit {exit_code}, text {text:?}");
    }
}

// ---- Compile-time Send bounds (required for tasks spawned across watch channels) ----

#[test]
fn futures_are_send() {
    fn check<F: std::future::Future + Send>(_: F) {}
    let adb = Adb::from_path(PathBuf::from("/dev/null"));
    check(adb.run(&[], Duration::ZERO));
    check(adb.run_split(&[], Duration::ZERO));
    check(adb.devices());
    check(adb.get_state(""));
    check(adb.shell_checked("", &[], Duration::ZERO));
    check(adb.connect_wifi(""));
    check(adb.restart_server());
}

// ---- detect probe chain (env -> PATH -> ~/.local/bin) ----

#[tokio::test]
async fn detect_env_var_wins() {
    let _guard = TEST_LOCK.lock().await;
    let script = TempScript::new("detect-env", "true");
    with_env(
        &[(
            "RUNST_ADB",
            Some(script.path().to_str().expect("utf8 temp path")),
        )],
        || {
            let adb = Adb::detect().expect("detect with RUNST_ADB set");
            let expected = script.path().to_path_buf();
            assert_eq!(adb.executable(), Some(&expected));
        },
    );
}

#[tokio::test]
async fn detect_probes_path_dirs() {
    let _guard = TEST_LOCK.lock().await;
    let dir = TempPath::unique("detect-path");
    plant_file(&dir.path().join("adb"));
    // Prepend fake dir to PATH while preserving system dirs so stray children still resolve shell tools.
    let fake_path = format!(
        "{}:/usr/bin:/bin",
        dir.path().to_str().expect("utf8 temp path")
    );
    with_env(
        &[("RUNST_ADB", None), ("PATH", Some(fake_path.as_str()))],
        || {
            let adb = Adb::detect().expect("detect via PATH");
            let expected = dir.path().join("adb");
            assert_eq!(adb.executable(), Some(&expected));
        },
    );
}

#[tokio::test]
async fn detect_env_missing_file_falls_through() {
    let _guard = TEST_LOCK.lock().await;
    let dir = TempPath::unique("detect-fall");
    plant_file(&dir.path().join("adb"));
    let fake_path = format!(
        "{}:/usr/bin:/bin",
        dir.path().to_str().expect("utf8 temp path")
    );
    with_env(
        &[
            ("RUNST_ADB", Some("/nonexistent-jr-adb-test/adb")),
            ("PATH", Some(fake_path.as_str())),
        ],
        || {
            let adb = Adb::detect().expect("env 坏路径应回落到 PATH");
            let expected = dir.path().join("adb");
            assert_eq!(adb.executable(), Some(&expected));
        },
    );
}

#[tokio::test]
async fn detect_falls_back_to_home_local_bin() {
    let _guard = TEST_LOCK.lock().await;
    let home = TempPath::unique("detect-home");
    plant_file(&home.path().join(".local/bin/adb"));
    let empty_path = TempPath::unique("detect-home-pathdir");
    with_env(
        &[
            ("RUNST_ADB", None),
            (
                "PATH",
                Some(empty_path.path().to_str().expect("utf8 temp path")),
            ),
            ("HOME", Some(home.path().to_str().expect("utf8 temp path"))),
        ],
        || {
            let adb = Adb::detect().expect("detect via ~/.local/bin");
            let expected = home.path().join(".local/bin/adb");
            assert_eq!(adb.executable(), Some(&expected));
        },
    );
}

#[tokio::test]
async fn unavailable_adb_returns_not_found_without_spawning() {
    let adb = Adb::unavailable();
    assert!(!adb.is_available());
    assert!(adb.executable().is_none());
    let err = adb
        .devices()
        .await
        .expect_err("unavailable adb must fail with ExecutableNotFound");
    assert!(matches!(err, Error::ExecutableNotFound), "got {err:?}");
}

#[tokio::test]
async fn detect_errors_when_nothing_found() {
    let _guard = TEST_LOCK.lock().await;
    let empty = TempPath::unique("detect-empty");
    with_env(
        &[
            ("RUNST_ADB", None),
            ("PATH", Some(empty.path().to_str().expect("utf8 temp path"))),
            ("HOME", Some(empty.path().to_str().expect("utf8 temp path"))),
        ],
        || {
            let result = Adb::detect();
            assert!(
                matches!(result, Err(Error::ExecutableNotFound)),
                "got {result:?}"
            );
        },
    );
}

#[test]
fn parse_mdns_services_classifies_kinds() {
    let text = "List of discovered mdns services\n\
                adb-ABC123-XYZ _adb-tls-connect._tcp. 192.168.1.50:37123\n\
                adb-ABC123-XYZ _adb-tls-pairing._tcp. 192.168.1.50:41234\n\
                adb-OLD _adb._tcp. 192.168.1.60:5555\n\
                bad-line\n";
    let services = parse_mdns_services(text);
    assert_eq!(services.len(), 3, "3 列行才解析: {services:?}");
    assert_eq!(services[0].kind, MdnsKind::Connect);
    assert_eq!(services[0].address, "192.168.1.50:37123");
    assert_eq!(services[1].kind, MdnsKind::Pairing);
    assert_eq!(services[2].kind, MdnsKind::Legacy);
}
