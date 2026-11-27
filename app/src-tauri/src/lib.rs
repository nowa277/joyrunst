//! runst 桌面壳 (Tauri 2): 窗口宿主 + 文件对话框插件 + 托管 jr-server 生命周期。
//!
//! 职责边界: 壳只负责进程与窗口生命周期; 业务全部走 jr-server (127.0.0.1:8820,
//! RS `/api/*` 兼容面) — 前端与脚本共用同一 HTTP 代码路径。

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use tracing_subscriber::EnvFilter;

/// jr-server 监听端口 — 避开生产中 paceghost 的 8765-8767/8800 (pitfalls #R8)。
pub const JR_SERVER_PORT: u16 = 8820;

/// IPC 最小样例 command: 前端 `invoke("greet", { name })` 验证 Tauri IPC 链路。
#[tauri::command]
fn greet(name: &str) -> String {
    format!("你好, {name}! runst M1 桌面壳 (Tauri 2) 已就绪")
}

/// 保存文本文件 (GPX 导出) — 弹系统“另存为”对话框后写盘。
///
/// WebKitGTK 里 `a[download]` 的 blob 下载不会落盘 (无 download handler),
/// 所以桌面端导出必须走原生对话框; 浏览器 (trunk serve) 仍用 anchor 下载。
/// 返回 `Ok(None)` = 用户取消。
#[tauri::command]
async fn save_text_file(
    app: tauri::AppHandle,
    default_name: String,
    content: String,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let picked = app
        .dialog()
        .file()
        .set_file_name(&default_name)
        .add_filter("GPX", &["gpx"])
        .blocking_save_file();
    let Some(path) = picked else {
        return Ok(None);
    };
    let path = path
        .into_path()
        .map_err(|error| format!("保存路径无效: {error}"))?;
    std::fs::write(&path, content).map_err(|error| format!("写入失败: {error}"))?;
    Ok(Some(path.display().to_string()))
}

/// 运行时状态目录: `RUNST_HOME` → `~/.runst` (session/devices/face 的默认根)。
fn runst_dir() -> PathBuf {
    std::env::var_os("RUNST_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_owned());
            PathBuf::from(home).join(".runst")
        })
}

/// RS session 兼容状态文件位置: RUNST_STATE env → ~/.runst/session.json
/// (格式与 RS `~/.ios-location-controller/session-*.json` 一致, 可互相种子)。
fn state_path() -> PathBuf {
    std::env::var_os("RUNST_STATE")
        .map(PathBuf::from)
        .unwrap_or_else(|| runst_dir().join("session.json"))
}

/// 设备登记表: RUNST_REGISTRY env → ~/.runst/devices.json。
fn registry_path() -> PathBuf {
    std::env::var_os("RUNST_REGISTRY")
        .map(PathBuf::from)
        .unwrap_or_else(|| runst_dir().join("devices.json"))
}

/// 人脸源图目录: RUNST_FACE_DIR env → ~/.runst/face。
fn face_dir() -> PathBuf {
    std::env::var_os("RUNST_FACE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| runst_dir().join("face"))
}

/// 应用入口: 初始化日志 → 构建 Tauri Builder → setup 钩子内托管 jr-server。
pub fn run() {
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_writer(std::io::stdout)
        .try_init()
        .ok();

    tracing::info!(port = JR_SERVER_PORT, "runst 桌面壳启动 (Tauri 2)");

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![greet, save_text_file])
        .setup(|_app| {
            // adb 单一解析链失败 → 显式中止 (GUI 离开 adb 无法工作)
            let adb = Arc::new(
                jr_adb::Adb::detect()
                    .expect("adb not found: 安装 platform-tools 或设置 RUNST_ADB 指向可执行文件"),
            );
            let port = JR_SERVER_PORT;
            let path = state_path();
            // Fleet 的每设备 session 文件落在 `<状态目录>/session-<key>.json`。
            let state_dir = path.parent().map(Path::to_path_buf);
            if let Some(dir) = &state_dir
                && let Err(error) = std::fs::create_dir_all(dir)
            {
                tracing::warn!(error = %error, dir = %dir.display(), "状态目录创建失败, 会话文件可能不可持久化");
            }
            let registry = registry_path();
            let face = face_dir();
            tauri::async_runtime::spawn(async move {
                // Fleet::new / Discovery::spawn 内部是 tokio::spawn,
                // 必须在 tokio 运行时上下文里 — tauri::async_runtime::spawn
                // 的闭包即运行在 Tauri 托管的 tokio 运行时内 (setup 主线程不在)。
                let spawner: Arc<dyn jr_engine::ChannelSpawner> = Arc::new(jr_engine::RealSpawner);
                let fleet = jr_engine::Fleet::new(
                    spawner,
                    Arc::clone(&adb),
                    state_dir,
                    jr_engine::WatchdogPolicy::default(),
                );
                let state = jr_server::AppState::new(fleet, adb, registry, face);
                tracing::info!(port, "jr-server 已随桌面壳启动");
                match jr_server::serve(state, port).await {
                    Ok(()) => tracing::info!(port, "jr-server 已退出"),
                    Err(err) => tracing::error!(
                        error = %err,
                        port,
                        "jr-server 启动失败, 桌面端 API 不可用"
                    ),
                }
            });
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("runst 桌面壳运行失败");
}
