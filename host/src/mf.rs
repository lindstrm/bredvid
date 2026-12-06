//! Windows' hardware H.264 encoder (a Media Foundation transform from the GPU
//! vendor), fed NV12 textures straight from the capture device.

use crate::capture::Context;
use std::mem::ManuallyDrop;
use windows::Win32::Foundation::{VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::Graphics::Direct3D11::{ID3D11Device, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::System::Variant::{VARIANT, VT_BOOL, VT_UI4};
use windows::core::Interface;

pub enum Event {
    NeedInput,
    HaveOutput,
}

pub struct Output {
    pub pts_100ns: i64,
    pub key: bool,
    pub data: Vec<u8>,
}

pub struct Encoder {
    pub name: String,
    transform: IMFTransform,
    events: IMFMediaEventGenerator,
    codec: ICodecAPI,
    _manager: IMFDXGIDeviceManager,
    activate: IMFActivate,
    fps: u32,
}

impl Encoder {
    /// The first hardware encoder that accepts `device`, preferring the ones
    /// on the same GPU. Each failure is logged.
    pub fn new(
        device: &ID3D11Device,
        luid: u64,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
    ) -> Result<Self, String> {
        let mut last = "no hardware H.264 encoder found; update the GPU driver".to_string();
        for activate in unsafe { candidates(luid) }? {
            let name =
                unsafe { friendly_name(&activate) }.unwrap_or_else(|| "hardware encoder".into());
            match Self::open(
                activate.clone(),
                name.clone(),
                device,
                width,
                height,
                fps,
                bitrate_kbps,
            ) {
                Ok(e) => return Ok(e),
                Err(e) => {
                    crate::log::say(format!("  {name}: {e}"));
                    unsafe {
                        let _ = activate.ShutdownObject();
                    }
                    last = format!("{name}: {e}");
                }
            }
        }
        Err(last)
    }

    #[allow(clippy::too_many_arguments)]
    fn open(
        activate: IMFActivate,
        name: String,
        device: &ID3D11Device,
        width: u32,
        height: u32,
        fps: u32,
        bitrate_kbps: u32,
    ) -> Result<Self, String> {
        unsafe {
            let transform: IMFTransform = activate.ActivateObject().ctx("starting the encoder")?;
            let attrs = transform.GetAttributes().ctx("encoder attributes")?;
            if attrs.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) == 0 {
                return Err(format!("{name} isn't an asynchronous encoder"));
            }
            attrs
                .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                .ctx("unlocking the encoder")?;
            let _ = attrs.SetUINT32(&MF_LOW_LATENCY, 1);

            let mut token = 0;
            let mut manager = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager).ctx("DXGI device manager")?;
            let manager = manager.ok_or("no DXGI device manager")?;
            manager
                .ResetDevice(device, token)
                .ctx("DXGI device manager")?;
            transform
                .ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)
                .ctx("giving the encoder the GPU")?;

            let bps = bitrate_kbps.saturating_mul(1000);
            let size = (u64::from(width) << 32) | u64::from(height);
            let rate = (u64::from(fps) << 32) | 1;
            let out = MFCreateMediaType().ctx("media type")?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
                .ctx("media type")?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264)
                .ctx("media type")?;
            out.SetUINT32(&MF_MT_AVG_BITRATE, bps).ctx("media type")?;
            out.SetUINT64(&MF_MT_FRAME_SIZE, size).ctx("media type")?;
            out.SetUINT64(&MF_MT_FRAME_RATE, rate).ctx("media type")?;
            out.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, (1 << 32) | 1)
                .ctx("media type")?;
            out.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                .ctx("media type")?;
            out.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)
                .ctx("media type")?;
            out.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)
                .ctx("media type")?;
            out.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)
                .ctx("media type")?;
            transform
                .SetOutputType(0, &out, 0)
                .ctx("H.264 output type")?;

            let mut i = 0;
            loop {
                let t = transform
                    .GetInputAvailableType(0, i)
                    .map_err(|_| format!("{name} doesn't take NV12 input"))?;
                if t.GetGUID(&MF_MT_SUBTYPE).ok() == Some(MFVideoFormat_NV12) {
                    t.SetUINT64(&MF_MT_FRAME_SIZE, size).ctx("media type")?;
                    t.SetUINT64(&MF_MT_FRAME_RATE, rate).ctx("media type")?;
                    transform.SetInputType(0, &t, 0).ctx("NV12 input type")?;
                    break;
                }
                i += 1;
            }

            let codec: ICodecAPI = transform.cast().ctx("encoder settings")?;
            let settings = [
                (CODECAPI_AVLowLatencyMode, variant_bool(true), "low latency"),
                (
                    CODECAPI_AVEncCommonRateControlMode,
                    variant_u32(eAVEncCommonRateControlMode_CBR.0 as u32),
                    "CBR",
                ),
                (CODECAPI_AVEncCommonMeanBitRate, variant_u32(bps), "bitrate"),
                (CODECAPI_AVEncMPVGOPSize, variant_u32(fps * 2), "GOP size"),
                // No B-frame setting: low-latency mode already rules them out,
                // and NVIDIA's encoder rejects the explicit setting.
            ];
            for (api, value, what) in settings {
                if let Err(e) = codec.SetValue(&api, &value) {
                    crate::log::say(format!("  note: {name} ignored the {what} setting ({e})"));
                }
            }

            for msg in [
                MFT_MESSAGE_COMMAND_FLUSH,
                MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
                MFT_MESSAGE_NOTIFY_START_OF_STREAM,
            ] {
                transform
                    .ProcessMessage(msg, 0)
                    .ctx("starting the encoder")?;
            }
            let events = transform.cast().ctx("encoder events")?;
            Ok(Self {
                name,
                transform,
                events,
                codec,
                _manager: manager,
                activate,
                fps,
            })
        }
    }

    /// The encoder's next request, if it has one.
    pub fn poll(&self) -> Result<Option<Event>, String> {
        unsafe {
            let ev = match self.events.GetEvent(MF_EVENT_FLAG_NO_WAIT) {
                Ok(ev) => ev,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(None),
                Err(e) => return Err(format!("encoder: {e}")),
            };
            if let Ok(status) = ev.GetStatus() {
                status.ok().ctx("encoder")?;
            }
            Ok(match ev.GetType().ctx("encoder event")? as i32 {
                t if t == METransformNeedInput.0 => Some(Event::NeedInput),
                t if t == METransformHaveOutput.0 => Some(Event::HaveOutput),
                _ => None,
            })
        }
    }

    pub fn encode(&self, frame: &ID3D11Texture2D, pts_100ns: i64, key: bool) -> Result<(), String> {
        unsafe {
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, frame, 0, false)
                .ctx("frame buffer")?;
            if let Ok(b2) = buffer.cast::<IMF2DBuffer>() {
                let len = b2.GetContiguousLength().ctx("frame buffer")?;
                buffer.SetCurrentLength(len).ctx("frame buffer")?;
            }
            let sample = MFCreateSample().ctx("frame sample")?;
            sample.AddBuffer(&buffer).ctx("frame sample")?;
            sample.SetSampleTime(pts_100ns).ctx("frame sample")?;
            sample
                .SetSampleDuration(10_000_000 / i64::from(self.fps))
                .ctx("frame sample")?;
            if key {
                let _ = self
                    .codec
                    .SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &variant_u32(1));
            }
            self.transform.ProcessInput(0, &sample, 0).ctx("encoding")
        }
    }

    /// Collects the frame the encoder announced with `HaveOutput`.
    pub fn output(&self) -> Result<Option<Output>, String> {
        unsafe {
            let info = self
                .transform
                .GetOutputStreamInfo(0)
                .ctx("encoder output")?;
            let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
            let sample = if info.dwFlags & provides != 0 {
                None
            } else {
                let s = MFCreateSample().ctx("output sample")?;
                let b = MFCreateMemoryBuffer(info.cbSize.max(1 << 20)).ctx("output sample")?;
                s.AddBuffer(&b).ctx("output sample")?;
                Some(s)
            };
            let mut buf = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(sample),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0;
            let result = self.transform.ProcessOutput(0, &mut buf, &mut status);
            let sample = ManuallyDrop::take(&mut buf[0].pSample);
            drop(ManuallyDrop::take(&mut buf[0].pEvents));
            match result {
                Ok(()) => {}
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let t = self
                        .transform
                        .GetOutputAvailableType(0, 0)
                        .ctx("encoder output type")?;
                    self.transform
                        .SetOutputType(0, &t, 0)
                        .ctx("encoder output type")?;
                    return Ok(None);
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(None),
                Err(e) => return Err(format!("encoder output: {e}")),
            }
            let Some(sample) = sample else {
                return Ok(None);
            };
            let pts_100ns = sample.GetSampleTime().unwrap_or(0);
            let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let buffer = sample.ConvertToContiguousBuffer().ctx("encoder output")?;
            let mut ptr = std::ptr::null_mut();
            let mut len = 0;
            buffer
                .Lock(&mut ptr, None, Some(&mut len))
                .ctx("encoder output")?;
            let data = std::slice::from_raw_parts(ptr, len as usize).to_vec();
            let _ = buffer.Unlock();
            Ok(Some(Output {
                pts_100ns,
                key,
                data,
            }))
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            // Hardware encoders hold GPU resources until shut down explicitly.
            let _ = self.activate.ShutdownObject();
        }
    }
}

/// Hardware H.264 encoders to try: the ones Windows ties to the GPU with
/// `luid`, or failing that all of them, same-GPU ones first.
unsafe fn candidates(luid: u64) -> Result<Vec<IMFActivate>, String> {
    unsafe {
        let input = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_NV12,
        };
        let output = MFT_REGISTER_TYPE_INFO {
            guidMajorType: MFMediaType_Video,
            guidSubtype: MFVideoFormat_H264,
        };
        let flags = MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER;
        let take = |list: *mut Option<IMFActivate>, count: u32| -> Vec<IMFActivate> {
            if list.is_null() {
                return Vec::new();
            }
            let items = std::slice::from_raw_parts_mut(list, count as usize)
                .iter_mut()
                .filter_map(Option::take)
                .collect();
            CoTaskMemFree(Some(list as *const _));
            items
        };

        let mut attrs = None;
        MFCreateAttributes(&mut attrs, 1).ctx("encoder search")?;
        let attrs = attrs.ok_or("encoder search")?;
        attrs
            .SetBlob(&MFT_ENUM_ADAPTER_LUID, &luid.to_le_bytes())
            .ctx("encoder search")?;
        let (mut list, mut count) = (std::ptr::null_mut(), 0);
        let on_gpu = match MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            Some(&input),
            Some(&output),
            &attrs,
            &mut list,
            &mut count,
        ) {
            Ok(()) => take(list, count),
            Err(_) => Vec::new(),
        };
        if !on_gpu.is_empty() {
            return Ok(on_gpu);
        }

        let (mut list, mut count) = (std::ptr::null_mut(), 0);
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        )
        .ctx("looking for a hardware H.264 encoder")?;
        let mut all = take(list, count);
        let same_gpu = |a: &IMFActivate| {
            let mut b = [0u8; 8];
            a.GetBlob(&MFT_ENUM_ADAPTER_LUID, &mut b, None).is_ok() && u64::from_le_bytes(b) == luid
        };
        all.sort_by_key(|a| !same_gpu(a));
        Ok(all)
    }
}

unsafe fn friendly_name(a: &IMFActivate) -> Option<String> {
    unsafe {
        let len = a.GetStringLength(&MFT_FRIENDLY_NAME_Attribute).ok()? as usize;
        let mut buf = vec![0u16; len + 1];
        a.GetString(&MFT_FRIENDLY_NAME_Attribute, &mut buf, None)
            .ok()?;
        Some(String::from_utf16_lossy(&buf[..len]))
    }
}

fn variant_u32(v: u32) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_UI4;
        inner.Anonymous.ulVal = v;
    }
    var
}

fn variant_bool(v: bool) -> VARIANT {
    let mut var = VARIANT::default();
    unsafe {
        let inner = &mut *var.Anonymous.Anonymous;
        inner.vt = VT_BOOL;
        inner.Anonymous.boolVal = if v { VARIANT_TRUE } else { VARIANT_FALSE };
    }
    var
}
