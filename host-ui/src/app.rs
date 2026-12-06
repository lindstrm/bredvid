//! The Tauri side (Windows only): window, tray, commands and events around
//! an in-process bredvid-host server.

use crate::logfile::LogFile;
use crate::settings::{self, Settings};
use crate::status::{self, LastEnd, Parts, Status, TrayLook};
use bredvid_host::server::{Config, Control, Event, OnEvent, Server, StreamSettings};
use bredvid_host::{display, identity, pairing};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::image::Image;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, State, WebviewWindowBuilder, WindowEvent, Wry};
use tauri_plugin_autostart::ManagerExt;

const WINDOW: &str = "main";
const TRAY: &str = "main";
/// The README's section on the display driver: what it needs, why Setup may
/// not be able to install it.
const DRIVER_HELP: &str = "https://github.com/lindstrm/bredvid#the-display-driver";
/// While the port is taken (say, by a console bredvid-host), try again this often.
const RETRY_BIND: Duration = Duration::from_secs(5);
/// Re-check displays, devices and the pending code this often.
const TICK: Duration = Duration::from_secs(2);
/// At most ~4 "status" events a second.
const THROTTLE: Duration = Duration::from_millis(250);

/// Extra Chromium arguments for the window, for diagnostics (e.g.
/// `--remote-debugging-port=9222`); see plan/host-ui.md.
const WEBVIEW_ARGS_ENV: &str = "BREDVID_WEBVIEW_ARGS";
/// wry's own default, which setting any arguments replaces.
const WEBVIEW_DEFAULT_ARGS: &str = "--disable-features=msWebOOUI,msPdfOOUI,msSmartScreenProtection";

const TRAY_IDLE: &[u8] = include_bytes!("../icons/tray-idle.png");
const TRAY_STREAMING: &[u8] = include_bytes!("../icons/tray-streaming.png");
const TRAY_WARNING: &[u8] = include_bytes!("../icons/tray-warning.png");

struct Args {
    /// Start in the tray (start with Windows uses this).
    minimized: bool,
    /// For testing next to a running host; the default is 7373.
    port: u16,
}

fn parse_args() -> Args {
    let mut args = Args {
        minimized: false,
        port: bredvid_host::protocol::DEFAULT_PORT,
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--minimized" => args.minimized = true,
            "--port" => {
                if let Some(p) = it.next().and_then(|p| p.parse().ok()) {
                    args.port = p;
                }
            }
            _ => {}
        }
    }
    args
}

/// Everything the commands, the event callback and the helper threads share.
struct Shared {
    port: u16,
    log: Option<Arc<LogFile>>,
    log_path: PathBuf,
    settings_path: Option<PathBuf>,
    inner: Mutex<Inner>,
    /// Pokes the status emitter (see [`emitter`]).
    notify: Mutex<Sender<()>>,
}

struct Inner {
    settings: Settings,
    server_error: Option<String>,
    control: Option<Control>,
    last_end: Option<LastEnd>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl Shared {
    fn log(&self, line: &str) {
        if let Some(log) = &self.log {
            log.write(line);
        }
    }

    fn control(&self) -> Option<Control> {
        lock(&self.inner).control.clone()
    }

    /// Something changed: the emitter sends a fresh "status" soon.
    fn changed(&self) {
        let _ = lock(&self.notify).send(());
    }

    /// A full snapshot, read fresh (displays, addresses, devices, code).
    fn snapshot(&self) -> Status {
        // Copy out of the lock first: the pairing store has its own lock, and
        // server threads may hold that one while calling into on_event.
        let (settings, server_error, control, last_end) = {
            let inner = lock(&self.inner);
            (
                inner.settings,
                inner.server_error.clone(),
                inner.control.clone(),
                inner.last_end.clone(),
            )
        };
        let (devices, pending_code, sessions) = match &control {
            Some(c) => {
                let pairing = c.pairing();
                (pairing.devices(), pairing.pending_code(), c.sessions())
            }
            None => (Vec::new(), None, Vec::new()),
        };
        let outputs = display::outputs().unwrap_or_default();
        status::build(Parts {
            host: identity::host_info(self.port),
            server_error,
            driver_found: bredvid_host::idd::installed(),
            outputs: &outputs,
            sessions,
            last_end,
            devices,
            pending_code,
            settings,
            log_path: self.log_path.display().to_string(),
        })
    }
}

/// The tray menu items that change.
struct TrayItems {
    status: MenuItem<Wry>,
    disconnect: MenuItem<Wry>,
}

#[derive(Clone, Serialize)]
struct PairRequestPayload {
    device: String,
    code: String,
    expires_in_s: u64,
}

#[derive(Clone, Serialize)]
struct PairedPayload {
    device: String,
}

pub fn run() {
    let args = parse_args();
    tauri::Builder::default()
        // First: a second launch only shows this one's window.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_window(app)
        }))
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .args(["--minimized"])
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            get_state,
            disconnect,
            forget_device,
            set_settings,
            move_display,
            open_display_settings,
            open_log,
            open_driver_help,
            quit
        ])
        .on_window_event(|window, event| {
            // Closing the window hides it; Quit is in the tray menu.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .setup(move |app| {
            setup(app.handle(), &args)?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("Bredvid couldn't start its window");
}

fn setup(app: &AppHandle, args: &Args) -> Result<(), Box<dyn std::error::Error>> {
    // %APPDATA%\Bredvid, where pairing.json lives.
    let dir = pairing::default_path()
        .and_then(|p| p.parent().map(PathBuf::from))
        .or_else(|| app.path().app_data_dir().ok())
        .unwrap_or_else(|| PathBuf::from("."));
    let log_path = dir.join("bredvid.log");
    let log = LogFile::open(log_path.clone()).ok().map(Arc::new);
    if let Some(log) = &log {
        let sink = log.clone();
        bredvid_host::log::set_sink(Arc::new(move |line| sink.write(line)));
    }
    let settings_path = settings::default_path();
    let (settings, problem) = match &settings_path {
        Some(p) => settings::load(p),
        None => (Settings::default(), None),
    };

    let (notify, poked) = mpsc::channel();
    let shared = Arc::new(Shared {
        port: args.port,
        log,
        log_path,
        settings_path,
        inner: Mutex::new(Inner {
            settings,
            server_error: None,
            control: None,
            last_end: None,
        }),
        notify: Mutex::new(notify),
    });
    shared.log(&format!(
        "Bredvid {} starting (port {}{})",
        env!("CARGO_PKG_VERSION"),
        args.port,
        if args.minimized { ", in the tray" } else { "" }
    ));
    if let Some(problem) = problem {
        shared.log(&problem);
    }
    app.manage(shared.clone());

    // The window comes from tauri.conf.json ("create": false), built here so
    // diagnostics can add browser arguments.
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|w| w.label == WINDOW)
        .ok_or("tauri.conf.json has no main window")?
        .clone();
    let mut window = WebviewWindowBuilder::from_config(app, &config)?;
    if let Ok(extra) = std::env::var(WEBVIEW_ARGS_ENV) {
        window = window.additional_browser_args(&format!("{WEBVIEW_DEFAULT_ARGS} {extra}"));
    }
    window.build()?;

    build_tray(app)?;
    if let Err(e) = sync_autostart(app, settings.start_with_windows) {
        shared.log(&format!("start with Windows: {e}"));
    }

    {
        let (app, shared) = (app.clone(), shared.clone());
        thread::spawn(move || emitter(&app, &shared, &poked));
    }
    {
        let shared = shared.clone();
        thread::spawn(move || {
            loop {
                thread::sleep(TICK);
                shared.changed();
            }
        });
    }
    start_server(app.clone(), shared.clone());
    shared.changed();

    if !args.minimized {
        show_window(app);
    }
    Ok(())
}

/// Binds the server (retrying while the port is taken) and serves forever.
fn start_server(app: AppHandle, shared: Arc<Shared>) {
    thread::spawn(move || {
        loop {
            let config = Config {
                port: shared.port,
                ..Config::default()
            };
            match Server::bind(config, on_event(app.clone(), shared.clone())) {
                Ok(server) => {
                    let control = server.control();
                    apply(&control, &lock(&shared.inner).settings);
                    {
                        let mut inner = lock(&shared.inner);
                        inner.control = Some(control);
                        inner.server_error = None;
                    }
                    shared.changed();
                    server.serve();
                    return;
                }
                Err(e) => {
                    let new = lock(&shared.inner).server_error.as_deref() != Some(e.as_str());
                    if new {
                        shared.log(&format!("can't start the server: {e}"));
                        lock(&shared.inner).server_error = Some(e);
                        shared.changed();
                    }
                    thread::sleep(RETRY_BIND);
                }
            }
        }
    });
}

/// Settings the server reads per session (bitrate, fps), and the USB switch.
fn apply(control: &Control, s: &Settings) {
    control.set_settings(StreamSettings {
        bitrate_kbps: s.bitrate_kbps,
        fps: s.fps,
    });
    control.set_usb_enabled(s.connect_on_usb);
}

/// The server's callback: log, update state, forward to the window.
fn on_event(app: AppHandle, shared: Arc<Shared>) -> OnEvent {
    Arc::new(move |event: Event| match event {
        Event::Log(line) => shared.log(&line),
        Event::PairRequest {
            device,
            code,
            expires_in,
        } => {
            shared.log(&format!(
                "{device} wants to pair: enter {code} on it (valid for {} s)",
                expires_in.as_secs()
            ));
            let _ = app.emit(
                "pair-request",
                PairRequestPayload {
                    device,
                    code,
                    expires_in_s: expires_in.as_secs(),
                },
            );
            // The code has to be seen, even when the window is in the tray.
            show_window(&app);
            shared.changed();
        }
        Event::Paired { device } => {
            shared.log(&format!("{device} is paired"));
            let _ = app.emit("paired", PairedPayload { device });
            shared.changed();
        }
        Event::SessionStarted(_) | Event::SessionUpdated(_) => shared.changed(),
        Event::SessionEnded(end) => {
            lock(&shared.inner).last_end = Some(LastEnd {
                end,
                at: unix_now(),
            });
            shared.changed();
        }
        Event::Stats(stats) => {
            let _ = app.emit("stats", stats);
        }
    })
}

/// Sends "status" when the snapshot changed, at most every [`THROTTLE`], and
/// keeps the tray in step.
fn emitter(app: &AppHandle, shared: &Shared, poked: &Receiver<()>) {
    let mut last: Option<serde_json::Value> = None;
    while poked.recv().is_ok() {
        while poked.try_recv().is_ok() {}
        let snapshot = shared.snapshot();
        // The countdown alone isn't a change; the window counts down itself.
        let mut key = serde_json::to_value(&snapshot).unwrap_or_default();
        if let Some(code) = key.get_mut("pending_code").and_then(|c| c.as_object_mut()) {
            code.remove("expires_in_s");
        }
        if last.as_ref() != Some(&key) {
            update_tray(app, &snapshot);
            let _ = app.emit("status", &snapshot);
            last = Some(key);
        }
        thread::sleep(THROTTLE);
    }
}

fn tray_icon(look: TrayLook) -> Option<Image<'static>> {
    let bytes = match look {
        TrayLook::Idle => TRAY_IDLE,
        TrayLook::Streaming => TRAY_STREAMING,
        TrayLook::Warning => TRAY_WARNING,
    };
    Image::from_bytes(bytes).ok()
}

fn build_tray(app: &AppHandle) -> tauri::Result<()> {
    let status = MenuItem::with_id(app, "status", "Waiting for a device", false, None::<&str>)?;
    let disconnect = MenuItem::with_id(app, "disconnect", "Disconnect", false, None::<&str>)?;
    let open = MenuItem::with_id(app, "open", "Open Bredvid", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let separator = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&status, &separator, &disconnect, &open, &quit])?;
    let mut tray = TrayIconBuilder::with_id(TRAY)
        .tooltip("Bredvid")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "disconnect" => {
                if let Some(c) = app.state::<Arc<Shared>>().control() {
                    c.disconnect();
                }
            }
            "open" => show_window(app),
            "quit" => quit_app(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(tray.app_handle());
            }
        });
    if let Some(icon) = tray_icon(TrayLook::Idle) {
        tray = tray.icon(icon);
    }
    tray.build(app)?;
    app.manage(TrayItems { status, disconnect });
    Ok(())
}

fn update_tray(app: &AppHandle, snapshot: &Status) {
    let (line, look) = status::tray_line(snapshot);
    if let Some(items) = app.try_state::<TrayItems>() {
        let _ = items.status.set_text(&line);
        // Per device it's in the window; the tray ends them all.
        let _ = items.disconnect.set_text(if snapshot.sessions.len() > 1 {
            "Disconnect all"
        } else {
            "Disconnect"
        });
        let _ = items.disconnect.set_enabled(!snapshot.sessions.is_empty());
    }
    if let Some(tray) = app.tray_by_id(TRAY) {
        let _ = tray.set_icon(tray_icon(look));
        let _ = tray.set_tooltip(Some(format!("Bredvid · {line}")));
    }
}

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(WINDOW) {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

/// Tells every streaming device first (CLOSE, so none reconnects), then exits.
fn quit_app(app: &AppHandle) {
    let shared = app.state::<Arc<Shared>>();
    if let Some(c) = shared.control()
        && c.disconnect()
    {
        c.wait_idle(Duration::from_millis(800));
    }
    shared.log("quitting");
    app.exit(0);
}

fn sync_autostart(app: &AppHandle, want: bool) -> Result<(), String> {
    let launcher = app.autolaunch();
    let on = launcher.is_enabled().unwrap_or(false);
    let result = if want {
        // Also re-registers the current path if the exe moved.
        launcher.enable()
    } else if on {
        launcher.disable()
    } else {
        Ok(())
    };
    result.map_err(|e| e.to_string())
}

/// Opens a URL, a file or an ms-settings: page the way Explorer would.
fn shell_open(target: &str) -> Result<(), String> {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, PCWSTR, w};
    let file = HSTRING::from(target);
    let result = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &file,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecute returns a value above 32 on success.
    let code = result.0 as isize;
    if code > 32 {
        Ok(())
    } else {
        Err(format!("Windows couldn't open {target} (error {code})"))
    }
}

// ---- Commands (documented in plan/host-ui.md). Arguments are snake_case. ----

/// The full status snapshot.
#[tauri::command(rename_all = "snake_case")]
fn get_state(shared: State<'_, Arc<Shared>>) -> Status {
    shared.snapshot()
}

/// Ends `device_id`'s stream, or every stream without one (each device gets
/// CLOSE and doesn't reconnect). false if nothing (that device) was
/// streaming or the server isn't running.
#[tauri::command(rename_all = "snake_case")]
fn disconnect(shared: State<'_, Arc<Shared>>, device_id: Option<String>) -> bool {
    let done = shared.control().is_some_and(|c| match &device_id {
        Some(id) => c.disconnect_device(id),
        None => c.disconnect(),
    });
    shared.changed();
    done
}

/// Unpairs a device (and ends its stream if it's the one running). false if
/// it wasn't paired.
#[tauri::command(rename_all = "snake_case")]
fn forget_device(shared: State<'_, Arc<Shared>>, device_id: String) -> Result<bool, String> {
    let control = shared
        .control()
        .ok_or("Bredvid isn't running its server, so there's nothing to forget")?;
    let removed = control.forget(&device_id);
    shared.changed();
    removed
}

/// Saves and applies the settings; returns what was stored (numbers are
/// clamped). Bitrate, fps and resolution matching apply from the next session on.
#[tauri::command(rename_all = "snake_case")]
fn set_settings(
    app: AppHandle,
    shared: State<'_, Arc<Shared>>,
    settings: Settings,
) -> Result<Settings, String> {
    let mut s = settings.sanitized();
    let autostart = sync_autostart(&app, s.start_with_windows);
    if autostart.is_err() {
        s.start_with_windows = app.autolaunch().is_enabled().unwrap_or(false);
    }
    lock(&shared.inner).settings = s;
    if let Some(c) = shared.control() {
        apply(&c, &s);
    }
    let saved = match &shared.settings_path {
        Some(path) => settings::save(path, &s),
        None => Err("no folder for settings (APPDATA isn't set)".into()),
    };
    shared.changed();
    autostart.map_err(|e| format!("start with Windows: {e}"))?;
    saved?;
    Ok(s)
}

/// Moves display `device_name` (`\\.\DISPLAY11`) to `x`,`y` on the Windows
/// desktop, as dragging it in Windows display settings does; Windows keeps
/// the arrangement for this set of displays.
#[tauri::command(rename_all = "snake_case")]
fn move_display(
    shared: State<'_, Arc<Shared>>,
    device_name: String,
    x: i32,
    y: i32,
) -> Result<(), String> {
    let moved = display::set_position(&device_name, x, y);
    shared.log(&match &moved {
        Ok(()) => format!("moved {device_name} to {x},{y}"),
        Err(e) => format!("couldn't move {device_name} to {x},{y}: {e}"),
    });
    shared.changed();
    moved
}

#[tauri::command(rename_all = "snake_case")]
fn open_display_settings() -> Result<(), String> {
    shell_open("ms-settings:display")
}

#[tauri::command(rename_all = "snake_case")]
fn open_log(shared: State<'_, Arc<Shared>>) -> Result<(), String> {
    shell_open(&shared.log_path.display().to_string())
}

#[tauri::command(rename_all = "snake_case")]
fn open_driver_help() -> Result<(), String> {
    shell_open(DRIVER_HELP)
}

#[tauri::command(rename_all = "snake_case")]
fn quit(app: AppHandle) {
    quit_app(&app);
}
