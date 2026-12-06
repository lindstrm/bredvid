//! Bredvid: the driver's half of `IOCTL_CREATE_NAMED_RING`
//! (`bredvid_display_proto::control::CreateNamedRingRequest`).
//!
//! Bredvid's host runs as the logged-in user, so it cannot duplicate handles into this
//! WUDFHost (LocalService) the way Rubylight's service-hosted host does for its
//! `IOCTL_SET_FRAME_RING` (which Bredvid's copy dropped). Instead the driver creates the ring
//! here: a header section, an event and keyed-mutex textures on the adapter the host names
//! (the one rendering the monitor), each a named object in the global namespace (`Global\`
//! needs no privilege in session 0, where WUDFHost runs) with the security descriptor
//! `ring_object_sddl` builds for the requesting user's SID (`crate::caller`), so only SYSTEM
//! and that user can open them. The host opens them by the names `ring_object_name` derives
//! from the random nonce in the reply. Every handle is owned from the moment it exists, so
//! a step that fails closes what came before it, and the finished ring is a `RingHandles`.

use bredvid_display_proto::control::{
    CreateNamedRingRequest, RingObject, ring_object_name, ring_object_sddl,
};
use bredvid_display_proto::ring;
use windows::Win32::Foundation::{
    E_FAIL, E_INVALIDARG, ERROR_ALREADY_EXISTS, GetLastError, HLOCAL, INVALID_HANDLE_VALUE,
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
};
use windows::Win32::System::Threading::CreateEventW;
use windows::core::{Error, HSTRING, Interface, Result};

use crate::frame_ring::RingHandles;
use crate::worker::{OwnedHandle, OwnedView};

/// [`ring_object_sddl`] for one user as a security descriptor, freed on drop.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    /// `sid` is the requesting user's string SID; anything else is `E_INVALIDARG`.
    fn new(sid: &str) -> Result<Self> {
        let sddl = ring_object_sddl(sid).ok_or_else(|| Error::from(E_INVALIDARG))?;
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: the SDDL is a NUL-terminated wide string alive for the call and `sd` is a
        // live out-parameter; the descriptor is LocalAlloc'd and freed in `drop`.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &HSTRING::from(sddl.as_str()),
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

/// Create the ring `req` describes on `device` (which must be on `req`'s adapter), open to
/// SYSTEM and the user whose string SID is `sid` only, and return the nonce its names derive
/// from with the ring itself. On error nothing created here stays open.
pub fn create(
    req: &CreateNamedRingRequest,
    device: &ID3D11Device,
    sid: &str,
) -> Result<([u8; 16], RingHandles)> {
    let descriptor = Descriptor::new(sid)?;
    let mut nonce = [0u8; 16];
    // SAFETY: fills the live local buffer from the system RNG.
    unsafe { BCryptGenRandom(None, &mut nonce, BCRYPT_USE_SYSTEM_PREFERRED_RNG) }.ok()?;
    let sa = descriptor.attributes();
    let name = |object| HSTRING::from(ring_object_name(&nonce, object).as_str());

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
    // SAFETY: the section just created, which nothing else closes.
    let section = unsafe { OwnedHandle::from_raw(section) };
    fresh()?;
    // SAFETY: `section` is live and SECTION_BYTES long, at least HEADER_BYTES.
    let base = unsafe {
        MapViewOfFile(
            section.as_raw(),
            FILE_MAP_READ | FILE_MAP_WRITE,
            0,
            0,
            ring::HEADER_BYTES,
        )
    };
    if base.Value.is_null() {
        return Err(Error::from_win32());
    }
    // SAFETY: `base` is the one view of `section`, mapped just above.
    let view = unsafe { OwnedView::from_raw(base.Value, section) };

    // Auto-reset: the host takes the newest frame per wake-up.
    // SAFETY: a new event; `sa` and the name outlive the call.
    let event = unsafe { CreateEventW(Some(&sa), false, false, &name(RingObject::Event)) }?;
    // SAFETY: the event just created, which nothing else closes.
    let event = unsafe { OwnedHandle::from_raw(event) };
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
        // with OpenSharedResource1.
        // SAFETY: `sa` and the name outlive the call.
        let handle = unsafe {
            resource.CreateSharedHandle(
                Some(&sa),
                (DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE).0,
                &name(RingObject::Texture(slot)),
            )
        }?;
        // SAFETY: the shared handle just created, which nothing else closes.
        textures.push(unsafe { OwnedHandle::from_raw(handle) });
    }
    Ok((nonce, RingHandles::new(req, view, event, textures)))
}
