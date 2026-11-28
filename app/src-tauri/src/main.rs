// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// Standard Tauri 2 two-file layout: thin main.rs wrapper delegating to lib.rs (pub fn run).
fn main() {
    app::run()
}
