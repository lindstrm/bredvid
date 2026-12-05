//! Finding the display to capture.
//!
//! On Windows every DXGI output is listed with the monitor's hardware ID. The
//! Virtual Display Driver's monitors report `MTT1337`, which is how the host
//! finds the tablet's screen without being told.

#[derive(Debug, Clone)]
pub struct Output {
    pub adapter: u32,
    pub output: u32,
    pub adapter_name: String,
    /// e.g. `\\.\DISPLAY3`
    pub device_name: String,
    /// e.g. `MONITOR\MTT1337\{...}\0001`
    pub monitor_id: String,
    pub width: u32,
    pub height: u32,
}

impl Output {
    pub fn is_virtual(&self) -> bool {
        self.monitor_id.contains("MTT1337")
    }
}

#[cfg(windows)]
pub fn outputs() -> Result<Vec<Output>, String> {
    use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
    use windows::Win32::Graphics::Gdi::{DISPLAY_DEVICEW, EnumDisplayDevicesW};
    use windows::core::PCWSTR;

    fn wide(s: &[u16]) -> String {
        let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
        String::from_utf16_lossy(&s[..end])
    }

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
                    let mut dd = DISPLAY_DEVICEW {
                        cb: size_of::<DISPLAY_DEVICEW>() as u32,
                        ..Default::default()
                    };
                    let monitor_id =
                        if EnumDisplayDevicesW(PCWSTR(desc.DeviceName.as_ptr()), 0, &mut dd, 0)
                            .as_bool()
                        {
                            wide(&dd.DeviceID)
                        } else {
                            String::new()
                        };
                    let r = desc.DesktopCoordinates;
                    list.push(Output {
                        adapter: a,
                        output: o,
                        adapter_name: adapter_name.clone(),
                        device_name: wide(&desc.DeviceName),
                        monitor_id,
                        width: (r.right - r.left) as u32,
                        height: (r.bottom - r.top) as u32,
                    });
                }
                o += 1;
            }
            a += 1;
        }
    }
    Ok(list)
}

#[cfg(not(windows))]
pub fn outputs() -> Result<Vec<Output>, String> {
    Err("desktop capture is Windows-only for now; use --test".into())
}
