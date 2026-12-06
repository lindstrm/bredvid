//! Bredvid's named frame ring (`IOCTL_CREATE_NAMED_RING`): the driver creates the ring's
//! header section, event and keyed-mutex textures itself, as named objects in the global
//! namespace, and the host opens them by name.
//!
//! Why: Rubylight's host runs as a service and duplicates the handles it created into the
//! driver's WUDFHost. Bredvid's host is an ordinary program
//! run by the logged-in user, who may not open WUDFHost (LocalService) with
//! `PROCESS_DUP_HANDLE`, and may not create a section in the global namespace. The driver
//! can do both: it runs in session 0, where `Global\` needs no privilege. It names every
//! object after a random nonce it returns in the reply, gives each the security descriptor
//! [`RING_OBJECT_SDDL`], and then adopts its own handles as the keyed-mutex
//! [`super::SetFrameRingRequest`] that [`CreateNamedRingRequest`]'s shape describes. The ring
//! logic, the header and the keyed-mutex hand-over are Rubylight's.

use alloc::string::String;
use core::fmt::Write as _;

use super::{Reader, SetFrameRingRequest, WireError, Writer};
use crate::{modes, ring};

/// The security descriptor of every named ring object: full access for SYSTEM and
/// administrators; read, write and execute for interactive users (the logged-in user running
/// Bredvid's host), and no one else. Protected, so nothing is inherited.
///
/// Interactive users get no `WRITE_DAC`, `WRITE_OWNER` or `DELETE`, so nobody can rewrite an
/// object's DACL. Each generic right maps to what the host opens with: the section's
/// `GENERIC_READ | GENERIC_WRITE` cover `FILE_MAP_READ | FILE_MAP_WRITE`, the textures'
/// cover `DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE`, and the event needs
/// `GENERIC_EXECUTE`, which is where an event's `SYNCHRONIZE` is (`GRGW` alone would fail the
/// host's `OpenEvent`).
///
/// Every interactive user still qualifies, so another logged-on user (fast user switching,
/// RDP) could open this user's ring by its name, which `\BaseNamedObjects` lists. Narrowing
/// the ACE to the requesting user's SID (request impersonation) comes before the driver is
/// Bredvid's default.
pub const RING_OBJECT_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGWGX;;;IU)";

/// Name prefix of every named ring object.
pub const RING_OBJECT_PREFIX: &str = "Global\\BredvidDisplay-";

/// One of a named ring's objects.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RingObject {
    /// The header section (`CreateFileMapping`, [`ring::SECTION_BYTES`] long).
    Header,
    /// The event the driver sets after each publish.
    Event,
    /// Texture slot `n` (`IDXGIResource1::CreateSharedHandle` with a name).
    Texture(u32),
}

/// The name of `object` in the ring whose reply carried `nonce`:
/// `Global\BredvidDisplay-<32 hex digits>-header`, `-event` or `-slot<n>`. A name may hold
/// no backslash after the namespace prefix.
#[must_use]
pub fn ring_object_name(nonce: &[u8; 16], object: RingObject) -> String {
    let mut name = String::from(RING_OBJECT_PREFIX);
    for b in nonce {
        let _ = write!(name, "{b:02x}");
    }
    let _ = match object {
        RingObject::Header => write!(name, "-header"),
        RingObject::Event => write!(name, "-event"),
        RingObject::Texture(n) => write!(name, "-slot{n}"),
    };
    name
}

/// [`super::IOCTL_CREATE_NAMED_RING`] input: the ring a keyed-mutex
/// [`SetFrameRingRequest`] would describe, without handles.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CreateNamedRingRequest {
    pub session_id: u64,
    /// Non-zero and new for every ring of this monitor, as [`SetFrameRingRequest::generation`].
    pub generation: u32,
    pub slot_count: u32,
    pub width: u32,
    pub height: u32,
    /// A `DXGI_FORMAT`: [`ring::FORMAT_BGRA8`] or [`ring::FORMAT_RGBA16F`].
    pub format: u32,
    /// The adapter to create the textures on, which must be the one rendering the monitor
    /// ([`super::MonitorStatus`]'s render LUID once a swap chain is assigned).
    pub adapter_luid_low: u32,
    pub adapter_luid_high: i32,
}

impl CreateNamedRingRequest {
    pub const SIZE: usize = 40;

    #[must_use]
    pub fn encode(&self) -> [u8; Self::SIZE] {
        Writer::new()
            .u64(self.session_id)
            .u32(self.generation)
            .u32(self.slot_count)
            .u32(self.width)
            .u32(self.height)
            .u32(self.format)
            .u32(self.adapter_luid_low)
            .i32(self.adapter_luid_high)
            .u32(0)
            .finish()
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        let mut r = Reader::new(bytes, Self::SIZE)?;
        let request = Self {
            session_id: r.u64(),
            generation: r.u32(),
            slot_count: r.u32(),
            width: r.u32(),
            height: r.u32(),
            format: r.u32(),
            adapter_luid_low: r.u32(),
            adapter_luid_high: r.i32(),
        };
        if r.u32() != 0 {
            return Err(WireError::Invalid("reserved"));
        }
        request.validate()?;
        Ok(request)
    }

    pub fn validate(&self) -> Result<(), WireError> {
        if self.session_id == 0 {
            return Err(WireError::Invalid("session id"));
        }
        if self.generation == 0 || self.generation > ring::Token::GENERATION_MASK {
            return Err(WireError::Invalid("generation"));
        }
        if !(ring::MIN_SLOTS..=ring::MAX_SLOTS).contains(&(self.slot_count as usize)) {
            return Err(WireError::Invalid("slot count"));
        }
        if !(1..=modes::MAX_DIMENSION).contains(&self.width)
            || !(1..=modes::MAX_DIMENSION).contains(&self.height)
        {
            return Err(WireError::Invalid("size"));
        }
        if !ring::supported_format(self.format) {
            return Err(WireError::Invalid("format"));
        }
        if self.adapter_luid_low == 0 && self.adapter_luid_high == 0 {
            return Err(WireError::Invalid("adapter"));
        }
        Ok(())
    }

    /// The keyed-mutex ring request the driver adopts once it has created the objects:
    /// `header_section`, `event` and `textures[..slot_count]` are its own handle values.
    #[must_use]
    pub fn frame_ring_request(
        &self,
        header_section: u64,
        event: u64,
        textures: &[u64],
    ) -> SetFrameRingRequest {
        let mut slots = [0; ring::MAX_SLOTS];
        for (slot, &texture) in slots
            .iter_mut()
            .zip(textures.iter().take(self.slot_count as usize))
        {
            *slot = texture;
        }
        SetFrameRingRequest {
            session_id: self.session_id,
            generation: self.generation,
            slot_count: self.slot_count,
            width: self.width,
            height: self.height,
            format: self.format,
            header_bytes: ring::SECTION_BYTES as u32,
            adapter_luid_low: self.adapter_luid_low,
            adapter_luid_high: self.adapter_luid_high,
            header_section,
            event,
            textures: slots,
        }
    }
}

/// [`super::IOCTL_CREATE_NAMED_RING`] output.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CreateNamedRingReply {
    /// Random per ring; [`ring_object_name`] turns it into the objects' names. Never all
    /// zero.
    pub nonce: [u8; 16],
}

impl CreateNamedRingReply {
    pub const SIZE: usize = 32;

    #[must_use]
    pub fn encode(&self) -> [u8; Self::SIZE] {
        Writer::new().bytes(&self.nonce).u64(0).u64(0).finish()
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        let mut r = Reader::new(bytes, Self::SIZE)?;
        let reply = Self { nonce: r.take() };
        if reply.nonce == [0; 16] {
            return Err(WireError::Invalid("nonce"));
        }
        Ok(reply)
    }
}
