//! Finding the display to capture, and the desk layout for the tray app.
//!
//! On Windows every DXGI output is listed with the monitor's hardware ID. The
//! Virtual Display Driver's monitors report `MTT1337`, which is how the host
//! finds the tablet's screen without being told.

use serde::Serialize;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Output {
    pub adapter: u32,
    pub output: u32,
    pub adapter_name: String,
    /// e.g. `\\.\DISPLAY3`
    pub device_name: String,
    /// e.g. `MONITOR\MTT1337\{...}\0001`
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
    pub fn is_virtual(&self) -> bool {
        self.monitor_id.contains("MTT1337")
    }

    /// What identifies the display across driver reloads and restarts: its
    /// monitor ID (`MONITOR\MTT1337\{...}\0002`; every VDD display has its
    /// own), or the `\\.\DISPLAYn` name if Windows gave it none.
    pub fn id(&self) -> &str {
        if self.monitor_id.is_empty() {
            &self.device_name
        } else {
            &self.monitor_id
        }
    }
}

/// The VDD displays' [`Output::id`]s.
pub fn vdd_ids() -> Result<Vec<String>, String> {
    Ok(outputs()?
        .iter()
        .filter(|o| o.is_virtual())
        .map(|o| o.id().to_string())
        .collect())
}

/// The VDD display whose [`Output::id`] is `id`, if Windows lists it.
pub fn find_vdd(id: &str) -> Result<Option<Output>, String> {
    Ok(outputs()?
        .into_iter()
        .find(|o| o.is_virtual() && o.id() == id))
}

/// The monitor ID of the display named `device_name` (a NUL-terminated
/// `\\.\DISPLAYn`), or "" if Windows doesn't say.
#[cfg(windows)]
pub(crate) fn monitor_id(device_name: &[u16]) -> String {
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

    let names = friendly_names();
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
                            .find(|(gdi, _)| gdi.eq_ignore_ascii_case(&device_name))
                            .map(|(_, n)| n.clone())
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

/// `(\\.\DISPLAYn, monitor name)` for every active display, from the
/// display configuration API; empty if it fails.
#[cfg(windows)]
fn friendly_names() -> Vec<(String, String)> {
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
            let name = wide(&target.monitorFriendlyDeviceName);
            if !name.is_empty() {
                names.push((wide(&source.viewGdiDeviceName), name));
            }
        }
    }
    names
}

#[cfg(not(windows))]
pub fn outputs() -> Result<Vec<Output>, String> {
    Err("desktop capture is Windows-only for now; use --test".into())
}
