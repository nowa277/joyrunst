//! Deviceless smoke-test HTTP server backed by `MockSpawner`.
//!
//! Exercises the full joyrunst HTTP surface against `protocol.md` §1 without a real device:
//! ```text
//! cargo run -p jr-server --example mock_server
//! # In another terminal:
//! curl -s http://127.0.0.1:8820/api/status
//! curl -s -XPOST http://127.0.0.1:8820/api/connect -H 'Content-Type: application/json' \
//!   -d '{"platform":"android","udid":"mock-device"}'
//! ```
//! Exit with Ctrl-C (server lifetime matches process lifetime).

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
        // Fleet::new/Discovery::spawn require an active tokio runtime context.
        let state_dir = std::env::temp_dir().join("jr-server-mock");
        if let Err(error) = std::fs::create_dir_all(&state_dir) {
            eprintln!("state dir unavailable: {error}");
            return;
        }
        // Clear any leftover session ledger from prior runs so startup recovery
        // in AppState::new does not try to reconnect stale mock sessions.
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
