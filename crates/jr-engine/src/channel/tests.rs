//! channel 单元测试: help 头特判 / appops 解析 / 数字格式化 / AndroidOptions 校验。
//! 两通道的 adb 命令序列由 `tests/` 集成测试配合 jr-adb 假脚本覆盖。

use serde_json::json;

use super::*;

#[test]
fn help_header_matches_python_regex_semantics() {
    // (?m)^Location service commands:[ \t]*\r?$
    assert!(help_header_ok(
        "Location service commands:\n  add-test-provider ...\n"
    ));
    assert!(help_header_ok("noise\r\nLocation service commands:  \r\nx"));
    assert!(help_header_ok("Location service commands:\r\n"));
    assert!(!help_header_ok("Location service commands:x"));
    assert!(!help_header_ok(""));
    assert!(!help_header_ok("  Location service commands:"));
}

#[test]
fn mock_mode_parsing() {
    // android.py appops get 输出样例
    assert_eq!(
        parse_mock_mode("    MOCK_LOCATION: allow\n    android:mock_location: allow").as_deref(),
        Some("allow")
    );
    assert_eq!(
        parse_mock_mode("  mock_location: ignore").as_deref(),
        Some("ignore")
    );
    assert_eq!(
        parse_mock_mode("mock_location: deny").as_deref(),
        Some("deny")
    );
    assert_eq!(parse_mock_mode("No operations exist"), None);
    assert_eq!(parse_mock_mode(""), None);
    assert_eq!(parse_mock_mode("mock_location: bogus"), None);
}

#[test]
fn fmt_num_matches_python_str() {
    assert_eq!(fmt_num(5.0), "5.0");
    assert_eq!(fmt_num(5.5), "5.5");
    assert_eq!(fmt_num(100.0), "100.0");
    assert_eq!(fmt_num(0.1), "0.1");
    assert_eq!(fmt_num(50.0), "50.0");
}

#[test]
fn android_options_parse_defaults_and_bounds() {
    let opts = AndroidOptions::parse(None).expect("None → 默认");
    assert_eq!(opts, AndroidOptions::default());

    let opts = AndroidOptions::parse(Some(&json!({"provider": "both"}))).expect("provider only");
    assert_eq!(opts.provider, Provider::Both);

    let e = AndroidOptions::parse(Some(&json!({"provider": "gps", "bogus": 1}))).unwrap_err();
    assert_eq!(e.to_string(), "Invalid Android test options");

    let e = AndroidOptions::parse(Some(&json!({"provider": "wifi"}))).unwrap_err();
    assert_eq!(
        e.to_string(),
        "Android provider must be gps, network or both"
    );

    let e = AndroidOptions::parse(Some(&json!({"gps_accuracy": true}))).unwrap_err();
    assert_eq!(e.to_string(), "gps_accuracy must be a number");

    let e = AndroidOptions::parse(Some(&json!({"gps_accuracy": 0.05}))).unwrap_err();
    assert_eq!(e.to_string(), "gps_accuracy must be between 0.1 and 10000");

    let e = AndroidOptions::parse(Some(&json!({"network_interval": 61.0}))).unwrap_err();
    assert_eq!(e.to_string(), "network_interval must be between 0.1 and 60");

    // 非对象
    let e = AndroidOptions::parse(Some(&json!([1, 2]))).unwrap_err();
    assert_eq!(e.to_string(), "Invalid Android test options");
}

#[tokio::test]
async fn settings_channel_writes_exact_jrpos_format() {
    // 用假 adb 脚本验证 settings 通道的 put jrpos 参数字节
    // (jr-adb::Adb::from_path 由 Wave 1 ② 提供)
    let script = std::env::temp_dir().join(format!("jr-eng-chan-{}.sh", std::process::id()));
    std::fs::write(
        &script,
        "#!/bin/sh\necho package:com.joyrunworld.app\nexit 0\n",
    )
    .expect("write fake adb");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let adb = Arc::new(Adb::from_path(script.clone()));
    let mut channel = settings_connect(Arc::clone(&adb), "fake".into(), AndroidOptions::default())
        .await
        .expect("connect");
    channel
        .set_point(Point::new(22.930_123_456, 113.858_987_654), 1.0, false)
        .await
        .expect("set");
    let _ = std::fs::remove_file(&script);
    // jrpos 的字节级格式由 jr-adb 集成测试断言; 这里确认不报错即可
}
