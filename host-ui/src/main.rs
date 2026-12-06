//! Bredvid for Windows: the tray app. It runs the bredvid-host server
//! in-process and shows its state in one window (frontend/) and the tray.
//! The command/event contract for the frontend is in plan/host-ui.md.

#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
#![cfg_attr(not(windows), allow(dead_code))]

mod logfile;
mod settings;
mod status;

#[cfg(windows)]
mod app;

#[cfg(windows)]
fn main() {
    // The elevated helper the server starts to change the Virtual Display
    // Driver's settings (`--vdd-add-mode WxH@HZ`, `--vdd-set-count N`). First,
    // so Tauri's single-instance plugin never hands it to the running app.
    if let Some(code) = bredvid_host::vdd::helper_exit_code() {
        std::process::exit(code);
    }
    app::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("Bredvid's tray app is Windows-only for now; run bredvid-host instead.");
    std::process::exit(1);
}
