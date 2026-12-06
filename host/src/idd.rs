//! Every session's display: Bredvid's own display driver
//! (`driver/bredvid-display`).
//!
//! Each session asks the driver for a monitor of its own at the device's size
//! and refresh rate ([`Monitor::create`], `IOCTL_ADD`), keeps it alive with a
//! heartbeat every second while the session runs, and removes it when the
//! session ends (drop). So a display exists only while its device is
//! connected, always at the device's mode. The driver copies every frame
//! Windows composes for that monitor out of its IddCx swap chain into a ring
//! of keyed-mutex textures; [`IddCapture`] takes the newest one into the
//! D3D11 video processor + Media Foundation encoder. Because the frames come
//! from the swap chain, video Windows hides from capture APIs (PlayReady in
//! Edge) is in them.
//!
//! Identity: the driver keys a monitor by [`session_id`], a hash of the
//! device ID, and takes the monitor's EDID serial and container ID from it
//! (`CAP_DEVICE_IDENTITY`), so a device is the same monitor to Windows on
//! every connection and after a reboot, and keeps the place, scale and mode
//! Windows saved for it. The connector slot it asks for
//! ([`modes::preferred_id`]) is derived from the same hash, so it usually
//! gets the same slot too.
//!
//! The host runs as the logged-in user, so it can't duplicate handles into
//! the driver's WUDFHost (LocalService) as Rubylight's service-hosted host
//! does. The driver creates the ring itself as named `Global\` objects that
//! interactive users may open (`IOCTL_CREATE_NAMED_RING`), and the host opens
//! them by name. The textures are created on the GPU that renders the monitor
//! (the render adapter the driver reports once Windows assigns a swap chain),
//! and the host's device, converter and encoder live on that GPU too.
//!
//! The pointer is in the frames: the driver never sets up IddCx's hardware
//! cursor, so Windows composites the pointer into the swap chain.

use bredvid_display_proto::control::{self, AddRequest};
use bredvid_display_proto::{modes, ring};

/// What a session's display is called when Windows doesn't list it (yet).
pub const DISPLAY_NAME: &str = "Bredvid display";
/// Texture slots per ring: enough that the driver rarely waits for the host.
pub const SLOTS: u32 = 4;
/// How long Windows may show the display at another size than asked before
/// the session gives up.
#[cfg(windows)]
const MISMATCH_FOR: std::time::Duration = std::time::Duration::from_secs(3);

/// Why a session can't get a display when the driver isn't there.
pub const NO_DRIVER: &str = "Bredvid's display driver isn't installed; run Bredvid Setup again";

/// Why a session ends, or isn't started, while another Windows session is at the PC's screen.
pub const SWITCHED_USER: &str = "Windows switched to another user; connect again when you're back";

/// Whether this host may show a driver display: only while its own Windows session (`own`)
/// is the one at the PC's screen (`console`, from `WTSGetActiveConsoleSessionId`, which is
/// `0xFFFFFFFF` while a session is being attached or detached). A driver display belongs to
/// the console, so after a fast user switch it shows whoever is at the screen now, and this
/// host would stream that user's desktop to its device. Locking the PC (Win+L) doesn't
/// change the console session (the lock screen runs inside it), so it doesn't trip this. An
/// RDP session is never the console session, so a host in one is refused too; that's fine,
/// since indirect displays like Bredvid's don't show in RDP sessions anyway.
pub fn at_console(console: u32, own: u32) -> Result<(), String> {
    if console == own {
        Ok(())
    } else {
        Err(SWITCHED_USER.into())
    }
}

/// [`at_console`] for this process, now. Never fails off Windows (no driver displays there).
pub fn console_check() -> Result<(), String> {
    #[cfg(windows)]
    {
        use windows::Win32::System::RemoteDesktop::{
            ProcessIdToSessionId, WTSGetActiveConsoleSessionId,
        };
        let mut own = 0u32;
        unsafe { ProcessIdToSessionId(std::process::id(), &mut own) }
            .map_err(|e| format!("can't tell which Windows session Bredvid runs in ({e})"))?;
        at_console(unsafe { WTSGetActiveConsoleSessionId() }, own)
    }
    #[cfg(not(windows))]
    Ok(())
}

/// The driver's key for a device's monitor: a 64-bit FNV-1a hash of its
/// device ID, never 0. The same device reconnecting gets the same key, and
/// the driver replaces a monitor whose key comes again.
pub fn session_id(device_id: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in device_id.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h.max(1)
}

/// The `IOCTL_ADD` request for a device's monitor. `fps` is the client's
/// HELLO value, so it is clamped before it is scaled.
pub fn add_request(device_id: &str, width: u32, height: u32, fps: u32) -> AddRequest {
    AddRequest {
        session_id: session_id(device_id),
        width,
        height,
        refresh_mhz: fps.clamp(modes::MIN_REFRESH_MHZ / 1000, modes::MAX_REFRESH_MHZ / 1000) * 1000,
        // A slot of its own if free (not exact: never wait for one).
        preferred_monitor_id: modes::preferred_id(session_id(device_id)),
        flags: 0,
        max_luminance_nits: 0,
        max_frame_avg_nits: 0,
        min_luminance_millinits: 0,
    }
}

/// Why a size can't be a driver monitor for the encoder, if it can't.
pub fn check_size(width: u32, height: u32, fps: u32) -> Result<(), String> {
    if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
        return Err(format!(
            "the device asked for {width}x{height}; use an even size"
        ));
    }
    let req = add_request("check", width, height, fps);
    req.validate()
        .map_err(|e| format!("the display driver can't make a {width}x{height} display ({e})"))
}

/// The paths in a `CM_Get_Device_Interface_List` buffer (NUL-separated,
/// ending in an empty string).
pub fn interface_paths(list: &[u16]) -> Vec<String> {
    list.split(|&c| c == 0)
        .take_while(|s| !s.is_empty())
        .map(String::from_utf16_lossy)
        .collect()
}

/// What the ring header's status means for the session: `None` while it
/// streams or waits, else the problem. `surface` is the size and format the
/// driver last saw; `want` the ring's size.
pub fn ring_problem(
    status: (u32, u32),
    surface: (u32, u32, u32),
    want: (u32, u32),
) -> Option<String> {
    let (status, detail) = status;
    match status {
        ring::STATUS_SIZE_MISMATCH => Some(format!(
            "Windows shows the Bredvid display at {}x{}, not {}x{}; set it to {}x{} in Windows display settings",
            surface.0, surface.1, want.0, want.1, want.0, want.1
        )),
        ring::STATUS_FORMAT_MISMATCH if detail == ring::FORMAT_RGBA16F => Some(
            "the Bredvid display is in HDR; turn HDR off for it in Windows display settings".into(),
        ),
        ring::STATUS_FORMAT_MISMATCH => Some(format!(
            "the Bredvid display uses pixel format {detail}, not BGRA"
        )),
        ring::STATUS_OPEN_FAILED => Some(format!(
            "the display driver couldn't open the frame ring (error {detail:#x})"
        )),
        ring::STATUS_WRONG_ADAPTER => {
            Some("the Bredvid display moved to another GPU; connect again".into())
        }
        ring::STATUS_DEVICE_LOST => Some("the GPU was reset; connect again".into()),
        _ => None,
    }
}

/// Whether the driver answers this host: right magic, protocol and the
/// named-ring capability.
pub fn check_info(info: &control::InfoReply) -> Result<(), String> {
    if !info.compatible() {
        return Err(format!(
            "the installed display driver speaks protocol {}, this Bredvid {}; run Bredvid Setup again",
            info.protocol_version,
            bredvid_display_proto::PROTOCOL_VERSION
        ));
    }
    if info.caps & control::CAP_NAMED_RING == 0 || info.caps & control::CAP_DEVICE_IDENTITY == 0 {
        return Err(
            "the installed display driver is older than this Bredvid; run Bredvid Setup again"
                .into(),
        );
    }
    Ok(())
}

#[cfg(windows)]
pub use win::{IddCapture, Monitor, installed};

#[cfg(not(windows))]
pub use other::{Monitor, installed};

#[cfg(not(windows))]
mod other {
    use std::time::Instant;

    /// Bredvid's display driver is Windows-only.
    pub fn installed() -> bool {
        false
    }

    /// Bredvid's display driver is Windows-only; this never exists.
    pub struct Monitor {
        never: std::convert::Infallible,
    }

    impl Monitor {
        pub fn create(
            _device_id: &str,
            _width: u32,
            _height: u32,
            _fps: u32,
            _deadline: Instant,
            _cancel: &dyn Fn() -> bool,
            _log: &dyn Fn(String),
        ) -> Result<Self, String> {
            Err("Bredvid's display driver is Windows-only".into())
        }

        pub fn size(&self) -> (u32, u32) {
            match self.never {}
        }

        pub fn find_display(&self, _deadline: Instant) -> Option<crate::display::Output> {
            match self.never {}
        }
    }
}

#[cfg(windows)]
mod win {
    use super::*;
    use crate::capture::{Context, Gpu, Nv12};
    use bredvid_display_proto::control::{
        AddReply, CreateNamedRingReply, CreateNamedRingRequest, InfoReply, MonitorStatus,
        RingObject, SessionRequest, ring_object_name,
    };
    use bredvid_display_proto::ring::{Consumer, Header};
    use std::sync::atomic::AtomicU64;
    use std::thread;
    use std::time::{Duration, Instant};
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        CM_GET_DEVICE_INTERFACE_LIST_PRESENT, CM_Get_Device_Interface_List_SizeW,
        CM_Get_Device_Interface_ListW, CR_SUCCESS,
    };
    use windows::Win32::Foundation::{
        CloseHandle, ERROR_ACCESS_DENIED, ERROR_BUSY, ERROR_NOT_FOUND, GENERIC_READ, GENERIC_WRITE,
        HANDLE, LUID, WIN32_ERROR,
    };
    use windows::Win32::Graphics::Direct3D11::{ID3D11Device1, ID3D11Texture2D};
    use windows::Win32::Graphics::Dxgi::{
        CreateDXGIFactory1, DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIAdapter1,
        IDXGIFactory4, IDXGIKeyedMutex,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Memory::{
        FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingW,
        UnmapViewOfFile,
    };
    use windows::Win32::System::Threading::{
        OpenEventW, SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject,
    };
    use windows::core::{GUID, HSTRING, Interface, PCWSTR};

    const HEARTBEAT: Duration = Duration::from_secs(1);
    /// [`Monitor::create`]'s error when the session stopped meanwhile; the
    /// server ends such a session without sending it.
    const STOPPED: &str = "the session stopped while its Bredvid display was being set up";
    /// The driver's `ERROR_ACCESS_DENIED`: it reads which Windows user sent each request and
    /// answers only that user's displays, refusing when it can't tell.
    const REFUSED: &str = "Bredvid's display driver refused the request: it couldn't confirm which Windows user sent it";

    fn luid_u64(l: LUID) -> u64 {
        (u64::from(l.HighPart as u32) << 32) | u64::from(l.LowPart)
    }

    fn guid() -> GUID {
        GUID::from_u128(bredvid_display_proto::INTERFACE_GUID_U128)
    }

    /// The driver's control interface, if the driver is installed and running.
    fn interface_path() -> Result<String, String> {
        let guid = guid();
        let flags = CM_GET_DEVICE_INTERFACE_LIST_PRESENT;
        for _ in 0..3 {
            let mut len = 0u32;
            let cr = unsafe {
                CM_Get_Device_Interface_List_SizeW(&mut len, &guid, PCWSTR::null(), flags)
            };
            if cr != CR_SUCCESS || len <= 1 {
                return Err(NO_DRIVER.into());
            }
            let mut buf = vec![0u16; len as usize];
            let cr =
                unsafe { CM_Get_Device_Interface_ListW(&guid, PCWSTR::null(), &mut buf, flags) };
            if cr == CR_SUCCESS {
                return interface_paths(&buf)
                    .into_iter()
                    .next()
                    .ok_or_else(|| NO_DRIVER.into());
            }
            // The list grew between the two calls; ask again.
        }
        Err(NO_DRIVER.into())
    }

    /// Whether the driver is installed and running (its control interface is
    /// there); cheap enough for the tray app to ask every few seconds.
    pub fn installed() -> bool {
        interface_path().is_ok()
    }

    fn is(e: &windows::core::Error, win32: WIN32_ERROR) -> bool {
        e.code() == win32.to_hresult()
    }

    /// A monitor of Bredvid's display driver, owned by this session: removed
    /// (and the control handle closed) when dropped.
    pub struct Monitor {
        device: HANDLE,
        session_id: u64,
        width: u32,
        height: u32,
        /// The GPU that renders it, once Windows assigned a swap chain.
        render_luid: LUID,
        /// The driver's adapter LUID and the OS target ID: the display path.
        target: (LUID, u32),
        generation: u32,
    }

    // SAFETY: the control handle is a plain kernel handle; DeviceIoControl
    // may be called from any thread, and only the owning thread uses it.
    unsafe impl Send for Monitor {}

    impl Monitor {
        /// Adds a monitor at `width`x`height`@`fps` for `device_id` and waits
        /// until Windows shows it (a swap chain is assigned), up to `deadline`
        /// or until `cancel` says the session is being stopped (a takeover
        /// waits for this to return). A monitor already added is removed
        /// again when it gives up.
        pub fn create(
            device_id: &str,
            width: u32,
            height: u32,
            fps: u32,
            deadline: Instant,
            cancel: &dyn Fn() -> bool,
            log: &dyn Fn(String),
        ) -> Result<Self, String> {
            check_size(width, height, fps)?;
            // Not while another user is at the PC's screen: the display would be theirs.
            console_check()?;
            let path = interface_path()?;
            // No SECURITY_SQOS_PRESENT: the default lets the driver impersonate this user,
            // which it does only to read who is asking (its displays and frame rings are
            // this user's alone). A lower level would make it refuse every request.
            let device = unsafe {
                CreateFileW(
                    &HSTRING::from(path.as_str()),
                    (GENERIC_READ | GENERIC_WRITE).0,
                    FILE_SHARE_READ | FILE_SHARE_WRITE,
                    None,
                    OPEN_EXISTING,
                    FILE_ATTRIBUTE_NORMAL,
                    None,
                )
            }
            .map_err(|e| {
                format!(
                    "can't open Bredvid's display driver ({e}); is it running? See Device Manager"
                )
            })?;
            let mut monitor = Self {
                device,
                session_id: session_id(device_id),
                width,
                height,
                render_luid: LUID::default(),
                target: (LUID::default(), 0),
                generation: 0,
            };
            let mut info = [0u8; InfoReply::SIZE];
            monitor
                .ioctl(control::IOCTL_GET_INFO, &[], &mut info)
                .map_err(|e| format!("the display driver didn't answer ({e})"))?;
            let info = InfoReply::decode(&info)
                .map_err(|e| format!("the display driver answered oddly ({e})"))?;
            check_info(&info)?;

            let add = add_request(device_id, width, height, fps);
            let mut reply = [0u8; AddReply::SIZE];
            loop {
                match monitor.ioctl(control::IOCTL_ADD, &add.encode(), &mut reply) {
                    Ok(_) => break,
                    // The adapter is still starting; the driver says busy.
                    Err(e) if is(&e, ERROR_BUSY) && Instant::now() < deadline && !cancel() => {
                        thread::sleep(Duration::from_millis(100))
                    }
                    Err(e) if is(&e, ERROR_ACCESS_DENIED) => return Err(REFUSED.into()),
                    Err(e) => {
                        return Err(format!("the display driver didn't add a display ({e})"));
                    }
                }
            }
            let reply = AddReply::decode(&reply)
                .map_err(|e| format!("the display driver answered oddly ({e})"))?;
            monitor.target = (
                LUID {
                    LowPart: reply.adapter_luid_low,
                    HighPart: reply.adapter_luid_high,
                },
                reply.target_id,
            );
            log(format!(
                "  Bredvid display driver: display {} (target {}) at {width}x{height}, {fps} Hz; waiting for Windows to show it",
                reply.monitor_id, reply.target_id
            ));
            loop {
                let status = monitor.query()?;
                let luid = LUID {
                    LowPart: status.render_luid_low,
                    HighPart: status.render_luid_high,
                };
                if status.flags & control::MONITOR_SWAP_CHAIN != 0
                    && (luid.LowPart, luid.HighPart) != (0, 0)
                {
                    monitor.render_luid = luid;
                    return Ok(monitor);
                }
                if cancel() {
                    return Err(STOPPED.into());
                }
                if Instant::now() >= deadline {
                    return Err("Windows didn't turn the Bredvid display on; in Windows display settings, set it to \"Extend these displays\" (Win+P: Extend)".into());
                }
                thread::sleep(Duration::from_millis(50));
            }
        }

        pub fn size(&self) -> (u32, u32) {
            (self.width, self.height)
        }

        /// The display as Windows lists it (`\\.\DISPLAYn`, monitor ID),
        /// looked up by its display path; waits for it until `deadline` (at
        /// most a second), since Windows lists it a moment after turning it on.
        pub fn find_display(&self, deadline: Instant) -> Option<crate::display::Output> {
            let (luid, target) = self.target;
            let until = deadline.min(Instant::now() + Duration::from_secs(1));
            loop {
                if let Ok(Some(o)) = crate::display::find_target(luid_u64(luid), target) {
                    return Some(o);
                }
                if Instant::now() >= until {
                    return None;
                }
                thread::sleep(Duration::from_millis(50));
            }
        }

        /// `DeviceIoControl`; the number of bytes the driver returned.
        fn ioctl(&self, code: u32, input: &[u8], output: &mut [u8]) -> windows::core::Result<u32> {
            let mut returned = 0u32;
            unsafe {
                DeviceIoControl(
                    self.device,
                    code,
                    (!input.is_empty()).then_some(input.as_ptr().cast()),
                    input.len() as u32,
                    (!output.is_empty()).then_some(output.as_mut_ptr().cast()),
                    output.len() as u32,
                    Some(&mut returned),
                    None,
                )?;
            }
            Ok(returned)
        }

        fn session(&self) -> [u8; SessionRequest::SIZE] {
            SessionRequest {
                session_id: self.session_id,
            }
            .encode()
        }

        fn query(&self) -> Result<MonitorStatus, String> {
            let mut out = [0u8; MonitorStatus::SIZE];
            self.ioctl(control::IOCTL_QUERY_MONITOR, &self.session(), &mut out)
                .map_err(|e| self.gone_or(e))?;
            MonitorStatus::decode(&out)
                .map_err(|e| format!("the display driver answered oddly ({e})"))
        }

        /// Keeps the monitor alive; fails once the driver no longer has it.
        fn heartbeat(&self) -> Result<(), String> {
            self.ioctl(control::IOCTL_HEARTBEAT, &self.session(), &mut [])
                .map(|_| ())
                .map_err(|e| self.gone_or(e))
        }

        fn gone_or(&self, e: windows::core::Error) -> String {
            if is(&e, ERROR_NOT_FOUND) {
                "the Bredvid display went away (the driver restarted?); connect again".into()
            } else if is(&e, ERROR_ACCESS_DENIED) {
                REFUSED.into()
            } else {
                format!("the display driver stopped answering ({e})")
            }
        }

        /// Has the driver create a ring on the render GPU; returns the
        /// request (its generation and shape) and the nonce of its names.
        fn create_ring(&mut self) -> Result<(CreateNamedRingRequest, [u8; 16]), String> {
            self.generation = self.generation % ring::Token::GENERATION_MASK + 1;
            let req = CreateNamedRingRequest {
                session_id: self.session_id,
                generation: self.generation,
                slot_count: SLOTS,
                width: self.width,
                height: self.height,
                format: ring::FORMAT_BGRA8,
                adapter_luid_low: self.render_luid.LowPart,
                adapter_luid_high: self.render_luid.HighPart,
            };
            let mut out = [0u8; CreateNamedRingReply::SIZE];
            self.ioctl(control::IOCTL_CREATE_NAMED_RING, &req.encode(), &mut out)
                .map_err(|e| {
                    if is(&e, ERROR_ACCESS_DENIED) {
                        REFUSED.into()
                    } else {
                        format!("the display driver couldn't make a frame ring ({e})")
                    }
                })?;
            let reply = CreateNamedRingReply::decode(&out)
                .map_err(|e| format!("the display driver answered oddly ({e})"))?;
            Ok((req, reply.nonce))
        }
    }

    impl Drop for Monitor {
        fn drop(&mut self) {
            unsafe {
                let _ = self.ioctl(control::IOCTL_REMOVE, &self.session(), &mut []);
                let _ = CloseHandle(self.device);
            }
        }
    }

    /// The host's end of a named ring: the mapped header, the event and the
    /// textures opened by name on the host's device.
    struct Ring {
        view: MEMORY_MAPPED_VIEW_ADDRESS,
        section: HANDLE,
        event: HANDLE,
        slots: Vec<(ID3D11Texture2D, IDXGIKeyedMutex)>,
        consumer: Consumer,
        width: u32,
        height: u32,
    }

    /// The header in a mapped view; valid while the view is mapped.
    fn header_at<'a>(view: MEMORY_MAPPED_VIEW_ADDRESS) -> Header<'a> {
        // The view is page-aligned and HEADER_BYTES long; AtomicU64 has u64's
        // layout, and both processes only access the words atomically.
        let words = unsafe {
            std::slice::from_raw_parts(
                view.Value.cast::<AtomicU64>().cast_const(),
                ring::HEADER_WORDS,
            )
        };
        Header::new(words).expect("the mapped header holds HEADER_WORDS words")
    }

    /// `AcquireSync(key, 0)`, true only for S_OK: the binding turns the
    /// WAIT_TIMEOUT success code into `Ok` as well.
    fn try_acquire(mutex: &IDXGIKeyedMutex, key: u64) -> bool {
        let hr =
            unsafe { (Interface::vtable(mutex).AcquireSync)(Interface::as_raw(mutex), key, 0) };
        hr.0 == 0
    }

    impl Ring {
        fn open(monitor: &mut Monitor, gpu: &Gpu) -> Result<Self, String> {
            let (req, nonce) = monitor.create_ring()?;
            let name = |object| HSTRING::from(ring_object_name(&nonce, object).as_str());
            let opened = |what: &str, e: windows::core::Error| {
                format!("can't open the display driver's frame ring ({what}: {e})")
            };
            unsafe {
                let section = OpenFileMappingW(
                    (FILE_MAP_READ | FILE_MAP_WRITE).0,
                    false,
                    &name(RingObject::Header),
                )
                .map_err(|e| opened("header", e))?;
                let view = MapViewOfFile(
                    section,
                    FILE_MAP_READ | FILE_MAP_WRITE,
                    0,
                    0,
                    ring::HEADER_BYTES,
                );
                if view.Value.is_null() {
                    let e = windows::core::Error::from_thread();
                    let _ = CloseHandle(section);
                    return Err(opened("header", e));
                }
                let mut ring = Self {
                    view,
                    section,
                    event: HANDLE::default(),
                    slots: Vec::with_capacity(req.slot_count as usize),
                    consumer: Consumer::new(req.generation, req.slot_count),
                    width: req.width,
                    height: req.height,
                };
                // From here `ring`'s drop closes what is open.
                ring.event =
                    OpenEventW(SYNCHRONIZATION_SYNCHRONIZE, false, &name(RingObject::Event))
                        .map_err(|e| opened("event", e))?;
                let device: ID3D11Device1 = gpu.device.cast().ctx("ID3D11Device1")?;
                let access = (DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE).0;
                for slot in 0..req.slot_count {
                    let texture: ID3D11Texture2D = device
                        .OpenSharedResourceByName(&name(RingObject::Texture(slot)), access)
                        .map_err(|e| opened("texture", e))?;
                    let mutex: IDXGIKeyedMutex = texture.cast().ctx("keyed mutex")?;
                    ring.slots.push((texture, mutex));
                }
                Ok(ring)
            }
        }

        fn header(&self) -> Header<'_> {
            header_at(self.view)
        }

        /// Copies the newest frame the host hasn't taken yet into `into`;
        /// whether there was one. Never waits for the driver.
        fn take(&mut self, gpu: &Gpu, into: &ID3D11Texture2D) -> bool {
            let header = header_at(self.view);
            let Some(slot) = self.consumer.wanted(header.latest()) else {
                return false;
            };
            let (texture, mutex) = &self.slots[slot];
            // Published and not yet taken: released by the driver with the
            // host's key. Otherwise the driver took it back for a newer frame,
            // whose publish sets the event again.
            if !try_acquire(mutex, ring::KEY_HOST) {
                return false;
            }
            let meta = header.slot(slot);
            let fresh = self.consumer.fresh(&meta);
            if fresh {
                unsafe { gpu.ctx.CopyResource(into, texture) };
                self.consumer.consumed(meta.seq);
                header.set_consumed(self.consumer.last());
            }
            // Back to the driver: taken.
            unsafe {
                let _ = mutex.ReleaseSync(ring::KEY_DRIVER);
            }
            fresh
        }
    }

    impl Drop for Ring {
        fn drop(&mut self) {
            self.slots.clear();
            unsafe {
                let _ = UnmapViewOfFile(self.view);
                let _ = CloseHandle(self.section);
                if !self.event.is_invalid() {
                    let _ = CloseHandle(self.event);
                }
            }
        }
    }

    /// The display driver's frames for one session, converted for the encoder.
    pub struct IddCapture {
        // Dropped in this order: the ring's views of the driver's objects,
        // then the device, then the monitor (removed from Windows last).
        ring: Ring,
        nv12: Nv12,
        pub gpu: Gpu,
        monitor: Monitor,
        last_beat: Instant,
        mismatch_since: Option<Instant>,
    }

    impl IddCapture {
        pub fn new(mut monitor: Monitor, fps: u32) -> Result<Self, String> {
            let adapter = unsafe {
                let factory: IDXGIFactory4 = CreateDXGIFactory1().ctx("DXGI")?;
                factory
                    .EnumAdapterByLuid::<IDXGIAdapter1>(monitor.render_luid)
                    .ctx("the GPU that renders the Bredvid display")?
            };
            let gpu = Gpu::new(&adapter)?;
            let (width, height) = monitor.size();
            let nv12 = Nv12::new(&gpu, width, height, fps)?;
            let ring = Ring::open(&mut monitor, &gpu)?;
            ring.header().set_stream_rate_mhz(fps.clamp(1, 1000) * 1000);
            Ok(Self {
                ring,
                nv12,
                gpu,
                monitor,
                last_beat: Instant::now(),
                mismatch_since: None,
            })
        }

        pub fn size(&self) -> (u32, u32) {
            (self.ring.width, self.ring.height)
        }

        /// Heartbeat once a second, the console guard ([`at_console`]: ends the
        /// session after a fast user switch), and the driver's view of the ring.
        fn check(&mut self) -> Result<(), String> {
            let now = Instant::now();
            if now - self.last_beat < HEARTBEAT {
                return Ok(());
            }
            self.last_beat = now;
            console_check()?;
            self.monitor.heartbeat()?;
            let header = self.ring.header();
            let status = header.status();
            match ring_problem(status, header.surface(), self.size()) {
                // Windows may still be switching to the asked mode.
                Some(_)
                    if status.0 == ring::STATUS_SIZE_MISMATCH
                        && now - *self.mismatch_since.get_or_insert(now) < MISMATCH_FOR =>
                {
                    Ok(())
                }
                Some(problem) => Err(problem),
                None => {
                    self.mismatch_since = None;
                    Ok(())
                }
            }
        }

        /// Waits up to `timeout` for a new frame from the driver; whether one came.
        pub fn update(&mut self, timeout: Duration) -> Result<bool, String> {
            self.check()?;
            if self.ring.take(&self.gpu, &self.nv12.input) {
                return Ok(true);
            }
            let ms = timeout.as_millis().min(u128::from(u32::MAX)) as u32;
            unsafe {
                let _ = WaitForSingleObject(self.ring.event, ms);
            }
            Ok(self.ring.take(&self.gpu, &self.nv12.input))
        }

        /// The newest frame as an NV12 texture for the encoder. The pointer is
        /// already in it: Windows composites it into the swap chain.
        pub fn frame(&mut self) -> Result<ID3D11Texture2D, String> {
            self.nv12.convert()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_device_keeps_its_monitor_key() {
        let a = session_id("3f1c9a2e-tab");
        assert_eq!(a, session_id("3f1c9a2e-tab"));
        assert_ne!(a, session_id("3f1c9a2e-pixel"));
        assert_ne!(session_id(""), 0);
    }

    #[test]
    fn the_add_request_is_the_devices_mode() {
        let r = add_request("tab", 2560, 1600, 60);
        assert_eq!((r.width, r.height, r.refresh_mhz), (2560, 1600, 60_000));
        assert_eq!(r.session_id, session_id("tab"));
        // The same slot each time if it's free: 1..=15 from the same hash.
        assert_eq!(
            r.preferred_monitor_id,
            add_request("tab", 1920, 1080, 30).preferred_monitor_id
        );
        assert!((1..=modes::MAX_MONITOR_ID).contains(&r.preferred_monitor_id));
        assert_eq!(r.flags, 0);
        // The driver decodes exactly what the host encodes.
        assert_eq!(AddRequest::decode(&r.encode()), Ok(r));
        // 0 Hz, or a HELLO fps that would overflow once scaled to millihertz,
        // still makes a valid request.
        assert!(add_request("tab", 2560, 1600, 0).validate().is_ok());
        let huge = add_request("tab", 2560, 1600, u32::MAX);
        assert_eq!(huge.refresh_mhz, modes::MAX_REFRESH_MHZ);
        assert!(huge.validate().is_ok());
        assert!(check_size(2410, 1080, 120).is_ok());
        assert!(
            check_size(2411, 1080, 60)
                .unwrap_err()
                .contains("even size")
        );
        assert!(check_size(20000, 1080, 60).is_err());
    }

    #[test]
    fn only_the_console_session_streams() {
        assert!(at_console(1, 1).is_ok());
        // Fast user switching: another session has the PC's screen now.
        assert_eq!(at_console(2, 1).unwrap_err(), SWITCHED_USER);
        // No session at the screen (one is being attached or detached).
        assert!(at_console(u32::MAX, 1).is_err());
        // A host in an RDP session: never the console session.
        assert!(at_console(1, 3).is_err());
        // Off Windows there's no driver display to guard.
        #[cfg(not(windows))]
        assert!(console_check().is_ok());
    }

    #[test]
    fn interface_lists_split_on_nul() {
        let list: Vec<u16> = "\\\\?\\ROOT#DISPLAY#0000#{b1ffb301}\0second\0\0"
            .encode_utf16()
            .collect();
        assert_eq!(
            interface_paths(&list),
            ["\\\\?\\ROOT#DISPLAY#0000#{b1ffb301}", "second"]
        );
        assert!(interface_paths(&[0]).is_empty());
        assert!(interface_paths(&[]).is_empty());
    }

    #[test]
    fn ring_status_becomes_a_reason() {
        let want = (2560, 1600);
        assert_eq!(
            ring_problem((ring::STATUS_STREAMING, 0), (2560, 1600, 87), want),
            None
        );
        assert_eq!(
            ring_problem((ring::STATUS_WAITING, 0), (0, 0, 0), want),
            None
        );
        let size = ring_problem((ring::STATUS_SIZE_MISMATCH, 0), (1920, 1080, 87), want).unwrap();
        assert!(size.contains("1920x1080, not 2560x1600"), "{size}");
        let hdr = ring_problem(
            (ring::STATUS_FORMAT_MISMATCH, ring::FORMAT_RGBA16F),
            (2560, 1600, 10),
            want,
        )
        .unwrap();
        assert!(hdr.contains("HDR"));
        assert!(ring_problem((ring::STATUS_WRONG_ADAPTER, 0), (0, 0, 0), want).is_some());
        assert!(ring_problem((ring::STATUS_DEVICE_LOST, 0), (0, 0, 0), want).is_some());
        assert!(
            ring_problem((ring::STATUS_OPEN_FAILED, 5), (0, 0, 0), want)
                .unwrap()
                .contains("0x5")
        );
    }

    #[test]
    fn only_a_driver_with_named_rings_will_do() {
        let info = |protocol_version, caps| control::InfoReply {
            magic: control::INFO_MAGIC,
            protocol_version,
            watchdog_timeout_ms: 10_000,
            max_monitors: 15,
            max_ring_slots: 8,
            caps,
            driver_version: 0x0200,
        };
        let all = control::CAP_HDR | control::CAP_NAMED_RING | control::CAP_DEVICE_IDENTITY;
        assert!(check_info(&info(bredvid_display_proto::PROTOCOL_VERSION, all)).is_ok());
        // The spike's driver (no per-device identity) and older: run Setup again.
        let spike = control::CAP_HDR | control::CAP_NAMED_RING;
        let old = check_info(&info(bredvid_display_proto::PROTOCOL_VERSION, spike)).unwrap_err();
        assert!(old.contains("Bredvid Setup"), "{old}");
        assert!(
            check_info(&info(
                bredvid_display_proto::PROTOCOL_VERSION,
                control::CAP_HDR
            ))
            .is_err()
        );
        assert!(check_info(&info(bredvid_display_proto::PROTOCOL_VERSION + 1, all)).is_err());
        // A Rubylight driver's reply has another magic and never decodes.
        let mut rubylight = info(1, all).encode();
        rubylight[..4].copy_from_slice(b"RLVD");
        assert!(control::InfoReply::decode(&rubylight).is_err());
    }
}
