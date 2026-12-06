//! The status snapshot the window draws from: `get_state()` returns it and
//! the "status" event carries it. The contract is written up in
//! plan/host-ui.md; frontend/fixtures/*.json are examples of it (and a test
//! below keeps them in step with these types).

use crate::settings::Settings;
use bredvid_host::display::Output;
use bredvid_host::identity::HostInfo;
use bredvid_host::pairing::{PairedDevice, PendingCode as HostPendingCode};
use bredvid_host::server::{SessionEnd, SessionInfo};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Status {
    pub host: HostInfo,
    /// Why the server isn't running (port 7373 in use, a damaged
    /// pairing.json); null while it runs. The app retries every few seconds.
    pub server_error: Option<String>,
    pub driver: Driver,
    /// Every display Windows has, in DXGI order.
    pub displays: Vec<Display>,
    /// The devices streaming now, in the order they started; each shows the
    /// display Bredvid's driver made for it (`SessionInfo::display`).
    pub sessions: Vec<SessionInfo>,
    /// How the last session ended (also one that never got to stream, e.g.
    /// no display driver), or null.
    pub last_end: Option<LastEnd>,
    /// Paired devices, most recently seen first.
    pub devices: Vec<Device>,
    /// The code to show while a device on the network is pairing, or null.
    pub pending_code: Option<PendingCode>,
    pub settings: Settings,
    /// Where bredvid.log is.
    pub log_path: String,
}

/// Bredvid's display driver. It makes a display for each device while it's
/// connected, so there's none to show while nobody is (`displays` has the
/// ones it made, `is_virtual`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Driver {
    /// Installed and running (its control interface is there).
    pub found: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Display {
    /// 1-based, in DXGI order (not Windows' "Identify" numbers).
    pub index: u32,
    /// The monitor's name ("LG ULTRAGEAR"); empty if Windows has none.
    pub name: String,
    pub device_name: String,
    /// Desktop coordinates: the primary display's corner is 0,0.
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    /// A display Bredvid's driver made for a connected device (EDID `BVD0001`).
    pub is_virtual: bool,
    /// The physical size in millimetres: the monitor's EDID, or for a display
    /// of Bredvid's what its device said; 0 if unknown. The desk draws a
    /// device to scale beside the monitors with it.
    pub width_mm: u32,
    pub height_mm: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Device {
    pub device_id: String,
    pub name: String,
    /// Unix seconds.
    pub paired_at: u64,
    pub last_seen: u64,
    /// It's one of the devices streaming now.
    pub connected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingCode {
    pub device: String,
    pub code: String,
    /// Seconds left when the snapshot was made.
    pub expires_in_s: u64,
}

impl From<HostPendingCode> for PendingCode {
    fn from(p: HostPendingCode) -> Self {
        Self {
            device: p.device,
            code: p.code,
            expires_in_s: p.expires_in.as_secs(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LastEnd {
    #[serde(flatten)]
    pub end: SessionEnd,
    /// Unix seconds.
    pub at: u64,
}

/// Everything a snapshot is made of.
pub struct Parts<'a> {
    pub host: HostInfo,
    pub server_error: Option<String>,
    /// [`bredvid_host::idd::installed`].
    pub driver_found: bool,
    pub outputs: &'a [Output],
    pub sessions: Vec<SessionInfo>,
    pub last_end: Option<LastEnd>,
    pub devices: Vec<PairedDevice>,
    pub pending_code: Option<HostPendingCode>,
    pub settings: Settings,
    pub log_path: String,
}

pub fn build(p: Parts) -> Status {
    let driver = Driver {
        found: p.driver_found,
    };
    let displays = p
        .outputs
        .iter()
        .zip(1..)
        .map(|(o, index)| {
            // The EDID of a display of Bredvid's has a made-up size; its
            // device says the real one.
            let (width_mm, height_mm) = if o.is_bredvid() {
                p.sessions
                    .iter()
                    .find(|s| s.display_id.as_deref() == Some(o.id()))
                    .map_or((0, 0), |s| (s.client_width_mm, s.client_height_mm))
            } else {
                (o.width_mm, o.height_mm)
            };
            Display {
                index,
                name: o.name.clone(),
                device_name: o.device_name.clone(),
                x: o.x,
                y: o.y,
                width: o.width,
                height: o.height,
                primary: o.primary,
                is_virtual: o.is_bredvid(),
                width_mm,
                height_mm,
            }
        })
        .collect();
    let devices = p
        .devices
        .into_iter()
        .map(|d| Device {
            connected: p.sessions.iter().any(|s| s.device_id == d.device_id),
            device_id: d.device_id,
            name: d.name,
            paired_at: d.paired_at,
            last_seen: d.last_seen,
        })
        .collect();
    // Windows can renumber a streaming display (\\.\DISPLAYn); its monitor
    // ID stays, so the desk keeps finding it.
    let mut sessions = p.sessions;
    for s in &mut sessions {
        if let Some(o) = s
            .display_id
            .as_deref()
            .and_then(|id| p.outputs.iter().find(|o| o.id() == id))
        {
            s.display = Some(o.device_name.clone());
        }
    }
    Status {
        host: p.host,
        server_error: p.server_error,
        driver,
        displays,
        sessions,
        last_end: p.last_end,
        devices,
        pending_code: p.pending_code.map(PendingCode::from),
        settings: p.settings,
        log_path: p.log_path,
    }
}

/// What the tray shows for a snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayLook {
    Idle,
    Streaming,
    Warning,
}

/// The tray's status line and icon: "Galaxy Tab S6 · USB · 60 fps",
/// "2 devices · Galaxy Tab S6, Pixel 10 Pro", "No display driver",
/// "Waiting for a device". (Every display is made at its device's size, so
/// there's no wrong-size line any more: if Windows shows it at another size,
/// the session ends with a message saying so.)
pub fn tray_line(s: &Status) -> (String, TrayLook) {
    if let Some(err) = &s.server_error {
        let short = if err.contains("in use") {
            "Port in use".to_string()
        } else {
            "Not running".to_string()
        };
        return (format!("{short} · open Bredvid"), TrayLook::Warning);
    }
    match &s.sessions[..] {
        [] => {}
        [session] => {
            let how = match session.transport {
                bredvid_host::server::Transport::Usb => "USB",
                bredvid_host::server::Transport::Wifi => "Wi-Fi",
            };
            return (
                format!("{} · {how} · {} fps", session.device, session.fps),
                TrayLook::Streaming,
            );
        }
        all => {
            let names: Vec<&str> = all.iter().map(|x| x.device.as_str()).collect();
            return (
                format!("{} devices · {}", all.len(), names.join(", ")),
                TrayLook::Streaming,
            );
        }
    }
    if !s.driver.found {
        return ("No display driver".into(), TrayLook::Warning);
    }
    if let Some(code) = &s.pending_code {
        return (
            format!("{} wants to pair: {}", code.device, code.code),
            TrayLook::Idle,
        );
    }
    ("Waiting for a device".into(), TrayLook::Idle)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    const FIXTURES: [&str; 7] = [
        "streaming",
        "two-devices",
        "wrong-size",
        "waiting",
        "nodriver",
        "pairing",
        "port-in-use",
    ];

    fn fixture(name: &str) -> (serde_json::Value, Status) {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("frontend/fixtures")
            .join(format!("{name}.json"));
        let text = std::fs::read_to_string(&path).unwrap();
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let status: Status = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("{name}.json doesn't match Status: {e}"));
        (value, status)
    }

    #[test]
    fn fixtures_match_the_snapshot_exactly() {
        for name in FIXTURES {
            let (value, status) = fixture(name);
            // Round-tripping catches fields the types don't have, and fields
            // the fixture leaves out.
            assert_eq!(
                serde_json::to_value(&status).unwrap(),
                value,
                "{name}.json differs from what the app would send"
            );
        }
    }

    #[test]
    fn tray_lines_for_each_fixture() {
        let lines: Vec<_> = FIXTURES
            .iter()
            .map(|n| {
                let (line, look) = tray_line(&fixture(n).1);
                format!("{n}: {line} ({look:?})")
            })
            .collect();
        assert_eq!(
            lines,
            [
                "streaming: Galaxy Tab S6 · USB · 60 fps (Streaming)",
                "two-devices: 2 devices · Galaxy Tab S6, Pixel 10 Pro (Streaming)",
                "wrong-size: Waiting for a device (Idle)",
                "waiting: Waiting for a device (Idle)",
                "nodriver: No display driver (Warning)",
                "pairing: Pixel 10 Pro wants to pair: 482913 (Idle)",
                "port-in-use: Port in use · open Bredvid (Warning)",
            ]
        );
    }

    #[test]
    fn builds_driver_displays_and_connected_flags() {
        let out = |n: u32, id: &str, x: i32, w: u32, h: u32| Output {
            adapter: 0,
            output: n,
            adapter_name: "NVIDIA GeForce RTX 4070 SUPER".into(),
            device_name: format!("\\\\.\\DISPLAY{}", n + 1),
            monitor_id: format!("MONITOR\\{id}\\{{4d36e96e}}\\0001"),
            name: if id == "GSM5B7F" {
                "LG ULTRAGEAR"
            } else {
                "Bredvid"
            }
            .into(),
            x,
            y: 0,
            width: w,
            height: h,
            primary: x == 0,
            // Bredvid's driver makes up a size near 96 DPI.
            width_mm: if id == "BVD0001" { 680 } else { 597 },
            height_mm: if id == "BVD0001" { 420 } else { 336 },
        };
        let outputs = [
            out(0, "GSM5B7F", 0, 2560, 1440),
            out(1, "GSM5B7F", 2560, 2560, 1440),
            out(2, "BVD0001", 5120, 2560, 1600),
            // Someone's own Virtual Display Driver display: just a display.
            out(3, "MTT1337", 7680, 1920, 1080),
        ];
        let device = |id: &str| PairedDevice {
            device_id: id.into(),
            name: id.into(),
            paired_at: 1,
            last_seen: 2,
        };
        let mut sessions = fixture("streaming").1.sessions;
        sessions[0].client_width_mm = 227;
        sessions[0].client_height_mm = 142;
        // Renumbered by Windows: found again by its monitor ID.
        sessions[0].display = Some("\\\\.\\DISPLAY11".into());
        sessions[0].display_id = Some(outputs[2].monitor_id.clone());
        let tab_id = sessions[0].device_id.clone();
        let parts = |outputs, sessions, driver_found| Parts {
            host: fixture("streaming").1.host,
            server_error: None,
            driver_found,
            outputs,
            sessions,
            last_end: None,
            devices: vec![device(&tab_id), device("other")],
            pending_code: None,
            settings: Settings::default(),
            log_path: "bredvid.log".into(),
        };
        let status = build(parts(&outputs, sessions.clone(), true));
        assert_eq!(status.driver, Driver { found: true });
        assert_eq!(
            status
                .displays
                .iter()
                .map(|d| (d.index, d.x, d.primary, d.is_virtual))
                .collect::<Vec<_>>(),
            [
                (1, 0, true, false),
                (2, 2560, false, false),
                (3, 5120, false, true),
                (4, 7680, false, false)
            ]
        );
        // Monitors by their EDID; the device's display by what it said.
        assert_eq!(
            status
                .displays
                .iter()
                .map(|d| (d.width_mm, d.height_mm))
                .collect::<Vec<_>>(),
            [(597, 336), (597, 336), (227, 142), (597, 336)]
        );
        assert_eq!(
            status
                .devices
                .iter()
                .map(|d| d.connected)
                .collect::<Vec<_>>(),
            [true, false]
        );
        assert_eq!(
            status.sessions[0].display.as_deref(),
            Some("\\\\.\\DISPLAY3")
        );
        // A display of Bredvid's without its session: its EDID's size is made up.
        let alone = build(parts(&outputs, vec![], true));
        assert_eq!(
            (alone.displays[2].width_mm, alone.displays[2].height_mm),
            (0, 0)
        );
        // Not installed: no display of its own anywhere, and the tray says so.
        let none = build(parts(&outputs[..2], vec![], false));
        assert!(!none.driver.found);
        assert!(none.displays.iter().all(|d| !d.is_virtual));
        assert_eq!(
            tray_line(&none),
            ("No display driver".into(), TrayLook::Warning)
        );
    }

    #[test]
    fn two_devices_are_both_connected_on_displays_of_their_own() {
        let s = fixture("two-devices").1;
        assert_eq!(s.sessions.len(), 2);
        assert!(s.devices.iter().all(|d| d.connected));
        for x in &s.sessions {
            let d = s
                .displays
                .iter()
                .find(|d| Some(&d.device_name) == x.display.as_ref())
                .unwrap();
            assert!(d.is_virtual);
            // Made at the device's own size.
            assert_eq!(
                (d.width, d.height, x.width, x.height),
                (
                    x.client_width,
                    x.client_height,
                    x.client_width,
                    x.client_height
                )
            );
        }
        // No display of Bredvid's waits idle: one per connected device.
        assert_eq!(s.displays.iter().filter(|d| d.is_virtual).count(), 2);
    }
}
