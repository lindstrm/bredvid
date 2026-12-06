//! Frame-ring control payloads: `IOCTL_CLEAR_FRAME_RING_GENERATION`'s input, and the
//! keyed-mutex ring the driver adopts once `IOCTL_CREATE_NAMED_RING` has created it.
//!
//! Part of Rubylight's virtual display control plane, based on punktfunk's `pf-driver-proto`
//! by Enrico Bühler (unom), MIT OR Apache-2.0 (<https://github.com/unom/punktfunk>).

use super::{Reader, WireError, Writer};
use crate::{modes, ring};

/// [`super::IOCTL_CLEAR_FRAME_RING_GENERATION`] input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClearFrameRingRequest {
    pub session_id: u64,
    /// The [`SetFrameRingRequest::generation`] of the ring to drop.
    pub generation: u32,
}

impl ClearFrameRingRequest {
    pub const SIZE: usize = 16;

    #[must_use]
    pub fn encode(&self) -> [u8; Self::SIZE] {
        Writer::new()
            .u64(self.session_id)
            .u32(self.generation)
            .u32(0)
            .finish()
    }

    pub fn decode(bytes: &[u8]) -> Result<Self, WireError> {
        let mut r = Reader::new(bytes, Self::SIZE)?;
        let request = Self {
            session_id: r.u64(),
            generation: r.u32(),
        };
        if request.generation == 0 {
            return Err(WireError::Invalid("generation"));
        }
        Ok(request)
    }
}

/// A keyed-mutex ring as the driver adopts it: what
/// [`super::CreateNamedRingRequest::frame_ring_request`] makes of a named ring once its
/// objects exist. Every handle is the driver's own, created in its WUDFHost; no IOCTL carries
/// this struct (Rubylight's `IOCTL_SET_FRAME_RING`, which took the handle values from the
/// caller, is gone).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SetFrameRingRequest {
    pub session_id: u64,
    /// Non-zero and new for every ring of this monitor. It is stamped into each publish
    /// token, so a frame an old ring left behind is never read from the new one.
    pub generation: u32,
    pub slot_count: u32,
    pub width: u32,
    pub height: u32,
    /// A `DXGI_FORMAT`: [`ring::FORMAT_BGRA8`] or [`ring::FORMAT_RGBA16F`].
    pub format: u32,
    /// Bytes of the header section, at least [`ring::HEADER_BYTES`].
    pub header_bytes: u32,
    /// The adapter the textures were created on, which must be the one rendering the
    /// monitor.
    pub adapter_luid_low: u32,
    pub adapter_luid_high: i32,
    /// The header section (`CreateFileMapping`), mapped read-write by the driver.
    pub header_section: u64,
    /// The event the driver sets after each publish.
    pub event: u64,
    /// Shared NT handles of `slot_count` keyed-mutex textures; the rest are `0`.
    pub textures: [u64; ring::MAX_SLOTS],
}

impl SetFrameRingRequest {
    pub fn validate(&self) -> Result<(), WireError> {
        if self.session_id == 0 {
            return Err(WireError::Invalid("session id"));
        }
        if self.generation == 0 || self.generation > ring::Token::GENERATION_MASK {
            return Err(WireError::Invalid("generation"));
        }
        let slots = self.slot_count as usize;
        if !(ring::MIN_SLOTS..=ring::MAX_SLOTS).contains(&slots) {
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
        if (self.header_bytes as usize) < ring::HEADER_BYTES {
            return Err(WireError::Invalid("header size"));
        }
        if self.header_section == 0 || self.event == 0 {
            return Err(WireError::Invalid("handle"));
        }
        let (used, unused) = self.textures.split_at(slots);
        if used.contains(&0) || unused.iter().any(|&t| t != 0) {
            return Err(WireError::Invalid("textures"));
        }
        Ok(())
    }

    /// Every handle value the request carries, for the driver to close when a ring it
    /// created is not adopted after all.
    pub fn handles(&self) -> impl Iterator<Item = u64> + '_ {
        [self.header_section, self.event]
            .into_iter()
            .chain(self.textures.iter().copied())
            .filter(|&h| h != 0)
    }
}
