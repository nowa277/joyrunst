//! 无设备全链路冒烟服务 — 用 MockSpawner 起真 HTTP, 供 curl/脚本对照 protocol.md §1。
//!
//! ```text
//! cargo run -p jr-server --example mock_server
//! # 另一个终端:
//! curl -s http://127.0.0.1:8820/api/status
//! curl -s -XPOST http://127.0.0.1:8820/api/connect -H 'Content-Type: application/json' \
//!   -d '{"platform":"android","udid":"mock-device"}'
//! ```
//! 退出: Ctrl-C (进程生命周期 = 服务生命周期)。

use std::{path::PathBuf, sync::Arc};

use jr_engine::{ChannelMode, ChannelSpawner, Fleet, WatchdogPolicy, mock::MockSpawner};

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
        .init();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async move {
        // Fleet::new/Discovery::spawn 需要 tokio runtime 上下文
        let state_dir = std::env::temp_dir().join("jr-server-mock");
        if let Err(error) = std::fs::create_dir_all(&state_dir) {
            eprintln!("state dir unavailable: {error}");
            return;
        }
        // 持久 temp 目录可能残留上次示例的会话台账; 删除以免启动恢复把 mock
        // 会话当成真机重连 (AppState::new 的恢复任务)。
        let _ = std::fs::remove_file(state_dir.join("fleet.json"));
        let spawner: Arc<dyn ChannelSpawner> = Arc::new(MockSpawner::new(ChannelMode::Settings));
        let adb = Arc::new(jr_adb::Adb::from_path(PathBuf::from("/nonexistent")));
        let fleet = Fleet::new(
            spawner,
            Arc::clone(&adb),
            Some(state_dir.clone()),
            WatchdogPolicy::default(),
        );
        let state = jr_server::AppState::new(
            fleet,
            adb,
            state_dir.join("devices.json"),
            state_dir.join("face"),
        );
        match jr_server::serve(state, 8820).await {
            Ok(()) => println!("mock server exited"),
            Err(err) => eprintln!("mock server failed: {err}"),
        }
    });
}
