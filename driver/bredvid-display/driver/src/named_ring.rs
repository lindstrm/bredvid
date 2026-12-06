//! Bredvid: the driver's half of `IOCTL_CREATE_NAMED_RING`
//! (`bredvid_display_proto::control::CreateNamedRingRequest`).
//!
//! Bredvid's host runs as the logged-in user, so it cannot duplicate handles into this
//! WUDFHost (LocalService) the way Rubylight's service-hosted host does for
//! `IOCTL_SET_FRAME_RING`. Instead the driver creates the ring here: a header section, an
//! event and keyed-mutex textures on the adapter the host names (the one rendering the
//! monitor), each a named object in the global namespace (`Global\` needs no privilege in
//! session 0, where WUDFHost runs) with the security descriptor `RING_OBJECT_SDDL`, which
//! admits interactive users. The host opens them by the names `ring_object_name` derives
//! from the random nonce in the reply. The handles created here then go through the
//! unchanged `RingHandles::adopt`, exactly as a host's duplicated handles would.
//!
//! Only `windows` and the proto crate are used, so this file can be type-checked outside the
//! WDK build.

use core::sync::atomic::AtomicU64;

use bredvid_display_proto::control::{
    CreateNamedRingRequest, RING_OBJECT_SDDL, RingObject, SetFrameRingRequest, ring_object_name,
};
use bredvid_display_proto::ring::{self, Header, Kind, Layout};
use windows::Win32::Foundation::{
    CloseHandle, E_FAIL, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HLOCAL, INVALID_HANDLE_VALUE,
    LocalFree,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX,
    D3D11_RESOURCE_MISC_SHARED_NTHANDLE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    DXGI_SHARED_RESOURCE_READ, DXGI_SHARED_RESOURCE_WRITE, IDXGIResource1,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::Cryptography::{BCRYPT_USE_SYSTEM_PREFERRED_RNG, BCryptGenRandom};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::System::Memory::{
    CreateFileMappingW, FILE_MAP_READ, FILE_MAP_WRITE, MapViewOfFile, PAGE_READWRITE,
    UnmapViewOfFile,
};
use windows::Win32::System::Threading::CreateEventW;
use windows::core::{Error, HSTRING, Interface, Result};

/// A named ring just created: the nonce its names derive from, and the keyed-mutex ring
/// request carrying this process's handle values, for `RingHandles::adopt`.
pub struct Created {
    pub nonce: [u8; 16],
    pub request: SetFrameRingRequest,
}

/// Handles closed on drop unless [`Owned::keep`] hands them on.
struct Owned(Vec<HANDLE>);

impl Owned {
    fn keep(mut self) {
        self.0.clear();
    }
}

impl Drop for Owned {
    fn drop(&mut self) {
        for &h in &self.0 {
            // SAFETY: each handle was created in `create` and is closed only here.
            let _ = unsafe { CloseHandle(h) };
        }
    }
}

/// [`RING_OBJECT_SDDL`] as a security descriptor, freed on drop.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn new() -> Result<Self> {
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the SDDL is a NUL-terminated wide string alive for the call and `sd` is a
        // live out-parameter; the descriptor is LocalAlloc'd and freed in `drop`.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(RING_OBJECT_SDDL),
                SDDL_REVISION_1,
                &mut sd,
                None,
            )?;
        }
        Ok(Self(sd))
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: core::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        }
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: the descriptor ConvertStringSecurityDescriptorToSecurityDescriptorW
        // allocated, freed once.
        unsafe {
            let _ = LocalFree(HLOCAL(self.0.0));
        }
    }
}

/// A random nonce is never already taken, so an existing object means someone else made it.
fn fresh() -> Result<()> {
    // SAFETY: reads the calling thread's last-error value, set by the create just before.
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        return Err(Error::from(E_FAIL));
    }
    Ok(())
}

/// Lay out the header as a host would before `IOCTL_SET_FRAME_RING`.
fn init_header(section: HANDLE, req: &CreateNamedRingRequest) -> Result<()> {
    // SAFETY: `section` is the live section just created, at least HEADER_BYTES long.
    let view = unsafe {
        MapViewOfFile(
            section,
            FILE_MAP_READ | FILE_MAP_WRITE,
            0,
            0,
            ring::HEADER_BYTES,
        )
    };
    if view.Value.is_null() {
        return Err(Error::from_win32());
    }
    // The view is page-aligned and HEADER_BYTES long; AtomicU64 has u64's layout.
    #[allow(clippy::cast_ptr_alignment)]
    let words = view.Value.cast::<AtomicU64>().cast_const();
    // SAFETY: as above; the slice is dropped before the view is unmapped below.
    let words = unsafe { core::slice::from_raw_parts(words, ring::HEADER_WORDS) };
    if let Some(header) = Header::new(words) {
        header.init(Layout {
            kind: Kind::KeyedMutex,
            slot_count: req.slot_count,
            width: req.width,
            height: req.height,
            format: req.format,
            generation: req.generation,
        });
    }
    // SAFETY: our own view, mapped above and unmapped once.
    let _ = unsafe { UnmapViewOfFile(view) };
    Ok(())
}

/// Create the ring `req` describes on `device` (which must be on `req`'s adapter). On error
/// nothing created here stays open.
pub fn create(req: &CreateNamedRingRequest, device: &ID3D11Device) -> Result<Created> {
    let mut nonce = [0u8; 16];
    // SAFETY: fills the live local buffer from the system RNG.
    unsafe { BCryptGenRandom(None, &mut nonce, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok()?;
    let descriptor = Descriptor::new()?;
    let sa = descriptor.attributes();
    let name = |object| HSTRING::from(ring_object_name(&nonce, object).as_str());
    let mut owned = Owned(Vec::with_capacity(2 + req.slot_count as usize));

    // SAFETY: a new pagefile-backed section; `sa` and the name outlive the call.
    let section = unsafe {
        CreateFileMappingW(
            INVALID_HANDLE_VALUE,
            Some(&sa),
            PAGE_READWRITE,
            0,
            ring::SECTION_BYTES as u32,
            &name(RingObject::Header),
        )
    }?;
    owned.0.push(section);
    fresh()?;
    init_header(section, req)?;

    // Auto-reset: the host takes the newest frame per wake-up.
    // SAFETY: a new event; `sa` and the name outlive the call.
    let event = unsafe { CreateEventW(Some(&sa), false, false, &name(RingObject::Event)) }?;
    owned.0.push(event);
    fresh()?;

    let desc = D3D11_TEXTURE2D_DESC {
        Width: req.width,
        Height: req.height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT(req.format as i32),
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: (D3D11_RESOURCE_MISC_SHARED_NTHANDLE.0 | D3D11_RESOURCE_MISC_SHARED_KEYEDMUTEX.0)
            as u32,
    };
    let mut textures = Vec::with_capacity(req.slot_count as usize);
    for slot in 0..req.slot_count {
        let mut texture = None;
        // SAFETY: `desc` is a live local and `texture` a live out-parameter.
        unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }?;
        let resource: IDXGIResource1 = texture.ok_or_else(|| Error::from(E_FAIL))?.cast()?;
        // The NT handle keeps the texture alive once `resource` drops; the worker opens it
        // with OpenSharedResource1 like a host's.
        // SAFETY: `sa` and the name outlive the call.
        let handle = unsafe {
            resource.CreateSharedHandle(
                Some(&sa),
                (DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE).0,
                &name(RingObject::Texture(slot)),
            )
        }?;
        owned.0.push(handle);
        textures.push(handle.0 as usize as u64);
    }
    let request = req.frame_ring_request(
        section.0 as usize as u64,
        event.0 as usize as u64,
        &textures,
    );
    owned.keep();
    Ok(Created { nonce, request })
}

/// Close the handles of a [`Created`] ring that was not adopted after all.
pub fn close(request: &SetFrameRingRequest) {
    for h in request.handles() {
        // SAFETY: handles `create` made and nobody adopted, closed once here.
        let _ = unsafe { CloseHandle(HANDLE(h as usize as *mut core::ffi::c_void)) };
    }
}
