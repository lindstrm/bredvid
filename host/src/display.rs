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

/// An active display path: its source's `\\.\DISPLAYn`, the monitor's name
/// and the target (adapter LUID, target ID).
#[derive(Debug, Clone, PartialEq)]
struct PathName {
    gdi: String,
    name: String,
    target: (u64, u32),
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
                    list.push(Output {
                        adapter: a,
                        output: o,
                        adapter_name: adapter_name.clone(),
                        name: names
                            .iter()
                            .find(|p| p.gdi.eq_ignore_ascii_case(&device_name))
                            .map(|p| p.name.clone())
                            .unwrap_or_default(),
                        device_name,
                        monitor_id,
                        x: r.left,
                        y: r.top,
                        width: (r.right - r.left) as u32,
                        height: (r.bottom - r.top) as u32,
                        // Windows keeps the primary display's corner at 0,0.
                        primary: r.left == 0 && r.top == 0,
                    });
                }
                o += 1;
            }
            a += 1;
        }
    }
    Ok(list)
}

/// Every active display path, from the display configuration API; empty if
/// it fails.
#[cfg(windows)]
fn paths() -> Vec<PathName> {
    use windows::Win32::Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME, DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME,
        DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO, DISPLAYCONFIG_SOURCE_DEVICE_NAME,
        DISPLAYCONFIG_TARGET_DEVICE_NAME, DisplayConfigGetDeviceInfo, GetDisplayConfigBufferSizes,
        QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
    };
    use windows::Win32::Foundation::ERROR_SUCCESS;

    let mut names = Vec::new();
    unsafe {
        let (mut n_paths, mut n_modes) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut n_paths, &mut n_modes)
            != ERROR_SUCCESS
        {
            return names;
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
            return names;
        }
        paths.truncate(n_paths as usize);
        for path in &paths {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME::default();
            source.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME;
            source.header.size = size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32;
            source.header.adapterId = path.sourceInfo.adapterId;
            source.header.id = path.sourceInfo.id;
            if DisplayConfigGetDeviceInfo(&mut source.header) != 0 {
                continue;
            }
            let mut target = DISPLAYCONFIG_TARGET_DEVICE_NAME::default();
            target.header.r#type = DISPLAYCONFIG_DEVICE_INFO_GET_TARGET_NAME;
            target.header.size = size_of::<DISPLAYCONFIG_TARGET_DEVICE_NAME>() as u32;
            target.header.adapterId = path.targetInfo.adapterId;
            target.header.id = path.targetInfo.id;
            if DisplayConfigGetDeviceInfo(&mut target.header) != 0 {
                continue;
            }
            let luid = path.targetInfo.adapterId;
            names.push(PathName {
                gdi: wide(&source.viewGdiDeviceName),
                name: wide(&target.monitorFriendlyDeviceName),
                target: (
                    (u64::from(luid.HighPart as u32) << 32) | u64::from(luid.LowPart),
                    path.targetInfo.id,
                ),
            });
        }
    }
    names
}

#[cfg(not(windows))]
pub fn outputs() -> Result<Vec<Output>, String> {
    Err("desktop capture is Windows-only for now; use --test".into())
}

#[cfg(not(windows))]
fn paths() -> Vec<PathName> {
    Vec::new()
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
}
