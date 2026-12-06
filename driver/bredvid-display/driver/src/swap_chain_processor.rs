//! The swap-chain worker: one thread per assignment that drains the IddCx swap chain (so the
//! virtual monitor stays a live display) and pushes each composed frame into the monitor's
//! frame ring.
//!
//! From punktfunk's pf-vdisplay `swap_chain_processor.rs` by Enrico Bühler (unom), MIT OR
//! Apache-2.0, with the encode pool replaced by [`OpenRing`].
//!
//! The OS presents the composed desktop through the swap chain and the driver must consume it
//! (acquire, then finished-processing) or the monitor stalls. Inside that window the worker
//! issues exactly one GPU copy into a ring texture, or drops the frame at the ring; it never
//! waits on the host there, because DWM waits on this window for the head.
//!
//! The swap-chain DDIs return an HRESULT-shaped `NTSTATUS`, classified by hand: `>= 0`
//! success, `E_PENDING` nothing composed yet, anything else an abandoned swap chain.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use bredvid_display_proto::ring;
use wdk_sys::iddcx::{
    IDARG_IN_RELEASEANDACQUIREBUFFER2, IDARG_IN_SETREALTIMEGPUPRIORITY,
    IDARG_IN_SWAPCHAINSETDEVICE, IDARG_OUT_RELEASEANDACQUIREBUFFER2, IDDCX_SWAPCHAIN,
};
use wdk_sys::{HANDLE, NTSTATUS, WDFOBJECT, call_unsafe_wdf_function_binding};
use windows::Win32::Foundation::{HANDLE as WHANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Query, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{IDXGIDevice, IDXGIResource};
use windows::Win32::System::Threading::{SetEvent, WaitForMultipleObjects, WaitForSingleObject};
use windows::core::Interface;

use crate::direct_3d_device::Direct3DDevice;
use crate::frame_retry::{BurstPacer, PendingFrame, RetainedSnapshotPolicy, burst_min_interval};
use crate::frame_ring::{Frame, OpenRing, Pushed, RingHandles, qpc_now};
use crate::monitor::Monitor;
use crate::worker::{Mmcss, OwnedHandle, Sendable, wait_pace};

/// `E_PENDING`: the swap chain is valid but DWM composed nothing new.
const E_PENDING: u32 = 0x8000_000A;
/// Idle wait. Rings and stops arrive on the wake event; the timeout only keeps the ring's
/// heartbeat ticking over a desktop that composes nothing, so the host can tell an idle
/// desktop from a stalled worker.
const IDLE_WAIT_MS: u32 = 125;

fn hr_success(hr: NTSTATUS) -> bool {
    hr >= 0
}

/// Raise the swap chain's processing device to realtime GPU priority (default on), so a
/// GPU-saturating game does not starve the copy every frame depends on. `BVDD_NO_RT_GPU`
/// (any value, then a device restart) turns it off.
fn rt_gpu_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| crate::log::knob("BVDD_NO_RT_GPU").is_none())
}

/// Pace sustained over-rate swap-chain bursts (quarantined: default off) so desktop animations
/// on a 1000 Hz virtual display do not run the swap chain at 500+ fps while the stream
/// encodes at 60-144 fps. `BVDD_BURST_PACE=1` (then a device restart) opts in;
/// `BVDD_NO_BURST_PACE` (any value) overrides and forces it off.
fn burst_pace_from_knobs(opt_in: Option<&str>, opt_out: Option<&str>) -> bool {
    if opt_out.is_some() {
        return false;
    }
    opt_in.is_some_and(|v| {
        !matches!(
            v.trim().to_ascii_lowercase().as_str(),
            "" | "0" | "false" | "no" | "off"
        )
    })
}

fn burst_pace_enabled() -> bool {
    use std::sync::OnceLock;
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        burst_pace_from_knobs(
            crate::log::knob("BVDD_BURST_PACE").as_deref(),
            crate::log::knob("BVDD_NO_BURST_PACE").as_deref(),
        )
    })
}

pub struct SwapChainProcessor {
    terminate: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    /// Auto-reset event that ends the worker's idle wait. It closes as a field, after `Drop`
    /// joined the worker, so [`Self::wake`] never signals a closed handle.
    wake: Option<OwnedHandle>,
    thread: Option<JoinHandle<()>>,
}

struct RunningGuard(Arc<AtomicBool>);

impl Drop for RunningGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl SwapChainProcessor {
    pub fn new() -> Self {
        let wake = OwnedHandle::event(false);
        if wake.is_none() {
            dbglog!("[bvdd] swap-chain: wake event creation failed; timeout-only idle wait");
        }
        Self {
            terminate: Arc::new(AtomicBool::new(false)),
            running: Arc::new(AtomicBool::new(false)),
            wake,
            thread: None,
        }
    }

    /// Whether the swap-chain worker thread is currently live.
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }

    /// End the worker's idle wait so it re-reads the ring. Never blocks.
    pub fn wake(&self) {
        if let Some(h) = &self.wake {
            // SAFETY: our own event, closed only after `Drop` joined the worker.
            let _ = unsafe { SetEvent(h.as_raw()) };
        }
    }

    /// Start the worker for a fresh assignment. It owns `swap_chain` and deletes it before
    /// returning; `monitor` is a weak link, so the worker never keeps its monitor alive.
    pub fn run(
        &mut self,
        swap_chain: IDDCX_SWAPCHAIN,
        device: Arc<Direct3DDevice>,
        available_buffer_event: HANDLE,
        monitor: Weak<Monitor>,
    ) {
        let wake = self.wake.as_ref().map(|h| Sendable(h.as_raw()));
        let available_buffer_event = Sendable(available_buffer_event);
        let swap_chain = Sendable(swap_chain);
        let terminate = self.terminate.clone();
        let running = self.running.clone();
        running.store(true, Ordering::Release);
        let target_id = monitor.upgrade().map_or(0, |m| m.target_id());
        // A worker that never starts still owns the swap chain and must delete it.
        let sc_raw = swap_chain.0;
        let spawned = thread::Builder::new()
            .name("bvdd-swapchain".into())
            .spawn(move || {
                let _running = RunningGuard(running);
                // Rebind the whole wrappers so the closure captures them, not their `!Send`
                // fields.
                let swap_chain = swap_chain;
                let wake = wake;
                let available_buffer_event = available_buffer_event;
                let _mmcss = Mmcss::distribution("swap-chain");
                Self::run_core(
                    swap_chain.0,
                    &device,
                    (wake.map(|w| w.0), available_buffer_event.0),
                    &terminate,
                    &monitor,
                    target_id,
                );
                dbglog!(
                    "[bvdd] swap-chain worker done (target={target_id}); deleting the swap chain"
                );
                // The swap chain goes before the device `Arc` it references.
                // SAFETY: the live swap chain this worker owns; the drain loop has exited.
                unsafe {
                    call_unsafe_wdf_function_binding!(WdfObjectDelete, swap_chain.0 as WDFOBJECT);
                }
            });
        match spawned {
            Ok(join_handle) => self.thread = Some(join_handle),
            Err(e) => {
                self.running.store(false, Ordering::Release);
                dbglog!("[bvdd] swap-chain worker did not start: {e}; deleting the swap chain");
                // SAFETY: the worker never ran, so this is the only reference to the live
                // swap chain IddCx handed over.
                unsafe {
                    call_unsafe_wdf_function_binding!(WdfObjectDelete, sc_raw as WDFOBJECT);
                }
            }
        }
    }

    fn run_core(
        swap_chain: IDDCX_SWAPCHAIN,
        device: &Arc<Direct3DDevice>,
        events: (Option<WHANDLE>, HANDLE),
        terminate: &AtomicBool,
        monitor: &Weak<Monitor>,
        target_id: u32,
    ) {
        let (wake, available_buffer_event) = events;
        // Borrow our reference; IddCx takes its own in SetDevice.
        let dxgi_device = match device.device.cast::<IDXGIDevice>() {
            Ok(d) => d,
            Err(e) => {
                dbglog!("[bvdd] swap-chain: ID3D11Device is not an IDXGIDevice: {e:?}");
                return;
            }
        };
        let set_device = IDARG_IN_SWAPCHAINSETDEVICE {
            pDevice: dxgi_device.as_raw().cast(),
        };
        // A failure means the OS already unassigned this swap chain; returning lets the
        // epilogue delete it so a fresh one is assigned.
        // SAFETY: the swap chain is live; `set_device` points at local storage.
        let hr = unsafe { wdk_iddcx::IddCxSwapChainSetDevice(swap_chain, &set_device) };
        if !hr_success(hr) {
            dbglog!(
                "[bvdd] swap-chain: SetDevice failed ({hr:#x}, target={target_id}); waiting for a fresh swap chain"
            );
            return;
        }
        if rt_gpu_enabled() {
            let rt = IDARG_IN_SETREALTIMEGPUPRIORITY {
                pDevice: dxgi_device.as_raw().cast(),
            };
            // SAFETY: the bound swap chain and its device, alive across the synchronous call.
            let hr = unsafe { wdk_iddcx::IddCxSetRealtimeGPUPriority(swap_chain, &rt) };
            dbglog!(
                "[bvdd] swap-chain: realtime GPU priority -> {hr:#x} (target={target_id}; BVDD_NO_RT_GPU disables)"
            );
        }
        drop(dxgi_device);

        let burst_pace = burst_pace_enabled();
        let pace_timer = if burst_pace {
            let timer = OwnedHandle::high_res_timer();
            dbglog!(
                "[bvdd] swap-chain: burst pacing enabled via BVDD_BURST_PACE (high_res_timer={}, target={target_id})",
                timer.is_some()
            );
            timer
        } else {
            dbglog!(
                "[bvdd] swap-chain: burst pacing disabled by default (target={target_id}; BVDD_BURST_PACE=1 enables)"
            );
            None
        };

        let Some(worker_guard) = WorkerRingGuard::enter(monitor) else {
            return;
        };
        let worker_id = worker_guard.worker_id;
        let mut rings = RingState::default();
        let mut pacer = BurstPacer::default();
        let mut logged_frame = false;
        loop {
            // Checked every pass: during a continuous burst the success branch never reaches
            // a wait, and an unassigned worker would otherwise pin its device.
            if terminate.load(Ordering::Relaxed) {
                break;
            }
            if device.is_removed() {
                dbglog!(
                    "[bvdd] swap-chain: device epoch {} removed (target={target_id}); exiting for reassignment",
                    device.epoch()
                );
                break;
            }
            let Some(owner) = monitor.upgrade() else {
                break;
            };
            if rings.refresh(&owner, device, worker_id) {
                pacer.on_idle();
            }
            // Hand the strong count back before anything blocks.
            drop(owner);
            rings.beat();

            let mut in_args = IDARG_IN_RELEASEANDACQUIREBUFFER2::default();
            #[allow(clippy::cast_possible_truncation)]
            {
                in_args.Size = size_of::<IDARG_IN_RELEASEANDACQUIREBUFFER2>() as u32;
            }
            // Keep the GPU surface (MetaData.pSurface); no system-memory copy.
            in_args.AcquireSystemMemoryBuffer = 0;
            let mut buffer = IDARG_OUT_RELEASEANDACQUIREBUFFER2::default();
            // SAFETY: the swap chain is live; in/out point at local storage.
            let hr: NTSTATUS = unsafe {
                wdk_iddcx::IddCxSwapChainReleaseAndAcquireBuffer2(
                    swap_chain,
                    &mut in_args,
                    &mut buffer,
                )
            };

            if (hr as u32) == E_PENDING {
                let Some(owner) = monitor.upgrade() else {
                    break;
                };
                if rings.retry(&owner, device) {
                    break;
                }
                let wait_ms = rings.wait_ms();
                drop(owner);
                let surface = WHANDLE(available_buffer_event.cast());
                // SAFETY: `surface` is the framework's event, live for this assignment; `w`
                // is this processor's wake event, closed only after this thread joins.
                let waited = unsafe {
                    match wake {
                        Some(w) => WaitForMultipleObjects(&[w, surface], false, wait_ms),
                        None => WaitForSingleObject(surface, wait_ms),
                    }
                };
                if waited == WAIT_OBJECT_0
                    || waited == WAIT_TIMEOUT
                    || waited.0 == WAIT_OBJECT_0.0 + 1
                {
                    continue;
                }
                dbglog!(
                    "[bvdd] swap-chain: idle wait -> {:#x} (target={target_id}); exiting",
                    waited.0
                );
                break;
            } else if hr_success(hr) {
                let acquire_at = Instant::now();
                let frame = Frame {
                    present_qpc: buffer.MetaData.PresentDisplayQPCTime,
                    acquire_qpc: qpc_now(),
                    frame_number: u64::from(buffer.MetaData.PresentationFrameNumber),
                };
                if !logged_frame {
                    dbglog!("[bvdd] swap-chain: first frame acquired (target={target_id})");
                    logged_frame = true;
                }
                let mut lost = false;
                let raw = buffer.MetaData.pSurface as *mut core::ffi::c_void;
                if !raw.is_null() {
                    // SAFETY: `raw` is the live surface IddCx just handed over, carrying the
                    // acquire's reference, which `from_raw` adopts exactly once.
                    let res = unsafe { IDXGIResource::from_raw(raw) };
                    if let Ok(tex) = res.cast::<ID3D11Texture2D>()
                        && let Some(owner) = monitor.upgrade()
                    {
                        lost = rings.push(&owner, device, &tex, frame, acquire_at);
                    }
                }
                // SAFETY: the swap chain is live.
                let hr = unsafe { wdk_iddcx::IddCxSwapChainFinishedProcessingFrame(swap_chain) };
                if !hr_success(hr) || lost {
                    break;
                }
                if burst_pace && !terminate.load(Ordering::Relaxed) {
                    let (active_consumer, rate_mhz) = if rings.is_open() {
                        (true, rings.stream_rate_mhz())
                    } else {
                        (false, 0)
                    };
                    let min_interval = burst_min_interval(active_consumer, rate_mhz);
                    let wait = pacer.on_frame(acquire_at, Instant::now(), min_interval);
                    if !wait.is_zero() {
                        // SAFETY: `wake` is this processor's wake event, closed only after
                        // this thread joins.
                        unsafe { wait_pace(wake, pace_timer.as_ref(), wait) };
                    }
                }
            } else {
                // Abandoned (e.g. DXGI_ERROR_ACCESS_LOST): the OS assigns a new one.
                break;
            }
        }
        // Drain any in-flight GPU work and drop OpenRing/RingHandles before unregistering
        // this worker from the monitor's ring-clear handoff condvar.
        rings.teardown(device);
        drop(worker_guard);
    }
}

impl Drop for SwapChainProcessor {
    fn drop(&mut self) {
        if let Some(handle) = self.thread.take() {
            // Flag first, then wake: the worker re-checks the flag at the loop top.
            self.terminate.store(true, Ordering::Relaxed);
            self.wake();
            let _ = handle.join();
        }
    }
}

/// Tracks one swap-chain worker's presence in `Monitor`'s ring-clear handoff. Entered before
/// the first `monitor.ring()` read and dropped only after `RingState::teardown` drained D3D11
/// and dropped `OpenRing`/`RingHandles`.
struct WorkerRingGuard {
    monitor: Weak<Monitor>,
    worker_id: u64,
}

impl WorkerRingGuard {
    fn enter(monitor: &Weak<Monitor>) -> Option<Self> {
        let owner = monitor.upgrade()?;
        let worker_id = owner.enter_ring_worker();
        Some(Self {
            monitor: monitor.clone(),
            worker_id,
        })
    }
}

impl Drop for WorkerRingGuard {
    fn drop(&mut self) {
        if let Some(owner) = self.monitor.upgrade() {
            owner.exit_ring_worker(self.worker_id);
        }
    }
}

/// The worker's view of the monitor's ring: the generation it last read and the ring opened
/// on this worker's device.
#[derive(Default)]
struct RingState {
    seen: Option<u64>,
    handles: Option<Arc<RingHandles>>,
    open: Option<OpenRing>,
    drain_query: Option<ID3D11Query>,
    retained: Retained,
}

/// The newest composed image no ring holds. Windows stops presenting a desktop that does not
/// change, so a ring attached to a quiet monitor (a reconnect, or one rebuilt for the real
/// surface) would wait for the next change for its first frame; it is seeded from this
/// instead. A busy current ring also retries this copy when the swap chain becomes idle.
#[derive(Default)]
struct Retained {
    texture: Option<(ID3D11Texture2D, D3D11_TEXTURE2D_DESC)>,
    /// Metadata for this owned image, and whether the current ring still needs it.
    pending: PendingFrame,
    /// When the active ring last published a frame (for idle-gap snapshot detection).
    last_published: Option<Instant>,
    /// When `texture` was last updated with a driver-owned snapshot copy.
    last_retained: Option<Instant>,
}

impl Retained {
    fn matches_shape(&self, desc: &D3D11_TEXTURE2D_DESC) -> bool {
        self.texture.as_ref().is_some_and(|(_, d)| {
            (d.Width, d.Height, d.Format) == (desc.Width, desc.Height, desc.Format)
        })
    }

    /// A texture of `width` x `height` in `format` on `device`, made on first use or when
    /// the shape changes.
    fn texture(
        &mut self,
        device: &Direct3DDevice,
        width: u32,
        height: u32,
        format: DXGI_FORMAT,
    ) -> Option<&ID3D11Texture2D> {
        if !self
            .texture
            .as_ref()
            .is_some_and(|(_, d)| (d.Width, d.Height, d.Format) == (width, height, format))
        {
            self.texture = None;
            self.pending.clear();
            self.last_retained = None;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: 0,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut texture = None;
            // SAFETY: `desc` describes a plain single-sample texture; `texture` is a live
            // local.
            let made = unsafe {
                device
                    .device
                    .CreateTexture2D(&desc, None, Some(&mut texture))
            };
            if let Err(e) = made {
                dbglog!("[bvdd] swap-chain: the retained frame texture failed: {e:?}");
                return None;
            }
            self.texture = texture.map(|t| (t, desc));
        }
        self.texture.as_ref().map(|(t, _)| t)
    }

    /// Keep `surface` as the newest image (queued for active retry on the current ring).
    fn keep(
        &mut self,
        device: &Direct3DDevice,
        surface: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
        frame: Frame,
        now: Instant,
    ) {
        self.keep_with(device, surface, desc, frame, true, now);
    }

    /// Keep a driver-owned copy of a published `surface` without queueing an immediate retry,
    /// so a ring clear or fence-ring replace on an idle desktop can still seed the next ring.
    fn keep_published(
        &mut self,
        device: &Direct3DDevice,
        surface: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
        frame: Frame,
        now: Instant,
    ) {
        self.keep_with(device, surface, desc, frame, false, now);
    }

    fn keep_with(
        &mut self,
        device: &Direct3DDevice,
        surface: &ID3D11Texture2D,
        desc: &D3D11_TEXTURE2D_DESC,
        frame: Frame,
        pending: bool,
        now: Instant,
    ) {
        // An unretainable newer image must not leave an older image eligible for retry.
        self.pending.clear();
        self.last_retained = None;
        if desc.SampleDesc.Count != 1 || desc.ArraySize != 1 || desc.MipLevels > 1 {
            return;
        }
        let Some(texture) = self.texture(device, desc.Width, desc.Height, desc.Format) else {
            return;
        };
        // SAFETY: both live on this device with the same size, format and sample count. The
        // copy is queued before FinishedProcessingFrame; later retries/seeds read only our
        // owned texture, never the IddCx surface or any cleared/fenced host texture.
        unsafe { device.device_context.CopyResource(texture, surface) };
        if pending {
            self.pending.set(frame);
        } else {
            self.pending.mark_published(frame);
        }
        self.last_retained = Some(now);
    }

    /// Take the newest image back from a ring that is going away.
    fn take_from(&mut self, device: &Direct3DDevice, ring: &OpenRing, handles: &RingHandles) {
        self.pending.clear();
        self.last_retained = None;
        let format = DXGI_FORMAT(handles.format as i32);
        let Some(texture) = self.texture(device, handles.width, handles.height, format) else {
            return;
        };
        if let Some(frame) = ring.copy_newest(device, texture) {
            self.pending.set(frame);
            self.last_retained = Some(Instant::now());
        }
    }

    /// Publish the newest image into a freshly opened ring that fits it.
    fn seed(&mut self, device: &Direct3DDevice, ring: &mut OpenRing) {
        let (Some((texture, desc)), Some(current)) = (&self.texture, self.pending.current()) else {
            return;
        };
        if !ring.fits(desc) {
            return;
        }
        // The image is what the monitor still shows, so it is stamped as of now: the host
        // measures a frame's age from these, and the original present predates this ring.
        let now = qpc_now();
        let frame = Frame {
            present_qpc: now,
            acquire_qpc: now,
            frame_number: current.frame_number,
        };
        self.pending.set(frame);
        let pushed = self
            .pending
            .retry(|frame| ring.seed(device, texture, desc, frame));
        dbglog!("[bvdd] frame ring seeded with the retained frame: {pushed:?}");
    }

    fn fits(&self, ring: &OpenRing) -> bool {
        self.pending.is_pending()
            && self
                .texture
                .as_ref()
                .is_some_and(|(_, desc)| ring.fits(desc))
    }

    fn retry(&mut self, device: &Direct3DDevice, ring: &mut OpenRing) -> Option<Pushed> {
        if !self.fits(ring) {
            return None;
        }
        let (texture, desc) = self.texture.as_ref()?;
        self.pending
            .retry(|frame| ring.retry(device, texture, desc, frame))
    }
}

impl RingState {
    /// Drain all GPU work submitted against the open ring, then release `OpenRing` and
    /// `RingHandles` so no cross-process shared textures or fences stay in flight on drop.
    fn close_open_ring(&mut self, device: &Direct3DDevice) {
        if self.open.is_some() {
            device.drain_gpu(&mut self.drain_query);
        }
        self.open = None;
        self.handles = None;
    }

    fn teardown(&mut self, device: &Direct3DDevice) {
        self.close_open_ring(device);
        self.drain_query = None;
    }

    fn is_open(&self) -> bool {
        self.open.is_some()
    }

    fn stream_rate_mhz(&self) -> u32 {
        self.handles
            .as_ref()
            .map_or(0, |h| h.header().stream_rate_mhz())
    }

    /// Re-read the ring when its generation moved, and open it on `device` once per ring.
    /// Returns `true` when the ring generation changed.
    fn refresh(&mut self, monitor: &Monitor, device: &Direct3DDevice, worker_id: u64) -> bool {
        if self.seen == Some(monitor.ring_gen.load(Ordering::Acquire)) {
            return false;
        }
        let (seq, handles) = monitor.ring();
        self.seen = Some(seq);
        if let (Some(open), Some(h)) = (&self.open, &handles)
            && open.is(h)
        {
            monitor.note_ring_settled(worker_id, Some(h.generation), seq);
            return true;
        }
        // Never touch host textures on ring clear (`handles` is `None`) or for a fence ring
        // (no keyed mutex to synchronize cross-process reads against host teardown).
        if handles.is_some()
            && let (Some(open), Some(old)) = (&self.open, &self.handles)
            && !open.is_fenced()
            && self.retained.pending.current().is_none()
        {
            self.retained.take_from(device, open, old);
        }
        self.close_open_ring(device);
        monitor.note_ring_settled(worker_id, None, seq);
        self.handles = handles;
        let Some(h) = &self.handles else {
            return true;
        };
        match OpenRing::open(h.clone(), device) {
            Ok(mut open) => {
                dbglog!(
                    "[bvdd] frame ring {} open: {} x {}x{} format {} (target={})",
                    h.generation,
                    h.slot_count,
                    h.width,
                    h.height,
                    h.format,
                    monitor.target_id()
                );
                monitor.stats.ring_open.store(true, Ordering::Release);
                self.retained.seed(device, &mut open);
                let generation = h.generation;
                self.open = Some(open);
                monitor.note_ring_settled(worker_id, Some(generation), seq);
            }
            Err((status, detail)) => {
                dbglog!(
                    "[bvdd] frame ring {} did not open: status {status} detail {detail:#x}",
                    h.generation
                );
                h.header().set_status(status, detail);
            }
        }
        true
    }

    /// Stamp the drain loop alive into the header.
    fn beat(&self) {
        if let Some(h) = &self.handles {
            h.header().beat(qpc_now());
        }
    }

    /// Try the saved final image once without another swap-chain acquisition. Return true
    /// only for device loss, just as `push` does; slot ownership is never waited for here.
    fn retry(&mut self, monitor: &Monitor, device: &Direct3DDevice) -> bool {
        let Some(open) = &mut self.open else {
            return false;
        };
        match self.retained.retry(device, open) {
            Some(Pushed::Published) => {
                monitor.stats.pushed.fetch_add(1, Ordering::AcqRel);
                false
            }
            Some(Pushed::DeviceLost) => true,
            _ => false,
        }
    }

    fn wait_ms(&self) -> u32 {
        if self
            .open
            .as_ref()
            .is_some_and(|open| self.retained.fits(open))
        {
            self.retained.pending.wait_ms()
        } else {
            IDLE_WAIT_MS
        }
    }

    /// Push one acquired surface. Returns true when the device was lost under it.
    fn push(
        &mut self,
        monitor: &Monitor,
        device: &Direct3DDevice,
        surface: &ID3D11Texture2D,
        frame: Frame,
        now: Instant,
    ) -> bool {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `surface` is live; `desc` is a live local.
        unsafe { surface.GetDesc(&mut desc) };
        // The host sizes its ring from these before it has one.
        let stats = &monitor.stats;
        stats.surface_size.store(
            u64::from(desc.Width) | (u64::from(desc.Height) << 32),
            Ordering::Release,
        );
        stats
            .surface_format
            .store(desc.Format.0 as u32, Ordering::Release);
        stats.acquired.fetch_add(1, Ordering::AcqRel);
        let Some(open) = &mut self.open else {
            if let Some(h) = &self.handles {
                // A ring that did not open still reports what the surface is.
                h.header()
                    .set_surface(desc.Width, desc.Height, desc.Format.0 as u32);
            }
            self.retained.keep(device, surface, &desc, frame, now);
            return false;
        };
        match open.push(device, surface, &desc, frame) {
            Pushed::Published => {
                stats.pushed.fetch_add(1, Ordering::AcqRel);
                let should_retain = RetainedSnapshotPolicy::should_snapshot(
                    self.retained.matches_shape(&desc),
                    self.retained.pending.is_pending(),
                    now,
                    self.retained.last_published,
                    self.retained.last_retained,
                );
                self.retained.last_published = Some(now);
                if should_retain {
                    // Keep a driver-owned copy after the host-facing flush so a ring clear or
                    // fence-ring replace can seed the next ring without reading host textures.
                    self.retained
                        .keep_published(device, surface, &desc, frame, now);
                }
                false
            }
            Pushed::Dropped => {
                // Every texture is the host's; this image is newer than any of them.
                self.retained.keep(device, surface, &desc, frame, now);
                false
            }
            Pushed::Mismatch => {
                // The host rebuilds the ring at this surface's shape; it is seeded from this.
                self.retained.keep(device, surface, &desc, frame, now);
                false
            }
            Pushed::DeviceLost => {
                open.header().set_status(ring::STATUS_DEVICE_LOST, 0);
                true
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::burst_pace_from_knobs;

    #[test]
    fn burst_pace_is_quarantined_off_by_default_and_requires_explicit_opt_in() {
        assert!(!burst_pace_from_knobs(None, None));
        assert!(!burst_pace_from_knobs(Some(""), None));
        assert!(!burst_pace_from_knobs(Some("0"), None));
        assert!(!burst_pace_from_knobs(Some("false"), None));
        assert!(!burst_pace_from_knobs(Some("off"), None));
        assert!(!burst_pace_from_knobs(Some("no"), None));
        assert!(burst_pace_from_knobs(Some("1"), None));
        assert!(burst_pace_from_knobs(Some("true"), None));
        assert!(!burst_pace_from_knobs(Some("1"), Some("1")));
        assert!(!burst_pace_from_knobs(None, Some("1")));
    }
}
