//! Characterization tests for jr-registry: validation rules, backup rotation, and schema compatibility.
//! Behavioral baseline: `reference/webui/store.py` (`load`/`_norm_entry`/`save`/`next_port`) and
//! `reference/webui/adbtools.py:113-128` (pitfall #11 device identity policy).

use std::fs;

use super::*;
use tempfile::tempdir;

/// Fixture modeled after `reference/config/devices.json` (`huawei` omits optional fields to exercise defaults).
const SAMPLE: &str = r#"{
  "vivo": {
    "serial": "10CD9D0FR0001JD",
    "wifi": "192.168.1.137:5555",
    "port": 8765,
    "mode": "testprovider",
    "cadence": 131,
    "speed_kmh": 13.33,
    "face": "work/face/a.png",
    "jrdevice": ""
  },
  "huawei": {
    "serial": "MKB4C20611016287",
    "wifi": "192.168.1.173:5555",
    "port": 8766,
    "mode": "settings",
    "jrdevice": ""
  },
  "_说明": {"note": "元数据透传", "ports": [8765, 8766]}
}"#;

/// Minimal fully populated entry matching `store.py` `_norm_entry` output.
fn entry(serial: &str, port: u16) -> DeviceEntry {
    DeviceEntry {
        serial: serial.to_owned(),
        wifi: String::new(),
        port,
        mode: "testprovider".to_owned(),
        cadence: 131,
        speed_kmh: 13.33,
        face: String::new(),
        jrdevice: String::new(),
    }
}

/// Creates a temp directory populated with `devices.json`; caller must keep `TempDir` alive for assertions.
fn registry_with(text: &str) -> (tempfile::TempDir, Registry) {
    let dir = tempdir().expect("tempdir");
    let path = dir.path().join("devices.json");
    fs::write(&path, text).expect("write devices.json");
    let reg = Registry::at(path);
    (dir, reg)
}

/// Sorted list of filenames in the backup directory.
fn backup_names(reg: &Registry) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(reg.backup_dir())
        .expect("backup dir")
        .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

// ---------- load: valid documents and defaults ----------

#[test]
fn load_reads_valid_table() {
    let (_dir, reg) = registry_with(SAMPLE);
    let doc = reg.load().expect("load valid table");
    assert_eq!(doc.entries.len(), 2, "meta 键不计入 entries");
    let vivo = doc.get("vivo").expect("vivo");
    assert_eq!(vivo.serial, "10CD9D0FR0001JD");
    assert_eq!(vivo.port, 8765);
    assert_eq!(vivo.mode, "testprovider");
    assert_eq!(vivo.speed_kmh, 13.33);
    let huawei = doc.get("huawei").expect("huawei");
    assert_eq!(huawei.mode, "settings");
    assert_eq!(huawei.cadence, 131, "缺省字段补默认");
    assert_eq!(doc.meta.len(), 1);
}

#[test]
fn load_fills_defaults_for_missing_fields() {
    let (_dir, reg) = registry_with(r#"{"x": {"serial": "ABC", "port": 1}}"#);
    let e = reg.load().expect("load").get("x").expect("x").clone();
    assert_eq!(e.wifi, "");
    assert_eq!(e.mode, "testprovider");
    assert_eq!(e.cadence, 131);
    assert_eq!(e.speed_kmh, 13.33);
    assert_eq!(e.face, "");
    assert_eq!(e.jrdevice, "");
}

// ---------- load: validation failures ----------

#[test]
fn load_rejects_non_snake_case_alias() {
    for bad in ["Vivo", "1x", "a-b", "中文", ""] {
        let json = format!(r#"{{"{bad}": {{"serial": "S", "port": 1}}}}"#);
        let (_dir, reg) = registry_with(&json);
        let err = reg.load().expect_err(bad);
        assert!(
            matches!(&err, RegistryError::Invalid(m) if m.contains("must be ascii snake_case")),
            "alias {bad:?}: {err}"
        );
    }
}

#[test]
fn load_rejects_duplicate_ports() {
    let json = r#"{"a": {"serial": "S1", "port": 8765}, "b": {"serial": "S2", "port": 8765}}"#;
    let (_dir, reg) = registry_with(json);
    let err = reg.load().expect_err("duplicate ports");
    assert!(
        matches!(&err, RegistryError::Invalid(m) if m == "duplicate ports in registry"),
        "{err}"
    );
}

#[test]
fn load_errors_carry_alias_context() {
    // Whitespace-only serial passes serde deserialization and fails in normalize() with an [alias] prefix.
    let (_dir, reg) = registry_with(r#"{"x": {"serial": "  ", "port": 1}}"#);
    let err = reg.load().expect_err("blank serial");
    assert!(
        matches!(&err, RegistryError::Invalid(m) if m == "[x] serial required"),
        "{err}"
    );
}

#[test]
fn load_rejects_non_object_entry() {
    let (_dir, reg) = registry_with(r#"{"x": "oops"}"#);
    let err = reg.load().expect_err("string entry");
    assert!(
        matches!(&err, RegistryError::Invalid(m) if m.starts_with("[x] ")),
        "{err}"
    );
}

#[test]
fn load_non_object_root_is_invalid() {
    let (_dir, reg) = registry_with("[1, 2]");
    let err = reg.load().expect_err("array root");
    assert!(
        matches!(&err, RegistryError::Invalid(m) if m == "devices.json must be an object"),
        "{err}"
    );
}

#[test]
fn load_invalid_json_is_json_error() {
    let (_dir, reg) = registry_with("{not json");
    assert!(
        matches!(reg.load(), Err(RegistryError::Json(_))),
        "应为 JSON 解析错误"
    );
}

#[test]
fn load_missing_file_is_io_error() {
    let dir = tempdir().expect("tempdir");
    let reg = Registry::at(dir.path().join("devices.json"));
    assert!(matches!(reg.load(), Err(RegistryError::Io(_))));
}

// ---------- normalize ----------

#[test]
fn normalize_appends_default_wifi_port() {
    let e = DeviceEntry {
        wifi: "192.168.1.5".into(),
        ..entry("S", 1)
    };
    assert_eq!(e.normalize().expect("bare ip").wifi, "192.168.1.5:5555");
    let e = DeviceEntry {
        wifi: "1.2.3.4:5556".into(),
        ..entry("S", 1)
    };
    assert_eq!(e.normalize().expect("has port").wifi, "1.2.3.4:5556");
    let e = DeviceEntry {
        wifi: "  ".into(),
        ..entry("S", 1)
    };
    assert_eq!(e.normalize().expect("blank wifi").wifi, "");
}

#[test]
fn normalize_rejects_blank_serial_zero_port_bad_mode() {
    let err = entry("", 1).normalize().expect_err("blank serial");
    assert!(
        matches!(&err, RegistryError::Invalid(m) if m == "serial required"),
        "{err}"
    );
    let err = entry("S", 0).normalize().expect_err("zero port");
    assert!(
        matches!(&err, RegistryError::Invalid(m) if m == "port invalid: 0"),
        "{err}"
    );
    let e = DeviceEntry {
        mode: "bogus".into(),
        ..entry("S", 1)
    };
    let err = e.normalize().expect_err("bad mode");
    assert!(
        matches!(&err, RegistryError::Invalid(m)
            if m == "mode must be one of ('testprovider', 'settings', 'auto')"),
        "{err}"
    );
}

#[test]
fn normalize_accepts_mode_auto() {
    // Relaxed over store.py: joyrun_new_device.sh writes "auto".
    let e = DeviceEntry {
        mode: "auto".into(),
        ..entry("S", 1)
    };
    assert_eq!(e.normalize().expect("auto").mode, "auto");
}

#[test]
fn normalize_trims_fields() {
    let e = DeviceEntry {
        serial: "  S1  ".into(),
        wifi: " 192.168.1.5 ".into(),
        face: " f.png ".into(),
        jrdevice: " AAAA1111 ".into(),
        ..entry("placeholder", 1)
    };
    let e = e.normalize().expect("trim");
    assert_eq!(e.serial, "S1");
    assert_eq!(e.wifi, "192.168.1.5:5555");
    assert_eq!(e.face, "f.png");
    assert_eq!(e.jrdevice, "AAAA1111");
}

// ---------- metadata passthrough ----------

#[test]
fn meta_keys_pass_through_untouched() {
    let (_dir, reg) = registry_with(SAMPLE);
    let doc = reg.load().expect("load");
    assert_eq!(
        doc.meta,
        vec![(
            "_说明".to_owned(),
            serde_json::json!({"note": "元数据透传", "ports": [8765, 8766]})
        )]
    );
    reg.save(&doc).expect("save");
    let doc2 = reg.load().expect("reload");
    assert_eq!(doc2.meta, doc.meta, "meta 经落盘后原样保留");
}

// ---------- save: backup and rotation ----------

#[test]
fn save_creates_timestamped_backup() {
    let (_dir, reg) = registry_with(SAMPLE);
    reg.save(&reg.load().expect("load")).expect("save");
    let names = backup_names(&reg);
    assert_eq!(names.len(), 1, "{names:?}");
    assert!(names[0].starts_with(BAK_PREFIX), "{names:?}");
}

#[test]
fn save_rotates_backups_keeping_ten() {
    let (_dir, reg) = registry_with(SAMPLE);
    fs::create_dir_all(reg.backup_dir()).expect("mkdir backups");
    // Seed 11 older 10-digit Unix timestamps so lexicographic sort matches chronological order;
    // the newly written backup (~1.7e9) sorts strictly after all seeded entries.
    for i in 1_000_000_000u64..1_000_000_011 {
        fs::write(reg.backup_dir().join(format!("{BAK_PREFIX}{i}")), "old").expect("seed bak");
    }
    reg.save(&reg.load().expect("load")).expect("save");
    let names = backup_names(&reg);
    assert_eq!(names.len(), 10, "12 -> 10: {names:?}");
    assert!(
        !names.contains(&format!("{BAK_PREFIX}1000000000")),
        "{names:?}"
    );
    assert!(
        !names.contains(&format!("{BAK_PREFIX}1000000001")),
        "{names:?}"
    );
    assert!(
        names.contains(&format!("{BAK_PREFIX}1000000010")),
        "{names:?}"
    );
    let newest: u64 = names
        .last()
        .expect("nonempty")
        .trim_start_matches(BAK_PREFIX)
        .parse()
        .expect("unix stamp");
    assert!(newest > 1_000_000_010, "最新一份是本次备份: {names:?}");
}

#[test]
fn save_rejects_duplicate_ports_without_backup() {
    let (_dir, reg) = registry_with(SAMPLE);
    let mut doc = reg.load().expect("load");
    let mut e = doc.get("huawei").expect("huawei").clone();
    e.port = 8765; // collides with vivo
    doc.upsert("huawei", e).expect("upsert");
    let err = reg.save(&doc).expect_err("duplicate ports");
    assert!(
        matches!(&err, RegistryError::Invalid(m) if m == "duplicate ports in registry"),
        "{err}"
    );
    assert!(reg.load().is_ok(), "校验失败不落盘, 原文件完好");
    assert!(!reg.backup_dir().exists(), "未产生备份目录");
}

#[test]
fn save_without_existing_file_makes_no_backup() {
    let dir = tempdir().expect("tempdir");
    let reg = Registry::at(dir.path().join("devices.json"));
    let mut doc = RegistryDoc::default();
    doc.upsert("a", entry("S", 1)).expect("upsert");
    reg.save(&doc).expect("save");
    let names = backup_names(&reg);
    assert!(names.is_empty(), "{names:?}");
    assert!(reg.load().is_ok());
}

// ---------- save/load roundtrip ----------

#[test]
fn save_then_load_roundtrips_entries() {
    let (dir, reg) = registry_with(SAMPLE);
    let doc = reg.load().expect("load");
    reg.save(&doc).expect("save");
    let doc2 = reg.load().expect("reload");
    assert_eq!(doc.entries, doc2.entries);
    assert_eq!(doc.meta, doc2.meta);
    let text = fs::read_to_string(dir.path().join("devices.json")).expect("file text");
    assert!(text.ends_with('\n'), "末尾换行对齐 store.py");
}

#[test]
fn mode_auto_survives_roundtrip() {
    let (_dir, reg) = registry_with(r#"{"x": {"serial": "S", "port": 1, "mode": "auto"}}"#);
    let doc = reg.load().expect("load auto");
    assert_eq!(doc.get("x").expect("x").mode, "auto");
    reg.save(&doc).expect("save");
    assert_eq!(
        reg.load().expect("reload").get("x").expect("x").mode,
        "auto"
    );
}

// ---------- RegistryDoc ----------

#[test]
fn next_port_starts_at_8765_and_increments() {
    let mut doc = RegistryDoc::default();
    assert_eq!(
        doc.next_port(),
        8765,
        "store.py:104-109 max(used, default=8764)+1"
    );
    doc.upsert("a", entry("S", 8765)).expect("upsert");
    assert_eq!(doc.next_port(), 8766);
    doc.upsert("b", entry("S", 8766)).expect("upsert");
    assert_eq!(doc.next_port(), 8767);
}

#[test]
fn upsert_replaces_existing_alias() {
    let mut doc = RegistryDoc::default();
    doc.upsert("a", entry("S1", 1)).expect("first");
    doc.upsert("a", entry("S2", 2)).expect("second");
    assert_eq!(doc.entries.len(), 1, "覆盖而非追加");
    let e = doc.get("a").expect("a");
    assert_eq!(e.serial, "S2");
    assert_eq!(e.port, 2);
}

#[test]
fn upsert_rejects_invalid_alias() {
    let mut doc = RegistryDoc::default();
    let err = doc.upsert("Bad", entry("S", 1)).expect_err("bad alias");
    assert!(
        matches!(&err, RegistryError::Invalid(m) if m.contains("must be ascii snake_case")),
        "{err}"
    );
    assert!(doc.entries.is_empty(), "校验失败不写入");
}

// ---------- plan_device_identity (adbtools.py:113-128, pitfall #11) ----------

#[test]
fn plan_identity_keeps_device_value_over_registry() {
    let mut e = entry("S", 1);
    e.jrdevice = "AAAA1111BBBB2222".into();
    // Matching value -> Keep.
    assert_eq!(
        e.plan_device_identity("AAAA1111BBBB2222"),
        DeviceIdentityPlan::Keep {
            current: "AAAA1111BBBB2222".to_owned()
        }
    );
    // Mismatched value -> still Keep; never overwrite an existing device value.
    assert_eq!(
        e.plan_device_identity("CCCC3333DDDD4444"),
        DeviceIdentityPlan::Keep {
            current: "CCCC3333DDDD4444".to_owned()
        }
    );
}

#[test]
fn plan_identity_writes_only_when_device_empty_and_configured() {
    let mut e = entry("S", 1);
    e.jrdevice = "AAAA1111BBBB2222".into();
    assert_eq!(
        e.plan_device_identity(""),
        DeviceIdentityPlan::Write {
            value: "AAAA1111BBBB2222".to_owned()
        }
    );
    // "null" is treated as unset alongside empty strings (adbtools.py:119-120).
    assert_eq!(
        e.plan_device_identity("null"),
        DeviceIdentityPlan::Write {
            value: "AAAA1111BBBB2222".to_owned()
        }
    );
    e.jrdevice.clear();
    assert_eq!(e.plan_device_identity(""), DeviceIdentityPlan::Passthrough);
    assert_eq!(
        e.plan_device_identity("null"),
        DeviceIdentityPlan::Passthrough
    );
}
