//! `IOCTL_CLEAR_FRAME_RING_GENERATION`'s input.
//!
//! Part of Rubylight's virtual display control plane, based on punktfunk's `pf-driver-proto`
//! by Enrico Bühler (unom), MIT OR Apache-2.0 (<https://github.com/unom/punktfunk>).

use super::{Reader, WireError, Writer};

/// [`super::IOCTL_CLEAR_FRAME_RING_GENERATION`] input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClearFrameRingRequest {
    pub session_id: u64,
    /// The [`super::CreateNamedRingRequest::generation`] of the ring to drop.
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
