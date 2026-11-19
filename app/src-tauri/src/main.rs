// Prevents additional console window on Windows in release, DO NOT REMOVE!!
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

// Tauri 2 标准双文件结构: main.rs 薄封装, 实际逻辑在 lib.rs (pub fn run)。
fn main() {
    app::run()
}
