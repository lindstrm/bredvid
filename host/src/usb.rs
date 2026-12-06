//! Plug and play over USB: watches adb for Android devices, forwards the
//! stream port over the cable (`adb reverse`) and opens the app on them.
//! Needs USB debugging on the device and adb on the PC.

use crate::log::say;
use std::collections::HashSet;
use std::io::ErrorKind;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

const APP: &str = "com.ninjakatt.bredvid/.MainActivity";
/// Intent extra telling the app where to connect; see MainActivity.
const EXTRA_HOST: &str = "com.ninjakatt.bredvid.HOST";
const POLL: Duration = Duration::from_millis(1500);

#[derive(Debug, PartialEq)]
pub struct Device {
    pub serial: String,
    /// `device`, `unauthorized`, `offline`, ...
    pub state: String,
    pub model: Option<String>,
}

impl Device {
    fn name(&self) -> &str {
        self.model.as_deref().unwrap_or(&self.serial)
    }
}

/// Parses `adb devices -l`.
pub fn parse_devices(out: &str) -> Vec<Device> {
    out.lines()
        .filter(|l| !l.starts_with("List of devices") && !l.starts_with('*'))
        .filter_map(|l| {
            let mut words = l.split_whitespace();
            let serial = words.next()?.to_string();
            let state = words.next()?.to_string();
            let model = words
                .find_map(|w| w.strip_prefix("model:"))
                .map(|m| m.replace('_', " "));
            Some(Device {
                serial,
                state,
                model,
            })
        })
        .collect()
}

/// Watches for devices in the background for as long as the host runs.
/// While `enabled` is false adb isn't run at all; devices plugged in when it
/// turns back on are connected on the next poll. The same goes for the time
/// another Windows user has the PC's screen (fast user switching): the host
/// refuses sessions then, so devices still plugged in when this user is back
/// are opened again.
pub fn watch(port: u16, enabled: Arc<AtomicBool>) {
    thread::spawn(move || {
        let adb = find_adb();
        let mut ready: HashSet<String> = HashSet::new();
        let mut warned: HashSet<String> = HashSet::new();
        loop {
            if !enabled.load(Ordering::Relaxed) || crate::idd::console_check().is_err() {
                ready.clear();
                warned.clear();
                thread::sleep(POLL);
                continue;
            }
            let list = match run(&adb, &["devices", "-l"]) {
                Ok(out) => parse_devices(&String::from_utf8_lossy(&out.stdout)),
                Err(e) if e.kind() == ErrorKind::NotFound => {
                    say(
                        "USB: adb not found, so plugging in a tablet won't connect by itself (winget install Google.PlatformTools)",
                    );
                    return;
                }
                Err(e) => {
                    say(format!("USB: adb failed: {e}"));
                    thread::sleep(POLL * 10);
                    continue;
                }
            };
            let present =
                |s: &String, state: &str| list.iter().any(|d| &d.serial == s && d.state == state);
            ready.retain(|s| present(s, "device"));
            warned.retain(|s| present(s, "unauthorized"));
            for d in &list {
                match d.state.as_str() {
                    "device" if ready.insert(d.serial.clone()) => match connect(&adb, d, port) {
                        Ok(()) => say(format!(
                            "USB: {} plugged in, opening Bredvid on it",
                            d.name()
                        )),
                        Err(e) => say(format!("USB: {}: {e}", d.name())),
                    },
                    "unauthorized" if warned.insert(d.serial.clone()) => say(format!(
                        "USB: {} is plugged in; allow USB debugging on its screen",
                        d.name()
                    )),
                    _ => {}
                }
            }
            thread::sleep(POLL);
        }
    });
}

/// Forwards the port over the cable and tells the app to connect through it.
fn connect(adb: &PathBuf, d: &Device, port: u16) -> Result<(), String> {
    let tcp = format!("tcp:{port}");
    let out = run(adb, &["-s", &d.serial, "reverse", &tcp, &tcp]).map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("adb reverse failed: {}", text(&out)));
    }
    let host = format!("127.0.0.1:{port}");
    let out = run(
        adb,
        &[
            "-s", &d.serial, "shell", "am", "start", "-n", APP, "--es", EXTRA_HOST, &host,
        ],
    )
    .map_err(|e| e.to_string())?;
    let said = text(&out);
    if said.contains("does not exist") {
        return Err("the Bredvid app isn't installed on it".into());
    }
    if !out.status.success() || said.contains("Error") {
        return Err(format!("couldn't open the app: {said}"));
    }
    Ok(())
}

fn run(adb: &PathBuf, args: &[&str]) -> std::io::Result<Output> {
    let mut cmd = Command::new(adb);
    cmd.args(args);
    // adb is a console program: started from the tray app (no console of its
    // own) every poll, Windows would flash a new console window for it each time.
    // Output is captured, so it never needs one.
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.output()
}

fn text(out: &Output) -> String {
    let mut s = String::from_utf8_lossy(&out.stdout).into_owned();
    s.push_str(&String::from_utf8_lossy(&out.stderr));
    s.trim().to_string()
}

/// adb next to this program (for a bundled copy), else the one on PATH.
fn find_adb() -> PathBuf {
    let name = if cfg!(windows) { "adb.exe" } else { "adb" };
    std::env::current_exe()
        .ok()
        .and_then(|exe| Some(exe.parent()?.join(name)))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_long_device_list() {
        let out = "\
* daemon not running; starting now at tcp:5037
* daemon started successfully
List of devices attached
R52N50ABCDE            device usb:1-1 product:gts6lwifixx model:SM_T860 device:gts6lwifi transport_id:1
39071FDJH00XYZ         unauthorized usb:1-2 transport_id:2

";
        assert_eq!(
            parse_devices(out),
            vec![
                Device {
                    serial: "R52N50ABCDE".into(),
                    state: "device".into(),
                    model: Some("SM T860".into()),
                },
                Device {
                    serial: "39071FDJH00XYZ".into(),
                    state: "unauthorized".into(),
                    model: None,
                },
            ]
        );
    }

    #[test]
    fn no_devices() {
        assert!(parse_devices("List of devices attached\n\n").is_empty());
    }
}
