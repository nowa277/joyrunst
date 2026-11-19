//! runst 桌面壳 (Tauri 2): 窗口宿主 + 文件对话框插件 + 托管 jr-server 生命周期。
//!
//! 职责边界: 壳只负责进程与窗口生命周期; 业务全部走 jr-server (127.0.0.1:8820,
//! RS `/api/*` 兼容面) — 前端与脚本共用同一 HTTP 代码路径。

use std::{path::PathBuf, sync::Arc};

use tracing_subscriber::EnvFilter;

/// jr-server 监听端口 — 避开生产中 paceghost 的 8765-8767/8800 (pitfalls #R8)。
pub const JR_SERVER_PORT: u16 = 8820;

/// IPC 最小样例 command: 前端 `invoke("greet", { name })` 验证 Tauri IPC 链路。
#[tauri::command]
fn greet(name: &str) -> String {
    format!("你好, {name}! runst M1 桌面壳 (Tauri 2) 已就绪")
}

/// RS session 兼容状态文件位置: RUNST_STATE env → ~/.runst/session.json
/// (格式与 RS `~/.ios-location-controller/session-*.json` 一致, 可互相种子)。
fn state_path() -> PathBuf {
    std::env::var_os("RUNST_STATE")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let home = std::env::var("HOME").unwrap_or_else(|_| ".".to_owned());
            PathBuf::from(home).join(".runst").join("session.json")
        })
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
        .invoke_handler(tauri::generate_handler![greet])
        .setup(|_app| {
            // adb 单一解析链失败 → 显式中止 (GUI 离开 adb 无法工作)
            let adb = Arc::new(
                jr_adb::Adb::detect()
                    .expect("adb not found: 安装 platform-tools 或设置 RUNST_ADB 指向可执行文件"),
            );
            let port = JR_SERVER_PORT;
            let path = state_path();
            tauri::async_runtime::spawn(async move {
                // DeviceActor::spawn / Discovery::spawn 内部是 tokio::spawn,
                // 必须 run 在 tokio 运行时上下文里 — tauri::async_runtime::spawn
                // 的闭包即运行在 Tauri 托管的 tokio 运行时内 (setup 主线程不在)。
                let discovery = jr_engine::Discovery::spawn(Arc::clone(&adb));
                let spawner: Arc<dyn jr_engine::ChannelSpawner> =
                    Arc::new(jr_engine::RealSpawner);
                let handle =
                    jr_engine::DeviceActor::spawn(spawner, Arc::clone(&adb), discovery, Some(path));
                tracing::info!(port, "jr-server 已随桌面壳启动");
                match jr_server::serve(handle, port).await {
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
