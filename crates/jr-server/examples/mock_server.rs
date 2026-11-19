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

use jr_engine::{ChannelMode, DeviceActor, Discovery, mock::MockSpawner};

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::new("info"))
        .init();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("tokio runtime");
    rt.block_on(async move {
        // DeviceActor::spawn/Discovery::spawn 需要 tokio runtime 上下文
        let spawner = Arc::new(MockSpawner::new(ChannelMode::Settings));
        let adb = Arc::new(jr_adb::Adb::from_path(PathBuf::from("/nonexistent")));
        let handle = DeviceActor::spawn(spawner, adb, Discovery::offline(), None);
        match jr_server::serve(handle, 8820).await {
            Ok(()) => println!("mock server exited"),
            Err(err) => eprintln!("mock server failed: {err}"),
        }
    });
}
