//! joyrunst desktop shell (Tauri 2): native window host, file-dialog plugin,
//! and managed `jr-server` lifecycle.
//!
//! Boundary: this shell owns only process and window lifecycle; all domain
//! operations go through `jr-server` (`127.0.0.1:8820`, Route Studio `/api/*`
//! compatible surface) so the GUI and CLI scripts share one HTTP code path.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use tracing_subscriber::EnvFilter;

/// Listening port for `jr-server` (kept clear of 8765-8767 and 8800).
pub const JR_SERVER_PORT: u16 = 8820;

/// Minimal IPC health-check command (`invoke("greet", { name })`).
#[tauri::command]
fn greet(name: &str) -> String {
    format!("Hello, {name}! joyrunst desktop shell (Tauri 2) is ready")
}

/// Saves a text payload (GPX export) via the native OS Save As dialog.
///
/// WebKitGTK ignores `a[download]` blob downloads because no download handler
/// is attached, so desktop exports must go through the native dialog while
/// browser dev mode (`trunk serve`) uses the anchor download fallback.
/// Returns `Ok(None)` when the user cancels the dialog.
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
        .map_err(|error| format!("Invalid save path: {error}"))?;
    std::fs::write(&path, content).map_err(|error| format!("Failed to write file: {error}"))?;
    Ok(Some(path.display().to_string()))
}

/// Resolves an environment path override, preferring the `JOYRUNST_*` name and
/// falling back to the legacy `RUNST_*` variable.
fn env_path(primary: &str, legacy: &str) -> Option<PathBuf> {
    std::env::var_os(primary)
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os(legacy).filter(|v| !v.is_empty()))
        .map(PathBuf::from)
}

/// Runtime state root: `JOYRUNST_HOME` / `RUNST_HOME`, else `~/.joyrunst`
/// (falling back to `~/.runst` if it already exists and `~/.joyrunst` does not,
/// so existing user data is never orphaned).
fn joyrunst_dir() -> PathBuf {
    env_path("JOYRUNST_HOME", "RUNST_HOME").unwrap_or_else(|| {
        let home = PathBuf::from(
            std::env::var("HOME")
                .or_else(|_| std::env::var("USERPROFILE"))
                .unwrap_or_else(|_| ".".to_owned()),
        );
        let primary = home.join(".joyrunst");
        let legacy = home.join(".runst");
        if primary.exists() || !legacy.exists() {
            primary
        } else {
            legacy
        }
    })
}

/// Session state path (`JOYRUNST_STATE` / `RUNST_STATE` -> `<home>/session.json`).
/// Compatible with Route Studio's `~/.ios-location-controller/session-*.json` schema.
fn state_path() -> PathBuf {
    env_path("JOYRUNST_STATE", "RUNST_STATE").unwrap_or_else(|| joyrunst_dir().join("session.json"))
}

/// Device registry file (`JOYRUNST_REGISTRY` / `RUNST_REGISTRY` -> `<home>/devices.json`).
fn registry_path() -> PathBuf {
    env_path("JOYRUNST_REGISTRY", "RUNST_REGISTRY")
        .unwrap_or_else(|| joyrunst_dir().join("devices.json"))
}

/// Face source-image directory (`JOYRUNST_FACE_DIR` / `RUNST_FACE_DIR` -> `<home>/face`).
fn face_dir() -> PathBuf {
    env_path("JOYRUNST_FACE_DIR", "RUNST_FACE_DIR").unwrap_or_else(|| joyrunst_dir().join("face"))
}

/// Application entry point: initializes tracing, builds the Tauri runtime, and
/// spawns `jr-server` inside the setup hook.
pub fn run() {
    let env_filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(env_filter)
        .with_writer(std::io::stdout)
        .try_init()
        .ok();

    tracing::info!(
        port = JR_SERVER_PORT,
        "joyrunst desktop shell starting (Tauri 2)"
    );

    let result = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .invoke_handler(tauri::generate_handler![greet, save_text_file])
        .setup(|app| {
            use tauri_plugin_dialog::{DialogExt, MessageDialogKind};
            let adb = match jr_adb::Adb::detect() {
                Ok(adb) => Arc::new(adb),
                Err(error) => {
                    // Run in offline mode so the UI renders and maps/GPX/registry stay usable,
                    // while leaving saved fleet ledgers untouched until ADB is available.
                    tracing::error!(%error, "ADB not found; starting in offline mode");
                    app.dialog()
                        .message(
                            "Android Debug Bridge (ADB) was not found. Device features are unavailable.\n\n\
                             Reinstall joyrunst with the complete Windows installer, or install Android \
                             Platform-Tools and add it to PATH. You can also set JOYRUNST_ADB to adb.exe. \
                             Restart joyrunst after fixing the installation.",
                        )
                        .title("joyrunst - ADB not found")
                        .kind(MessageDialogKind::Warning)
                        .show(|_| {});
                    Arc::new(jr_adb::Adb::unavailable())
                }
            };
            let port = JR_SERVER_PORT;
            let path = state_path();
            // Per-device Fleet snapshots live at `<state_dir>/session-<key>.json`.
            let state_dir = path.parent().map(Path::to_path_buf);
            if adb.is_available()
                && let Some(dir) = &state_dir
                && let Err(error) = std::fs::create_dir_all(dir)
            {
                tracing::warn!(
                    error = %error,
                    dir = %dir.display(),
                    "Failed to create state directory; session persistence may fail"
                );
            }
            let registry = registry_path();
            let face = face_dir();
            let app_handle = app.handle().clone();
            tauri::async_runtime::spawn(async move {
                // Fleet::new and Discovery::spawn call tokio::spawn internally, so they
                // must run inside Tauri's managed tokio runtime rather than the sync setup thread.
                let spawner: Arc<dyn jr_engine::ChannelSpawner> = Arc::new(jr_engine::RealSpawner);
                let fleet = if adb.is_available() {
                    jr_engine::Fleet::new(
                        spawner,
                        Arc::clone(&adb),
                        state_dir,
                        jr_engine::WatchdogPolicy::default(),
                    )
                } else {
                    jr_engine::Fleet::new_offline(
                        spawner,
                        Arc::clone(&adb),
                        jr_engine::WatchdogPolicy::default(),
                    )
                };
                let state = jr_server::AppState::new(fleet, adb, registry, face);
                tracing::info!(port, "jr-server started with desktop shell");
                match jr_server::serve(state, port).await {
                    Ok(()) => tracing::info!(port, "jr-server exited"),
                    Err(err) => {
                        tracing::error!(
                            error = %err,
                            port,
                            "jr-server failed to start; desktop API unavailable"
                        );
                        let exit_handle = app_handle.clone();
                        app_handle
                            .dialog()
                            .message(format!(
                                "Local backend failed to bind 127.0.0.1:{port}: {err}\n\n\
                                 Check whether another joyrunst instance or process is already using port {port}."
                            ))
                            .title("joyrunst - Backend error")
                            .kind(MessageDialogKind::Error)
                            .show(move |_| {
                                exit_handle.exit(1);
                            });
                    }
                }
            });
            Ok(())
        })
        .run(tauri::generate_context!());

    if let Err(error) = result {
        tracing::error!(%error, "joyrunst desktop shell failed to start");
        #[cfg(windows)]
        {
            // Windows release builds have no console; surface WebView2 and other
            // Tauri initialization errors instead of exiting silently.
            let message = format!(
                "joyrunst could not start: {error}\n\n\
                 Check that Microsoft Edge WebView2 Runtime is installed, \
                 or reinstall joyrunst with the complete installer."
            );
            rfd::MessageDialog::new()
                .set_title("joyrunst - Startup error")
                .set_description(&message)
                .set_level(rfd::MessageLevel::Error)
                .show();
        }
        #[cfg(not(windows))]
        eprintln!("joyrunst desktop shell failed to start: {error}");
    }
}
