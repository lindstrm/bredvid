//! Windows screen capture on the GPU: Desktop Duplication, the pointer drawn
//! on top, then BGRA -> NV12 with the D3D11 video processor so the hardware
//! encoder can take the frame without it ever leaving video memory.
//!
//! [`Gpu`] (the device) and [`Nv12`] (the conversion) are shared with the
//! display driver's frame source (`idd.rs`).

use crate::cursor::{self, Kind, Shape};
use std::mem::ManuallyDrop;
use std::thread;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::{Interface, Result as WinResult};

/// NV12 frames in flight; the encoder reads them asynchronously.
const RING: usize = 4;
/// While duplication is lost, look the display up again this often: a VDD
/// reload (another device's display being added, or a new mode) re-creates
/// every virtual display, and the old output object stays dead.
const REFIND_EVERY: Duration = Duration::from_millis(500);
/// Gone (not just busy, as behind a UAC prompt) for this long: give up, so
/// the session ends without CLOSE and the device reconnects by itself.
const GONE_FOR: Duration = Duration::from_secs(10);

pub trait Context<T> {
    fn ctx(self, what: &str) -> Result<T, String>;
}

impl<T> Context<T> for WinResult<T> {
    fn ctx(self, what: &str) -> Result<T, String> {
        self.map_err(|e| format!("{what}: {e}"))
    }
}

#[derive(Default)]
struct Pointer {
    visible: bool,
    x: i32,
    y: i32,
    shape: Option<Shape>,
}

/// A Direct3D 11 device on one GPU, set up for the video processor and for
/// Media Foundation (which uses it from its own threads).
pub struct Gpu {
    pub device: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
    /// The adapter's LUID, to pick the encoder on the same GPU.
    pub luid: u64,
    pub adapter_name: String,
}

impl Gpu {
    pub fn new(adapter: &IDXGIAdapter1) -> Result<Self, String> {
        unsafe {
            let desc = adapter.GetDesc1().ctx("adapter")?;
            let luid = desc.AdapterLuid;
            let luid = (u64::from(luid.HighPart as u32) << 32) | u64::from(luid.LowPart);
            let name_end = desc.Description.iter().position(|&c| c == 0).unwrap_or(0);
            let adapter_name = String::from_utf16_lossy(&desc.Description[..name_end]);
            let mut device = None;
            let mut ctx = None;
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut ctx),
            )
            .ctx("Direct3D 11 device")?;
            let device: ID3D11Device = device.ok_or("no Direct3D 11 device")?;
            let ctx = ctx.ok_or("no Direct3D 11 context")?;
            // Media Foundation uses the device from its own threads.
            let _ = device
                .cast::<ID3D11Multithread>()
                .ctx("ID3D11Multithread")?
                .SetMultithreadProtected(true);
            Ok(Self {
                device,
                ctx,
                luid,
                adapter_name,
            })
        }
    }
}

/// BGRA -> NV12 with the D3D11 video processor, into a ring of [`RING`]
/// textures because the encoder reads them asynchronously.
pub struct Nv12 {
    /// What gets converted: copy (or draw) the frame here, then [`Nv12::convert`].
    pub input: ID3D11Texture2D,
    vctx: ID3D11VideoContext,
    vp: ID3D11VideoProcessor,
    input_view: ID3D11VideoProcessorInputView,
    out: Vec<(ID3D11Texture2D, ID3D11VideoProcessorOutputView)>,
    next: usize,
}

pub struct Capture {
    pub gpu: Gpu,
    pub width: u32,
    pub height: u32,
    output: IDXGIOutput1,
    /// `display::Output::id` of what is captured, to find it again after a
    /// driver reload; empty: don't look.
    display_id: String,
    /// While duplication is lost: when the display was last looked up
    /// again, and since when it has been missing.
    looked: Option<Instant>,
    missing: Option<Instant>,
    dup: Option<IDXGIOutputDuplication>,
    /// The latest desktop image, without the pointer.
    desktop: ID3D11Texture2D,
    pointer: Pointer,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    scratch: Vec<u8>,
    /// Its input is desktop + pointer.
    nv12: Nv12,
}

impl Nv12 {
    pub fn new(gpu: &Gpu, width: u32, height: u32, fps: u32) -> Result<Self, String> {
        unsafe {
            let input = texture(
                &gpu.device,
                width,
                height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
            )?;
            let vdev: ID3D11VideoDevice = gpu.device.cast().ctx("video device")?;
            let vctx: ID3D11VideoContext = gpu.ctx.cast().ctx("video context")?;
            let rate = DXGI_RATIONAL {
                Numerator: fps,
                Denominator: 1,
            };
            let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: width,
                InputHeight: height,
                OutputFrameRate: rate,
                OutputWidth: width,
                OutputHeight: height,
                Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
            };
            let vp_enum = vdev
                .CreateVideoProcessorEnumerator(&content)
                .ctx("video processor")?;
            let vp = vdev
                .CreateVideoProcessor(&vp_enum, 0)
                .ctx("video processor")?;
            // In: full-range RGB. Out: BT.709 limited range, what decoders assume.
            vctx.VideoProcessorSetStreamColorSpace(
                &vp,
                0,
                &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 },
            );
            vctx.VideoProcessorSetOutputColorSpace(
                &vp,
                &D3D11_VIDEO_PROCESSOR_COLOR_SPACE {
                    _bitfield: (1 << 2) | (1 << 4), // YCbCr_Matrix = 709, Nominal_Range = 16-235
                },
            );
            vctx.VideoProcessorSetStreamFrameFormat(&vp, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            vctx.VideoProcessorSetStreamAutoProcessingMode(&vp, 0, false);

            let mut input_view = None;
            vdev.CreateVideoProcessorInputView(
                &input,
                &vp_enum,
                &D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
                    FourCC: 0,
                    ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
                    Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                        Texture2D: D3D11_TEX2D_VPIV {
                            MipSlice: 0,
                            ArraySlice: 0,
                        },
                    },
                },
                Some(&mut input_view),
            )
            .ctx("video processor input")?;
            let input_view = input_view.ok_or("no video processor input view")?;

            let mut out = Vec::with_capacity(RING);
            for _ in 0..RING {
                let tex = texture(
                    &gpu.device,
                    width,
                    height,
                    DXGI_FORMAT_NV12,
                    D3D11_BIND_RENDER_TARGET.0 as u32,
                )?;
                let mut view = None;
                vdev.CreateVideoProcessorOutputView(
                    &tex,
                    &vp_enum,
                    &D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                        ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                        Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 {
                            Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 },
                        },
                    },
                    Some(&mut view),
                )
                .ctx("video processor output")?;
                out.push((tex, view.ok_or("no video processor output view")?));
            }

            Ok(Self {
                input,
                vctx,
                vp,
                input_view,
                out,
                next: 0,
            })
        }
    }

    /// [`Nv12::input`] as an NV12 texture for the encoder.
    pub fn convert(&mut self) -> Result<ID3D11Texture2D, String> {
        unsafe {
            let (tex, view) = &self.out[self.next];
            let mut stream = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                OutputIndex: 0,
                InputFrameOrField: 0,
                PastFrames: 0,
                FutureFrames: 0,
                ppPastSurfaces: std::ptr::null_mut(),
                pInputSurface: ManuallyDrop::new(Some(self.input_view.clone())),
                ppFutureSurfaces: std::ptr::null_mut(),
                ppPastSurfacesRight: std::ptr::null_mut(),
                pInputSurfaceRight: ManuallyDrop::new(None),
                ppFutureSurfacesRight: std::ptr::null_mut(),
            }];
            let result = self.vctx.VideoProcessorBlt(&self.vp, view, 0, &stream);
            ManuallyDrop::drop(&mut stream[0].pInputSurface);
            result.ctx("BGRA to NV12")?;
            self.next = (self.next + 1) % RING;
            Ok(tex.clone())
        }
    }
}

impl Capture {
    /// `display_id` is the output's `display::Output::id`, used to find it
    /// again if the driver re-creates it (empty: never look).
    pub fn new(adapter: u32, output: u32, fps: u32, display_id: &str) -> Result<Self, String> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1().ctx("DXGI")?;
            let dxgi_adapter = factory.EnumAdapters1(adapter).ctx("adapter")?;
            let output: IDXGIOutput1 = dxgi_adapter
                .EnumOutputs(output)
                .ctx("display")?
                .cast()
                .ctx("display")?;
            let r = output.GetDesc().ctx("display")?.DesktopCoordinates;
            let (width, height) = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
            if width % 2 != 0 || height % 2 != 0 {
                return Err(format!("the display is {width}x{height}; use an even size"));
            }
            let gpu = Gpu::new(&dxgi_adapter)?;
            let desktop = texture(
                &gpu.device,
                width,
                height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                D3D11_BIND_SHADER_RESOURCE.0 as u32,
            )?;
            let nv12 = Nv12::new(&gpu, width, height, fps)?;
            let mut capture = Self {
                gpu,
                width,
                height,
                output,
                display_id: display_id.to_string(),
                looked: None,
                missing: None,
                dup: None,
                desktop,
                pointer: Pointer::default(),
                staging: None,
                scratch: Vec::new(),
                nv12,
            };
            capture.dup = Some(capture.duplicate()?);
            Ok(capture)
        }
    }

    fn duplicate(&self) -> Result<IDXGIOutputDuplication, String> {
        unsafe {
            let r = self.output.GetDesc().ctx("display")?.DesktopCoordinates;
            let size = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
            if size != (self.width, self.height) {
                return Err(format!(
                    "the display changed from {}x{} to {}x{}; reconnect",
                    self.width, self.height, size.0, size.1
                ));
            }
            self.output.DuplicateOutput(&self.gpu.device).map_err(|e| {
                match e.code() {
                    DXGI_ERROR_UNSUPPORTED => "Desktop Duplication isn't supported on this display (on a laptop with two GPUs, set the virtual display's GPU in Virtual Driver Control)".into(),
                    DXGI_ERROR_NOT_CURRENTLY_AVAILABLE => "too many apps are capturing this display".into(),
                    _ => format!("Desktop Duplication: {e}"),
                }
            })
        }
    }

    /// After a driver reload the old output object never works again: look
    /// the display up by its ID (on this GPU) and capture the new object.
    /// Fails once it has been missing for [`GONE_FOR`].
    fn find_again(&mut self) -> Result<(), String> {
        let now = Instant::now();
        if self.display_id.is_empty() || self.looked.is_some_and(|t| now - t < REFIND_EVERY) {
            return Ok(());
        }
        self.looked = Some(now);
        match find_output(self.gpu.luid, &self.display_id) {
            Some(output) => {
                self.output = output;
                self.missing = None;
                Ok(())
            }
            None => {
                let since = *self.missing.get_or_insert(now);
                if now - since >= GONE_FOR {
                    Err(
                        "the virtual display went away (the driver reloaded?); connect again"
                            .into(),
                    )
                } else {
                    Ok(())
                }
            }
        }
    }

    /// Waits up to `timeout` for the screen or the pointer to change; returns
    /// whether either did.
    pub fn update(&mut self, timeout: Duration) -> Result<bool, String> {
        let Some(dup) = self.dup.clone() else {
            // Lost (UAC prompt, lock screen, mode change, driver reload);
            // retry now and then.
            thread::sleep(Duration::from_millis(100));
            match self.duplicate() {
                Ok(d) => {
                    self.dup = Some(d);
                    (self.looked, self.missing) = (None, None);
                }
                Err(e) if e.contains("changed from") => return Err(e),
                Err(_) => self.find_again()?,
            }
            return Ok(false);
        };
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        let ms = timeout.as_millis().min(u128::from(u32::MAX)) as u32;
        if let Err(e) = unsafe { dup.AcquireNextFrame(ms, &mut info, &mut resource) } {
            return match e.code() {
                DXGI_ERROR_WAIT_TIMEOUT => Ok(false),
                DXGI_ERROR_ACCESS_LOST => {
                    self.dup = None;
                    Ok(false)
                }
                _ => Err(format!("AcquireNextFrame: {e}")),
            };
        }
        let changed = self.take_frame(&dup, &info, resource);
        unsafe {
            let _ = dup.ReleaseFrame();
        }
        changed
    }

    fn take_frame(
        &mut self,
        dup: &IDXGIOutputDuplication,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        resource: Option<IDXGIResource>,
    ) -> Result<bool, String> {
        let mut changed = false;
        unsafe {
            if info.LastPresentTime != 0
                && let Some(resource) = resource
            {
                let frame: ID3D11Texture2D = resource.cast().ctx("desktop frame")?;
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                frame.GetDesc(&mut desc);
                if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
                    return Err("the virtual display is in HDR; turn HDR off for it in Windows display settings".into());
                }
                self.gpu.ctx.CopyResource(&self.desktop, &frame);
                changed = true;
            }
            if info.LastMouseUpdateTime != 0 {
                let p = &info.PointerPosition;
                let visible = p.Visible.as_bool();
                if visible || self.pointer.visible {
                    changed = true;
                }
                self.pointer.visible = visible;
                self.pointer.x = p.Position.x;
                self.pointer.y = p.Position.y;
            }
            if info.PointerShapeBufferSize > 0 {
                let mut data = vec![0u8; info.PointerShapeBufferSize as usize];
                let mut needed = 0;
                let mut si = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
                dup.GetFramePointerShape(
                    data.len() as u32,
                    data.as_mut_ptr().cast(),
                    &mut needed,
                    &mut si,
                )
                .ctx("pointer shape")?;
                let kind = match DXGI_OUTDUPL_POINTER_SHAPE_TYPE(si.Type as i32) {
                    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME => Some(Kind::Monochrome),
                    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR => Some(Kind::Color),
                    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR => Some(Kind::MaskedColor),
                    _ => None,
                };
                self.pointer.shape = kind.map(|kind| Shape {
                    kind,
                    width: si.Width,
                    height: if kind == Kind::Monochrome {
                        si.Height / 2
                    } else {
                        si.Height
                    },
                    pitch: si.Pitch,
                    data,
                });
                changed = true;
            }
        }
        Ok(changed)
    }

    /// The current screen with the pointer, as an NV12 texture for the encoder.
    pub fn frame(&mut self) -> Result<ID3D11Texture2D, String> {
        unsafe {
            self.gpu.ctx.CopyResource(&self.nv12.input, &self.desktop);
        }
        self.draw_pointer()?;
        self.nv12.convert()
    }

    fn draw_pointer(&mut self) -> Result<(), String> {
        let p = &self.pointer;
        let Some(shape) = p.shape.as_ref().filter(|_| p.visible) else {
            return Ok(());
        };
        let Some(c) = cursor::clip(p.x, p.y, shape.width, shape.height, self.width, self.height)
        else {
            return Ok(());
        };
        unsafe {
            if !matches!(self.staging, Some((_, w, h)) if w >= c.w && h >= c.h) {
                let (w, h) = (shape.width.max(c.w), shape.height.max(c.h));
                let mut desc = texture_desc(w, h, DXGI_FORMAT_B8G8R8A8_UNORM, 0);
                desc.Usage = D3D11_USAGE_STAGING;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                let mut tex = None;
                self.gpu
                    .device
                    .CreateTexture2D(&desc, None, Some(&mut tex))
                    .ctx("pointer texture")?;
                self.staging = Some((tex.ok_or("no pointer texture")?, w, h));
            }
            let staging = &self.staging.as_ref().expect("created above").0;
            let region = D3D11_BOX {
                left: c.x,
                top: c.y,
                front: 0,
                right: c.x + c.w,
                bottom: c.y + c.h,
                back: 1,
            };
            self.gpu.ctx.CopySubresourceRegion(
                staging,
                0,
                0,
                0,
                0,
                &self.desktop,
                0,
                Some(&region),
            );
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.gpu
                .ctx
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .ctx("pointer texture")?;
            let row = c.w as usize * 4;
            self.scratch.resize(row * c.h as usize, 0);
            for y in 0..c.h as usize {
                let src = (mapped.pData as *const u8).add(y * mapped.RowPitch as usize);
                std::ptr::copy_nonoverlapping(src, self.scratch[y * row..].as_mut_ptr(), row);
            }
            self.gpu.ctx.Unmap(staging, 0);
            cursor::draw(shape, &c, &mut self.scratch, row);
            self.gpu.ctx.UpdateSubresource(
                &self.nv12.input,
                0,
                Some(&region),
                self.scratch.as_ptr().cast(),
                row as u32,
                0,
            );
        }
        Ok(())
    }
}

/// The output whose `display::Output::id` is `id`, on the adapter with
/// `luid` (the capture device only works there), from a fresh DXGI factory.
fn find_output(luid: u64, id: &str) -> Option<IDXGIOutput1> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut a = 0;
        while let Ok(adapter) = factory.EnumAdapters1(a) {
            a += 1;
            let l = adapter.GetDesc1().ok()?.AdapterLuid;
            if (u64::from(l.HighPart as u32) << 32) | u64::from(l.LowPart) != luid {
                continue;
            }
            let mut o = 0;
            while let Ok(output) = adapter.EnumOutputs(o) {
                o += 1;
                let Ok(desc) = output.GetDesc() else {
                    continue;
                };
                let monitor = crate::display::monitor_id(&desc.DeviceName);
                let name = crate::display::wide(&desc.DeviceName);
                let found = if monitor.is_empty() {
                    name == id
                } else {
                    monitor == id
                };
                if found {
                    return output.cast().ok();
                }
            }
        }
        None
    }
}

fn texture_desc(width: u32, height: u32, format: DXGI_FORMAT, bind: u32) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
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
        BindFlags: bind,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    }
}

pub(crate) fn texture(
    device: &ID3D11Device,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
    bind: u32,
) -> Result<ID3D11Texture2D, String> {
    let mut tex = None;
    unsafe {
        device
            .CreateTexture2D(
                &texture_desc(width, height, format, bind),
                None,
                Some(&mut tex),
            )
            .ctx("texture")?;
    }
    tex.ok_or_else(|| "no texture".into())
}
