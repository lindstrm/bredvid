//! bredvid-display: Bredvid's UMDF IddCx display driver, a renamed copy of Rubylight's
//! rubylight-vdisplay by Ramazan Kara (<https://github.com/RamazanKara/Rubylight>), MIT OR
//! Apache-2.0. Bredvid's changes: its own identity (hardware ID, service, files, interface
//! GUID, EDID), an INF that lets interactive users open the control device,
//! `IOCTL_CREATE_NAMED_RING` (`named_ring`), so its host can run as the logged-in user, every
//! verb and frame ring scoped to the user the request came from (`caller`), and none of
//! Rubylight's verbs that adopt handle values from the caller (frame ring, fence ring,
//! hardware cursor).
//!
//! Rubylight's driver is based on punktfunk's pf-vdisplay by Enrico Bühler (unom), MIT OR
//! Apache-2.0 (<https://github.com/unom/punktfunk>). Rubylight keeps its IddCx skeleton, monitor and
//! mode handling, owner-scoped control plane and watchdog, and replaces the in-driver encoder
//! with a frame push: each composed frame is copied into a texture ring the host shares, and
//! the host converts and encodes it (`bredvid_display_proto::ring`).
//!
//! The driver is FFI-bound by nature (IddCx DDIs, D3D11, cross-process shared textures), so
//! it is unsafe-audited rather than unsafe-free: every `unsafe {}` carries its proof and an
//! `unsafe fn` body is not one big unsafe block (workspace lints).

#![allow(non_snake_case, clippy::missing_safety_doc, linker_messages)]

#[macro_use]
mod log;
mod adapter;
mod callbacks;
mod caller;
mod control;
mod direct_3d_device;
mod entry;
mod frame_retry;
mod frame_ring;
mod lifecycle;
mod monitor;
mod named_ring;
mod registry;
mod ring_handoff;
mod swap_chain_processor;
mod watchdog;
mod wdf;
mod worker;

use bredvid_display_proto::control::status;
use wdk_sys::NTSTATUS;

pub(crate) const STATUS_SUCCESS: NTSTATUS = status::SUCCESS;
pub(crate) const STATUS_NOT_IMPLEMENTED: NTSTATUS = 0xC000_0002u32 as NTSTATUS;
pub(crate) const STATUS_NOT_FOUND: NTSTATUS = status::NOT_FOUND;
pub(crate) const STATUS_NOT_SUPPORTED: NTSTATUS = status::NOT_SUPPORTED;
pub(crate) const STATUS_INVALID_PARAMETER: NTSTATUS = status::INVALID_PARAMETER;
pub(crate) const STATUS_BUFFER_TOO_SMALL: NTSTATUS = status::BUFFER_TOO_SMALL;
pub(crate) const STATUS_ACCESS_DENIED: NTSTATUS = status::ACCESS_DENIED;
pub(crate) const STATUS_DEVICE_BUSY: NTSTATUS = status::DEVICE_BUSY;
pub(crate) const STATUS_INSUFFICIENT_RESOURCES: NTSTATUS = status::INSUFFICIENT_RESOURCES;
pub(crate) const STATUS_IO_TIMEOUT: NTSTATUS = status::IO_TIMEOUT;

/// IddCx in stub mode requires the driver to export its minimum framework version. `10` is
/// IddCx 1.10, the truthful floor: the drain loop calls `ReleaseAndAcquireBuffer2` (1.10) and
/// `SetRealtimeGPUPriority` (1.9). Windows 11 22H2 ships 1.9 and 23H2 (build 22631) ships 1.10
/// (Microsoft's IddCx versions table), so older builds refuse to bind instead of dispatching
/// past the framework's DDI table.
#[unsafe(no_mangle)]
pub static IddMinimumVersionRequired: wdk_sys::ULONG = 10;
