//! The displays Windows has: for `--list` and `--output`, the desk layout in
//! the tray app, and finding a session's display of Bredvid's driver by its
//! display path.
//!
//! On Windows every DXGI output is listed with the monitor's hardware ID.
//! Bredvid's driver makes monitors with the EDID ID `BVD0001`.

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Output {
    pub adapter: u32,
    pub output: u32,
    pub adapter_name: String,
    /// e.g. `\\.\DISPLAY3`
    pub device_name: String,
    /// e.g. `MONITOR\BVD0001\{...}\0001`
    pub monitor_id: String,
    /// The monitor's own name from its EDID ("LG ULTRAGEAR"), as Windows
    /// display settings shows it; empty if Windows has none.
    pub name: String,
    /// Top-left corner on the Windows desktop; the primary display is at 0,0
    /// and the others are placed around it (so x and y can be negative).
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    /// The panel's physical size from its EDID, in millimetres and in the
    /// orientation it's shown; 0 when the EDID doesn't say. A display of
    /// Bredvid's driver reports a made-up size (about 96 DPI).
    pub width_mm: u32,
    pub height_mm: u32,
}

impl Output {
    /// A display Bredvid's driver made for a connected device.
    pub fn is_bredvid(&self) -> bool {
        is_bredvid_monitor(&self.monitor_id)
    }

    /// What identifies the display when Windows renumbers `\\.\DISPLAYn`: its
    /// monitor ID (`MONITOR\BVD0001\{...}\0002`), or the device name if
    /// Windows gave it none.
    pub fn id(&self) -> &str {
        if self.monitor_id.is_empty() {
            &self.device_name
        } else {
            &self.monitor_id
        }
    }
}

/// Whether a monitor ID (`MONITOR\BVD0001\{...}\0003`) is one of Bredvid's
/// driver's: EDID manufacturer `BVD`, product 1.
pub fn is_bredvid_monitor(monitor_id: &str) -> bool {
    monitor_id
        .split('\\')
        .nth(1)
        .is_some_and(|hw| hw.eq_ignore_ascii_case("BVD0001"))
}

/// The display on display path `target_id` of the adapter with LUID
/// `adapter_luid` (what Bredvid's driver reports for a monitor it added), if
/// Windows lists it.
pub fn find_target(adapter_luid: u64, target_id: u32) -> Result<Option<Output>, String> {
    let Some(gdi) = paths()
        .into_iter()
        .find(|p| p.target == (adapter_luid, target_id))
        .map(|p| p.gdi)
    else {
        return Ok(None);
    };
    Ok(outputs()?
        .into_iter()
        .find(|o| o.device_name.eq_ignore_ascii_case(&gdi)))
}

/// An active display path: its source's `\\.\DISPLAYn`, the monitor's name,
/// the target (adapter LUID, target ID) and the panel size in millimetres
/// from the EDID (0, 0 if unknown).
#[derive(Debug, Clone, PartialEq)]
struct PathName {
    gdi: String,
    name: String,
    target: (u64, u32),
    mm: (u32, u32),
}

/// The device instance ID in a monitor's device path:
/// `\\?\DISPLAY#GSM5B7F#5&1a2b3c&0&UID4353#{e6f07b5f-…}` ->
/// `DISPLAY\GSM5B7F\5&1a2b3c&0&UID4353` (its key under `Enum` holds the EDID).
#[cfg(any(windows, test))]
fn instance_id(device_path: &str) -> Option<String> {
    let rest = device_path.strip_prefix(r"\\?\")?;
    let (id, _interface) = rest.rsplit_once("#{")?;
    Some(id.replace('#', r"\"))
}

/// The panel size in an EDID base block, in millimetres: from the first
/// detailed timing (mm), else the basic size (whole cm).
#[cfg(any(windows, test))]
fn edid_size_mm(edid: &[u8]) -> Option<(u32, u32)> {
    if edid.len() < 128 || edid[..8] != [0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0] {
        return None;
    }
    // A detailed timing has a non-zero pixel clock (bytes 54..56).
    if edid[54] != 0 || edid[55] != 0 {
        let w = u32::from(edid[66]) | (u32::from(edid[68] & 0xF0) << 4);
        let h = u32::from(edid[67]) | (u32::from(edid[68] & 0x0F) << 8);
        // Some panels put the aspect ratio here (16 x 9); real sizes are bigger.
        if w >= 50 && h >= 30 {
            return Some((w, h));
        }
    }
    let (w, h) = (u32::from(edid[21]), u32::from(edid[22]));
    (w > 0 && h > 0).then_some((w * 10, h * 10))
}

/// The size in millimetres turned to match a display shown at `w`×`h`
/// pixels (an EDID gives the panel's landscape size even when it's rotated).
#[cfg(any(windows, test))]
fn oriented((mm_w, mm_h): (u32, u32), w: u32, h: u32) -> (u32, u32) {
    if (w >= h) == (mm_w >= mm_h) {
        (mm_w, mm_h)
    } else {
        (mm_h, mm_w)
    }
}

/// The monitor ID of the display named `device_name` (a NUL-terminated
/// `\\.\DISPLAYn`), or "" if Windows doesn't say.
#[cfg(windows)]
fn monitor_id(device_name: &[u16]) -> String {
    use windows::Win32::Graphics::Gdi::{DISPLAY_DEVICEW, EnumDisplayDevicesW};
    use windows::core::PCWSTR;
    let mut dd = DISPLAY_DEVICEW {
        cb: size_of::<DISPLAY_DEVICEW>() as u32,
        ..Default::default()
    };
    if unsafe { EnumDisplayDevicesW(PCWSTR(device_name.as_ptr()), 0, &mut dd, 0) }.as_bool() {
        wide(&dd.DeviceID)
    } else {
        String::new()
    }
}

#[cfg(windows)]
pub(crate) fn wide(s: &[u16]) -> String {
    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
    String::from_utf16_lossy(&s[..end])
}

#[cfg(windows)]
pub fn outputs() -> Result<Vec<Output>, String> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

    let names = paths();
    let mut list = Vec::new();
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| format!("DXGI: {e}"))?;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            let adapter_name = adapter
                .GetDesc1()
                .map(|d| wide(&d.Description))
                .unwrap_or_default();
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                if let Ok(desc) = output.GetDesc() {
                    let monitor_id = monitor_id(&desc.DeviceName);
                    let device_name = wide(&desc.DeviceName);
                    let r = desc.DesktopCoordinates;
                    let (width, height) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
                    let path = names
                        .iter()
                        .find(|p| p.gdi.eq_ignore_ascii_case(&device_name));
                    let (width_mm, height_mm) =
                        path.map_or((0, 0), |p| oriented(p.mm, width, height));
                    list.push(Output {
                        adapter: a,
                        output: o,
                        adapter_name: adapter_name.clone(),
                        name: path.map(|p| p.name.clone()).unwrap_or_default(),
                        device_name,
                        monitor_id,
                        x: r.left,
                        y: r.top,
                        width,
                        height,
                        // Windows keeps the primary display's corner at 0,0.
                        primary: r.left == 0 && r.top == 0,
                        width_mm,
                        height_mm,
                    });
                }
                o += 1;
            }
            a += 1;
        }
    }
    Ok(list)
}

#[cfg(windows)]
type Config = (
    Vec<windows::Win32::Devices::Display::DISPLAYCONFIG_PATH_INFO>,
    Vec<windows::Win32::Devices::Display::DISPLAYCONFIG_MODE_INFO>,
);

/// The active display paths and their modes, from the display configuration
/// API; `None` if it fails.
#[cfg(windows)]
fn query() -> Option<Config> {
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, GetDisplayConfigBufferSizes,
        QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
    };
    use windows::Win32::Foundation::ERROR_SUCCESS;

    unsafe {
        let (mut n_paths, mut n_modes) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n_paths, &mut n_modes)
            != ERROR_SUCCESS
        {
            return None;
        }
        let mut paths = vec![DISPLAYCONFIG_PATH_INFO::default(); n_paths as usize];
        let mut modes = vec![DISPLAYCONFIG_MODE_INFO::default(); n_modes as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut n_paths,
            paths.as_mut_ptr(),
            &mut n_modes,
            modes.as_mut_ptr(),
            None,
        ) != ERROR_SUCCESS
        {
            return None;
        }
        paths.truncate(n_paths as usize);
        modes.truncate(n_modes as usize);
        Some((paths, modes))
    }
}

/// A path's source name, `\\.\DISPLAYn`.
#[cfg(windows)]
fn source_name(path: &windows::Win32::Devices::Display::DISPLAYCONFIG_PATH_INFO) -> Option<String> {
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
        DisplayConfigGetDeviceInfo,
    };
    let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
    source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
    source.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
    source.header.adapterId = path.sourceInfo.adapterId;
    source.header.id = path.sourceInfo.id;
    (unsafe { DisplayConfigGetDeviceInfo(&mut source.header) } == 0)
        .then(|| wide(&source.viewGdiDeviceName))
}

/// Every active display path; empty if the display configuration API fails.
#[cfg(windows)]
fn paths() -> Vec<PathName> {
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME, DISPLAYCONFIG_TARGET_DEVICE_NAME,
        DisplayConfigGetDeviceInfo,
    };

    let Some((paths, _modes)) = query() else {
        return Vec::new();
    };
    let mut names = Vec::new();
    for path in &paths {
        let Some(gdi) = source_name(path) else {
            continue;
        };
        let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
        target.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
        target.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
        target.header.adapterId = path.targetInfo.adapterId;
        target.header.id = path.targetInfo.id;
        if unsafe { DisplayConfigGetDeviceInfo(&mut target.header) } != 0 {
            continue;
        }
        let luid = path.targetInfo.adapterId;
        names.push(PathName {
            gdi,
            name: wide(&target.monitorFriendlyDeviceName),
            target: (
                (u64::from(luid.HighPart as u32) << 32) | u64::from(luid.LowPart),
                path.targetInfo.id,
            ),
            mm: instance_id(&wide(&target.monitorDevicePath))
                .and_then(|id| edid(&id))
                .and_then(|e| edid_size_mm(&e))
                .unwrap_or((0, 0)),
        });
    }
    names
}

/// The EDID Windows stored for monitor `instance_id` (`DISPLAY\GSM5B7F\…`);
/// any user can read it.
#[cfg(windows)]
fn edid(instance_id: &str) -> Option<Vec<u8>> {
    use windows::Win32::Foundation::ERROR_SUCCESS;
    use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_BINARY, RegGetValueW};
    use windows::core::{HSTRING, w};

    let key = HSTRING::from(format!(
        r"SYSTEM\CurrentControlSet\Enum\{instance_id}\Device Parameters"
    ));
    // Room for 31 extension blocks: a smaller buffer than the stored EDID
    // makes the read fail outright. Only the base block is used.
    let mut buf = vec![0u8; 4096];
    let mut len = buf.len() as u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            &key,
            w!("EDID"),
            RRF_RT_REG_BINARY,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
    };
    (r == ERROR_SUCCESS).then(|| {
        buf.truncate(len as usize);
        buf
    })
}

/// Moves display `device_name` (`\\.\DISPLAY11`) so its top-left corner is
/// at `x`,`y` on the Windows desktop, as dragging it in Windows display
/// settings does. Windows saves the arrangement for this set of displays, so
/// it comes back when the same displays do.
#[cfg(windows)]
pub fn set_position(device_name: &str, x: i32, y: i32) -> Result<(), String> {
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE, SDC_ALLOW_CHANGES, SDC_APPLY, SDC_SAVE_TO_DATABASE,
        SDC_USE_SUPPLIED_DISPLAY_CONFIG, SetDisplayConfig,
    };
    use windows::Win32::Foundation::POINTL;

    let (paths, mut modes) = query().ok_or("Windows didn't say how the displays are arranged")?;
    let path = paths
        .iter()
        .find(|p| source_name(p).is_some_and(|n| n.eq_ignore_ascii_case(device_name)))
        .ok_or_else(|| format!("{device_name} isn't on the desktop any more"))?;
    let idx = unsafe { path.sourceInfo.Anonymous.modeInfoIdx } as usize;
    let mode = modes
        .get_mut(idx)
        .filter(|m| m.infoType == DISPLAYCONFIG_MODE_INFO_TYPE_SOURCE)
        .ok_or_else(|| format!("Windows has no desktop position for {device_name}"))?;
    mode.Anonymous.sourceMode.position = POINTL { x, y };
    let r = unsafe {
        SetDisplayConfig(
            Some(&paths),
            Some(&modes),
            SDC_APPLY | SDC_USE_SUPPLIED_DISPLAY_CONFIG | SDC_SAVE_TO_DATABASE | SDC_ALLOW_CHANGES,
        )
    };
    if r == 0 {
        Ok(())
    } else {
        Err(format!("Windows didn't move the display (error {r})"))
    }
}

#[cfg(not(windows))]
pub fn outputs() -> Result<Vec<Output>, String> {
    Err("desktop capture is Windows-only for now; use --test".into())
}

#[cfg(not(windows))]
fn paths() -> Vec<PathName> {
    Vec::new()
}

#[cfg(not(windows))]
pub fn set_position(_device_name: &str, _x: i32, _y: i32) -> Result<(), String> {
    Err("arranging displays is Windows-only for now".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bredvid_monitors_are_bvd0001() {
        assert!(is_bredvid_monitor(
            "MONITOR\\BVD0001\\{4d36e96e-e325-11ce-bfc1-08002be10318}\\0003"
        ));
        assert!(is_bredvid_monitor("monitor\\bvd0001\\{x}\\0001"));
        // The Virtual Display Driver's and real monitors are not.
        assert!(!is_bredvid_monitor("MONITOR\\MTT1337\\{x}\\0001"));
        assert!(!is_bredvid_monitor("MONITOR\\GSM5B7F\\{x}\\0001"));
        assert!(!is_bredvid_monitor("MONITOR\\BVD00012\\{x}\\0001"));
        assert!(!is_bredvid_monitor(""));
    }

    #[test]
    fn instance_id_from_a_monitor_device_path() {
        assert_eq!(
            instance_id(
                r"\\?\DISPLAY#GSM5B7F#5&1a2b3c&0&UID4353#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}"
            )
            .as_deref(),
            Some(r"DISPLAY\GSM5B7F\5&1a2b3c&0&UID4353")
        );
        assert_eq!(instance_id(""), None);
        assert_eq!(instance_id(r"DISPLAY\GSM5B7F\1"), None);
    }

    /// A 27" panel: 60×34 cm in the basic block, 597×336 mm in the timing.
    fn edid(timing_mm: Option<(u32, u32)>) -> Vec<u8> {
        let mut e = vec![0u8; 128];
        e[..8].copy_from_slice(&[0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0]);
        e[21] = 60;
        e[22] = 34;
        if let Some((w, h)) = timing_mm {
            e[54] = 0x56; // pixel clock
            e[55] = 0x5E;
            e[66] = (w & 0xFF) as u8;
            e[67] = (h & 0xFF) as u8;
            e[68] = (((w >> 8) << 4) | (h >> 8)) as u8;
        }
        e
    }

    #[test]
    fn edid_size_prefers_the_timings_millimetres() {
        assert_eq!(edid_size_mm(&edid(Some((597, 336)))), Some((597, 336)));
        // No timing, or an aspect ratio where the size should be: whole cm.
        assert_eq!(edid_size_mm(&edid(None)), Some((600, 340)));
        assert_eq!(edid_size_mm(&edid(Some((16, 9)))), Some((600, 340)));
        // A projector says nothing; not an EDID at all.
        let mut blank = edid(None);
        blank[21] = 0;
        blank[22] = 0;
        assert_eq!(edid_size_mm(&blank), None);
        assert_eq!(edid_size_mm(&[0; 128]), None);
        assert_eq!(edid_size_mm(&[]), None);
    }

    #[test]
    fn size_turns_with_a_rotated_display() {
        assert_eq!(oriented((597, 336), 2560, 1440), (597, 336));
        assert_eq!(oriented((597, 336), 1440, 2560), (336, 597));
    }
}
