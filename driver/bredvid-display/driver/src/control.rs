//! The control plane (`EvtIddCxDeviceIoControl`): the `bredvid_display_proto::control`
//! IOCTLs.
//!
//! From punktfunk's pf-vdisplay `control.rs` by Enrico Bühler (unom), MIT OR Apache-2.0.
//!
//! [`dispatch`] wraps the raw request in a [`Request`] token once and hands it to a handler
//! by value; completing consumes the token, so every path completes exactly once. Every verb
//! is scoped to the calling process, and every IOCTL counts as that process's heartbeat.

use bredvid_display_proto::control::{
    self, AddReply, AddRequest, CAP_FENCE_RING, CAP_FRAME_RING, CAP_HARDWARE_CURSOR, CAP_HDR,
    CAP_NAMED_RING, CAP_SCOPED_CLEAR, CAP_UPDATE_MODES, ClearFrameRingRequest,
    ClearHardwareCursorRequest, CreateNamedRingReply, CreateNamedRingRequest, INFO_MAGIC,
    InfoReply, RenderAdapterRequest, SessionRequest, SetFenceRingRequest, SetFrameRingRequest,
    SetHardwareCursorRequest, UpdateModesRequest,
};
use bredvid_display_proto::{PROTOCOL_VERSION, modes, ring};
use wdk_sys::{NTSTATUS, WDFREQUEST};

use crate::frame_ring::RingHandles;
use crate::hardware_cursor::CursorHandles;
use crate::wdf::Request;
use crate::{
    STATUS_BUFFER_TOO_SMALL, STATUS_INVALID_PARAMETER, STATUS_NOT_FOUND, STATUS_NOT_SUPPORTED,
    STATUS_SUCCESS,
};

/// Dispatch one control IOCTL and complete the request.
///
/// # Safety
/// `request` is the framework-provided request of an `EvtIddCxDeviceIoControl` call.
pub unsafe fn dispatch(request: WDFREQUEST, ioctl_code: u32) {
    // SAFETY: `request` is the live request of this callback, the contract `Request::new`
    // requires. Everything below is safe; the token owns completion.
    let request = unsafe { Request::new(request) };
    let _power = crate::adapter::POWER_GATE
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if !crate::adapter::powered() {
        request.complete(crate::STATUS_DEVICE_BUSY);
        return;
    }
    let owner = request.requestor_pid();
    crate::watchdog::ping(owner, request.file_object());
    match ioctl_code {
        control::IOCTL_GET_INFO => {
            let reply = InfoReply {
                magic: INFO_MAGIC,
                protocol_version: PROTOCOL_VERSION,
                watchdog_timeout_ms: crate::watchdog::WATCHDOG_TIMEOUT_S * 1000,
                max_monitors: modes::MAX_MONITOR_ID,
                max_ring_slots: ring::MAX_SLOTS as u32,
                caps: CAP_FRAME_RING
                    | CAP_HDR
                    | CAP_UPDATE_MODES
                    | CAP_SCOPED_CLEAR
                    | CAP_FENCE_RING
                    | CAP_HARDWARE_CURSOR
                    | CAP_NAMED_RING,
                driver_version: driver_version(),
            };
            reply_with(request, &reply.encode());
        }
        control::IOCTL_ADD => add(owner, request),
        control::IOCTL_REMOVE => with_session(request, |s| {
            if crate::monitor::remove_monitor(owner, s) {
                STATUS_SUCCESS
            } else {
                STATUS_NOT_FOUND
            }
        }),
        control::IOCTL_UPDATE_MODES => {
            let st = match read(
                &request,
                UpdateModesRequest::SIZE,
                UpdateModesRequest::decode,
            ) {
                Ok(r) => crate::monitor::update_monitor_modes(
                    owner,
                    r.session_id,
                    r.width,
                    r.height,
                    r.refresh_mhz,
                ),
                Err(st) => st,
            };
            request.complete(st);
        }
        control::IOCTL_HEARTBEAT => with_session(request, |s| {
            // Session 0 only proves the caller alive; a named one must still exist.
            if s == 0 || crate::monitor::alive(owner, s) {
                STATUS_SUCCESS
            } else {
                STATUS_NOT_FOUND
            }
        }),
        control::IOCTL_SET_RENDER_ADAPTER => {
            let st = match read(
                &request,
                RenderAdapterRequest::SIZE,
                RenderAdapterRequest::decode,
            ) {
                Ok(r) => {
                    // As for ADD: a refused adapter init gets its second chance here.
                    if crate::adapter::adapter().is_none() {
                        crate::adapter::retry_init();
                    }
                    crate::adapter::set_render_adapter(owner, r.luid_low, r.luid_high)
                }
                Err(st) => st,
            };
            request.complete(st);
        }
        control::IOCTL_SET_FENCE_RING => {
            match read(
                &request,
                SetFenceRingRequest::SIZE,
                SetFenceRingRequest::decode,
            ) {
                Ok(r) => set_ring(
                    owner,
                    request,
                    &r.ring,
                    Some((r.written_fence, r.released_fence)),
                ),
                Err(st) => request.complete(st),
            }
        }
        // The default keyed-mutex transport, also used by hosts before CAP_FENCE_RING.
        control::IOCTL_SET_FRAME_RING => {
            match read(
                &request,
                SetFrameRingRequest::SIZE,
                SetFrameRingRequest::decode,
            ) {
                Ok(r) => set_ring(owner, request, &r, None),
                Err(st) => request.complete(st),
            }
        }
        // Bredvid: the ring made here, for a host that runs as the logged-in user.
        control::IOCTL_CREATE_NAMED_RING => {
            match read(
                &request,
                CreateNamedRingRequest::SIZE,
                CreateNamedRingRequest::decode,
            ) {
                Ok(r) => create_named_ring(owner, request, &r),
                Err(st) => request.complete(st),
            }
        }
        control::IOCTL_CLEAR_FRAME_RING => {
            with_session(request, |s| crate::monitor::clear_frame_ring(owner, s))
        }
        control::IOCTL_CLEAR_FRAME_RING_GENERATION => {
            let st = match read(
                &request,
                ClearFrameRingRequest::SIZE,
                ClearFrameRingRequest::decode,
            ) {
                Ok(r) => {
                    crate::monitor::clear_frame_ring_generation(owner, r.session_id, r.generation)
                }
                Err(st) => st,
            };
            request.complete(st);
        }
        control::IOCTL_SET_HARDWARE_CURSOR => {
            match read(
                &request,
                SetHardwareCursorRequest::SIZE,
                SetHardwareCursorRequest::decode,
            ) {
                Ok(r) => set_hardware_cursor(owner, request, &r),
                Err(st) => request.complete(st),
            }
        }
        control::IOCTL_CLEAR_HARDWARE_CURSOR => {
            let st = match read(
                &request,
                ClearHardwareCursorRequest::SIZE,
                ClearHardwareCursorRequest::decode,
            ) {
                Ok(r) => crate::monitor::clear_hardware_cursor(owner, r.session_id, r.generation),
                Err(st) => st,
            };
            request.complete(st);
        }
        control::IOCTL_QUERY_MONITOR => {
            match read(&request, SessionRequest::SIZE, SessionRequest::decode) {
                Ok(r) => match crate::monitor::find_session(owner, r.session_id) {
                    Some(m) => reply_with(request, &m.status().encode()),
                    None => request.complete(STATUS_NOT_FOUND),
                },
                Err(st) => request.complete(st),
            }
        }
        control::IOCTL_CLEAR_ALL => {
            crate::monitor::clear_all(owner);
            request.complete(STATUS_SUCCESS);
        }
        control::IOCTL_DRAIN_LOG => {
            let lines = crate::log::drain(request.output_buffer_len());
            // Nothing queued completes with zero bytes rather than a zero-length copy.
            let st = if lines.is_empty() {
                STATUS_SUCCESS
            } else {
                request.copy_to_output(&lines)
            };
            request.complete(st);
        }
        _ => request.complete(STATUS_NOT_SUPPORTED),
    }
}

/// `major << 16 | minor << 8 | patch` of this build.
fn driver_version() -> u32 {
    let part = |s: &str| s.parse::<u32>().unwrap_or(0) & 0xFF;
    (part(env!("CARGO_PKG_VERSION_MAJOR")) << 16)
        | (part(env!("CARGO_PKG_VERSION_MINOR")) << 8)
        | part(env!("CARGO_PKG_VERSION_PATCH"))
}

/// Read an exactly-sized request. A buffer of any other length is `INVALID_PARAMETER`.
fn read<T, E>(
    request: &Request,
    size: usize,
    decode: impl FnOnce(&[u8]) -> Result<T, E>,
) -> Result<T, NTSTATUS> {
    let (bytes, len) = request.input_bytes(size)?;
    if len != size {
        return Err(STATUS_INVALID_PARAMETER);
    }
    decode(&bytes).map_err(|_| STATUS_INVALID_PARAMETER)
}

fn with_session(request: Request, act: impl FnOnce(u64) -> NTSTATUS) {
    let st = match read(&request, SessionRequest::SIZE, SessionRequest::decode) {
        Ok(r) => act(r.session_id),
        Err(st) => st,
    };
    request.complete(st);
}

/// Copy a reply into the output buffer and complete with its length.
fn reply_with(request: Request, bytes: &[u8]) {
    if request.output_buffer_len() < bytes.len() {
        request.complete(STATUS_BUFFER_TOO_SMALL);
        return;
    }
    let st = request.copy_to_output(bytes);
    request.complete(st);
}

/// `IOCTL_ADD`: create the caller's monitor and reply with where it landed.
fn add(owner: u32, request: Request) {
    let req = match read(&request, AddRequest::SIZE, AddRequest::decode) {
        Ok(r) => r,
        Err(st) => {
            request.complete(st);
            return;
        }
    };
    // A refused adapter init is never retried by PnP; the host's ADD retries are the second
    // chance.
    if crate::adapter::adapter().is_none() {
        crate::adapter::retry_init();
    }
    match crate::monitor::create_monitor(owner, &req) {
        Ok((monitor_id, target_id, luid_low, luid_high)) => {
            let reply = AddReply {
                adapter_luid_low: luid_low,
                adapter_luid_high: luid_high,
                target_id,
                monitor_id,
                // This WUDFHost, where the host duplicates the ring's handles. It is ours
                // alone (`ProcessSharingDisabled`) and dies with the device.
                wudf_pid: std::process::id(),
            };
            reply_with(request, &reply.encode());
        }
        Err(st) => request.complete(st),
    }
}

/// `IOCTL_SET_FENCE_RING` and `IOCTL_SET_FRAME_RING`: adopt the ring's handles (with a fence
/// ring's `(written, released)` fences) for the caller's monitor. Success means the driver
/// owns every handle in the request; any failure means it owns none.
fn set_ring(owner: u32, request: Request, req: &SetFrameRingRequest, fences: Option<(u64, u64)>) {
    let Some(monitor) = crate::monitor::find_session(owner, req.session_id) else {
        request.complete(STATUS_NOT_FOUND);
        return;
    };
    let handles = match RingHandles::adopt(req, fences) {
        Ok(h) => h,
        Err(st) => {
            request.complete(st);
            return;
        }
    };
    let kind = handles.kind();
    match monitor.set_ring(handles) {
        Ok(displaced) => {
            dbglog!(
                "[bvdd] SET_FRAME_RING: target {} {:?} ring {} ({} slots {}x{} format {})",
                monitor.target_id(),
                kind,
                req.generation,
                req.slot_count,
                req.width,
                req.height,
                req.format
            );
            // The old ring's handles close once the worker lets go of it too.
            drop(displaced);
            request.complete(STATUS_SUCCESS);
        }
        Err(handles) => {
            // Torn down meanwhile: give the handles back for the host to reap without closing.
            handles.into_unowned();
            request.complete(STATUS_NOT_FOUND);
        }
    }
}

/// `IOCTL_CREATE_NAMED_RING` (Bredvid): create a keyed-mutex ring as named objects on the
/// requested adapter ([`crate::named_ring`]), adopt it as `IOCTL_SET_FRAME_RING` would and
/// reply with the nonce its names derive from. The driver owns every object it made: on any
/// failure they are closed again.
fn create_named_ring(owner: u32, request: Request, req: &CreateNamedRingRequest) {
    let Some(monitor) = crate::monitor::find_session(owner, req.session_id) else {
        request.complete(STATUS_NOT_FOUND);
        return;
    };
    let luid = windows::Win32::Foundation::LUID {
        LowPart: req.adapter_luid_low,
        HighPart: req.adapter_luid_high,
    };
    let Some(device) = crate::direct_3d_device::pooled_device(luid) else {
        dbglog!(
            "[bvdd] CREATE_NAMED_RING: no device on adapter {:08x}:{:08x}",
            req.adapter_luid_high,
            req.adapter_luid_low
        );
        request.complete(STATUS_INVALID_PARAMETER);
        return;
    };
    let created = match crate::named_ring::create(req, &device.device) {
        Ok(created) => created,
        Err(e) => {
            dbglog!("[bvdd] CREATE_NAMED_RING: creating the ring failed: {e:?}");
            request.complete(crate::STATUS_INSUFFICIENT_RESOURCES);
            return;
        }
    };
    let handles = match RingHandles::adopt(&created.request, None) {
        Ok(h) => h,
        Err(st) => {
            crate::named_ring::close(&created.request);
            request.complete(st);
            return;
        }
    };
    match monitor.set_ring(handles) {
        Ok(displaced) => {
            dbglog!(
                "[bvdd] CREATE_NAMED_RING: target {} ring {} ({} slots {}x{} format {})",
                monitor.target_id(),
                req.generation,
                req.slot_count,
                req.width,
                req.height,
                req.format
            );
            drop(displaced);
            let reply = CreateNamedRingReply {
                nonce: created.nonce,
            };
            reply_with(request, &reply.encode());
        }
        Err(handles) => {
            // Torn down meanwhile: these handles are ours, so they close here.
            drop(handles);
            request.complete(STATUS_NOT_FOUND);
        }
    }
}

/// `IOCTL_SET_HARDWARE_CURSOR`: adopt the cursor section and event handles and start the
/// monitor's hardware-cursor worker. Success means the driver owns every handle in the
/// request; any failure means it owns none.
fn set_hardware_cursor(owner: u32, request: Request, req: &SetHardwareCursorRequest) {
    let Some(monitor) = crate::monitor::find_session(owner, req.session_id) else {
        request.complete(STATUS_NOT_FOUND);
        return;
    };
    let handles = match CursorHandles::adopt(req) {
        Ok(h) => h,
        Err(st) => {
            request.complete(st);
            return;
        }
    };
    match monitor.set_hardware_cursor(handles) {
        Ok(()) => {
            dbglog!(
                "[bvdd] SET_HARDWARE_CURSOR: target {} gen {} ({}x{})",
                monitor.target_id(),
                req.generation,
                req.max_width,
                req.max_height
            );
            request.complete(STATUS_SUCCESS);
        }
        Err((handles, st)) => {
            handles.into_unowned();
            request.complete(st);
        }
    }
}
