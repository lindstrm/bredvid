//! The contract between the Bredvid host and the Bredvid display driver.
//!
//! Bredvid's copy of Rubylight's `rubylight-vdisplay-proto` by Ramazan Kara
//! (<https://github.com/RamazanKara/Rubylight>), itself based on punktfunk's
//! `pf-driver-proto` by Enrico Bühler (unom), all MIT OR Apache-2.0
//! (<https://github.com/unom/punktfunk>). The interface GUID, hardware ID and magics are
//! Bredvid's own, so this driver never answers Rubylight's, punktfunk's or
//! libvirtualdisplay's host. Bredvid adds [`control::IOCTL_CREATE_NAMED_RING`]: the driver
//! creates the frame ring itself as named objects, because Bredvid's host runs as the
//! logged-in user and cannot duplicate handles into the driver's WUDFHost.
//!
//! Two planes:
//! * [`control`]: `DeviceIoControl` on the driver's device interface. Create, remove and
//!   re-mode virtual monitors, keep a lease alive, pin the render GPU and hand over a frame
//!   ring. Every struct has a fixed little-endian layout encoded by hand, so a one-sided edit
//!   fails the round-trip tests instead of corrupting a request.
//! * [`ring`]: the frame push. The host creates shared textures, a small header section
//!   and an event, duplicates them into the driver's WUDFHost and hands their values over
//!   with [`control::SetFrameRingRequest`]. Keyed mutexes remain the default transport,
//!   including for hosts and drivers from before [`control::CAP_FENCE_RING`]. The optional
//!   [`control::SetFenceRingRequest`] adds written/released fences and per-slot ownership
//!   words. The driver copies each composed frame into a free texture, stamps its present
//!   QPC and signals the event; the host returns it after all GPU readers finish. Pixels
//!   never leave the GPU.
//!
//! [`modes`] and [`edid`] hold the arithmetic the driver advertises to Windows. They live here
//! because the driver only builds under the WDK, and this crate runs `cargo test` anywhere.
#![no_std]

extern crate alloc;
#[cfg(test)]
extern crate std;

pub mod control;
pub mod cursor;
pub mod edid;
pub mod modes;
pub mod ring;

// Exercise the driver's actual GPU-independent retry policy in ordinary workspace CI,
// without linking the WDK driver. This adds no host-driver wire format or public API.
#[cfg(test)]
#[path = "../../bredvid-display/driver/src/cursor_arm.rs"]
mod cursor_arm;
#[cfg(test)]
#[path = "../../bredvid-display/driver/src/frame_retry.rs"]
mod frame_retry;
#[cfg(test)]
#[path = "../../bredvid-display/driver/src/lifecycle.rs"]
mod lifecycle;

/// Device interface GUID `{b1ffb301-5738-4226-96c9-1653348bc4da}` the driver registers and
/// the host opens. Not Rubylight's `{5e240e6b-...}`, libvirtualdisplay's `{5f894d6c-...}` or
/// punktfunk's `{70667664-...}`.
pub const INTERFACE_GUID_U128: u128 = 0xb1ff_b301_5738_4226_96c9_1653_348b_c4da;

/// `(Data1, Data2, Data3, Data4)` of [`INTERFACE_GUID_U128`]; this crate has no `GUID` type.
#[must_use]
pub const fn interface_guid_fields() -> (u32, u16, u16, [u8; 8]) {
    guid_fields(INTERFACE_GUID_U128)
}

/// Split a GUID written as one hexadecimal number into its four fields.
#[must_use]
pub const fn guid_fields(g: u128) -> (u32, u16, u16, [u8; 8]) {
    (
        (g >> 96) as u32,
        (g >> 80) as u16,
        (g >> 64) as u16,
        (g as u64).to_be_bytes(),
    )
}

/// The root-enumerated hardware ID the INF binds and `devcon install` creates.
pub const HARDWARE_ID: &str = r"Root\BredvidDisplay";

/// Bumped on any incompatible change to either plane. Host and driver ship together, so the
/// host refuses a driver whose [`control::InfoReply::protocol_version`] differs.
pub const PROTOCOL_VERSION: u32 = 1;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_interface_guid_is_our_own() {
        const LIBVIRTUALDISPLAY: u128 = 0x5f89_4d6c_3a69_48a2_86ef_e4c6_7193_2d63;
        const PUNKTFUNK: u128 = 0x7066_7664_7044_5350_a1b2_c3d4_e5f6_0001;
        const SUDOVDA: u128 = 0xe5bc_c234_1e0c_418a_a0d4_ef8b_7501_414d;
        const RUBYLIGHT: u128 = 0x5e24_0e6b_b196_4295_81c3_533c_1000_0c59;
        for other in [LIBVIRTUALDISPLAY, PUNKTFUNK, SUDOVDA, RUBYLIGHT] {
            assert_ne!(INTERFACE_GUID_U128, other);
        }
        assert_eq!(
            interface_guid_fields(),
            (
                0xb1ff_b301,
                0x5738,
                0x4226,
                [0x96, 0xc9, 0x16, 0x53, 0x34, 0x8b, 0xc4, 0xda]
            )
        );
    }
}
