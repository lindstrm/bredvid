//! Bredvid's named frame ring (`IOCTL_CREATE_NAMED_RING`): the driver creates the ring's
//! header section, event and keyed-mutex textures itself, as named objects in the global
//! namespace, and the host opens them by name.
//!
//! Why: Rubylight's host runs as a service and duplicates the handles it created into the
//! driver's WUDFHost. Bredvid's host is an ordinary program run by the logged-in user, who
//! may not open WUDFHost (LocalService) with `PROCESS_DUP_HANDLE`, and may not create a
//! section in the global namespace. The driver can do both: it runs in session 0, where
//! `Global\` needs no privilege. It names every object after a random nonce it returns in
//! the reply and gives each the security descriptor [`ring_object_sddl`] builds for the user
//! who asked, whose SID the driver reads from the request itself. The ring logic, the header
//! and the keyed-mutex hand-over are Rubylight's.

use alloc::string::String;
use core::fmt::Write as _;

use super::{Reader, WireError, Writer};
use crate::{modes, ring};

/// The security descriptor of a named ring's objects, for the user whose SID is `sid` (string
/// form, `S-1-5-21-...`): full access for SYSTEM; read, write and execute for that user, and
/// no one else. Protected, so nothing is inherited. `None` unless `sid` is a well-formed SID
/// string ([`is_sid_string`]), so nothing but a SID can end up in the descriptor.
///
/// The driver passes the SID of the user the `IOCTL_CREATE_NAMED_RING` request came from,
/// read from the request's own security context (`WdfRequestImpersonate`, then the thread's
/// token), never from the request's bytes. So another logged-on user (fast user switching,
/// RDP) can't open the objects, though `\BaseNamedObjects` lists their names. There is no
/// administrators ACE: the requesting user's ACE covers an elevated host of the same user,
/// and an administrator who wants the frames can take them with privileges whatever the DACL
/// says, so the ACE would only widen the default.
///
/// The user gets no `WRITE_DAC`, `WRITE_OWNER` or `DELETE`, so it can't rewrite an object's
/// DACL. Each generic right maps to what the host opens with: the section's `GENERIC_READ |
/// GENERIC_WRITE` cover `FILE_MAP_READ | FILE_MAP_WRITE`, the textures' cover
/// `DXGI_SHARED_RESOURCE_READ | DXGI_SHARED_RESOURCE_WRITE`, and the event needs
/// `GENERIC_EXECUTE`, which is where an event's `SYNCHRONIZE` is (`GRGW` alone would fail the
/// host's `OpenEvent`). The driver (WUDFHost, LocalService) needs no ACE: it holds the
/// handles it created.
#[must_use]
pub fn ring_object_sddl(sid: &str) -> Option<String> {
    is_sid_string(sid).then(|| alloc::format!("D:P(A;;GA;;;SY)(A;;GRGWGX;;;{sid})"))
}

/// Whether `s` is a SID in the string form `ConvertSidToStringSid` writes: `S-1-`, the
/// identifier authority in decimal, then 1 to 15 sub-authorities (`SID_MAX_SUB_AUTHORITIES`),
/// each 1 to 10 decimal digits (a sub-authority is 32 bits). Only digits and dashes, so it can
/// never close an ACE or name an SDDL alias such as `IU` or `WD`.
#[must_use]
pub fn is_sid_string(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("S-1-") else {
        return false;
    };
    let mut parts = 0;
    for part in rest.split('-') {
        if part.is_empty() || part.len() > 10 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return false;
        }
        parts += 1;
    }
    // The authority and at least one sub-authority.
    (2..=16).contains(&parts)
}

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

/// [`super::IOCTL_CREATE_NAMED_RING`] input: the shape of the keyed-mutex ring to create.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CreateNamedRingRequest {
    pub session_id: u64,
    /// Non-zero and new for every ring of this monitor. It is stamped into each publish
    /// token, so a frame an old ring left behind is never read from the new one.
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
