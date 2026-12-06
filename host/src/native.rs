//! The no-ffmpeg Windows pipeline: Desktop Duplication -> NV12 on the GPU ->
//! the GPU's H.264 encoder, all in one thread of this process.

use crate::capture::{Capture, Context};
use crate::flv::Packet;
use crate::h264;
use crate::log::say;
use crate::mf::{Encoder, Event};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Win32::Media::MediaFoundation::{MF_VERSION, MFSTARTUP_FULL, MFShutdown, MFStartup};
use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

/// After the screen changes, the last frame is re-sent at the full frame
/// rate this long so the encoder can sharpen it; after that once a second,
/// which also notices a client that went away.
const SETTLE: Duration = Duration::from_secs(1);
const IDLE_REFRESH: Duration = Duration::from_secs(1);

pub struct Config {
    pub adapter: u32,
    pub output: u32,
    /// `display::Output::id`, to find the display again after a driver reload.
    pub display_id: String,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

/// What the pipeline ended up using; reported once capture and encoder run.
#[derive(Debug, Clone, PartialEq)]
pub struct Started {
    /// The GPU that captures (and encodes), e.g. "NVIDIA GeForce RTX 4070 SUPER".
    pub adapter: String,
    /// The Media Foundation encoder, e.g. "NVIDIA H.264 Encoder MFT".
    pub encoder: String,
}

pub type OnStarted = Box<dyn FnOnce(Started) + Send>;

pub struct Session {
    stop: Arc<AtomicBool>,
    thread: JoinHandle<Result<(), String>>,
}

impl Session {
    /// `on_started` is called from the capture thread once the encoder is open.
    pub fn start(config: Config, tx: SyncSender<Packet>, on_started: OnStarted) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let thread = thread::spawn(move || unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok().ctx("COM")?;
            // 1 ms timer resolution, or the 1 ms waits in `run` take ~15 ms and
            // finished frames sit in the encoder that long.
            timeBeginPeriod(1);
            let result = MFStartup(MF_VERSION, MFSTARTUP_FULL)
                .ctx("Media Foundation")
                .and_then(|()| {
                    let r = run(&config, &tx, &flag, on_started);
                    let _ = MFShutdown();
                    r
                });
            timeEndPeriod(1);
            CoUninitialize();
            result
        });
        Self { stop, thread }
    }

    /// Stops the pipeline and returns its error, if it failed.
    pub fn stop(self) -> Option<String> {
        self.stop.store(true, Ordering::Relaxed);
        match self.thread.join() {
            Ok(r) => r.err(),
            Err(_) => Some("the capture thread crashed".into()),
        }
    }
}

fn run(
    config: &Config,
    tx: &SyncSender<Packet>,
    stop: &AtomicBool,
    on_started: OnStarted,
) -> Result<(), String> {
    let mut capture = Capture::new(
        config.adapter,
        config.output,
        config.fps,
        &config.display_id,
    )?;
    say(format!("  capturing on {}", capture.adapter_name));
    let encoder = Encoder::new(
        &capture.device,
        capture.luid,
        capture.width,
        capture.height,
        config.fps,
        config.bitrate_kbps,
    )?;
    say(format!("  encoder: {}", encoder.name));
    on_started(Started {
        adapter: capture.adapter_name.clone(),
        encoder: encoder.name.clone(),
    });

    let interval = Duration::from_secs(1) / config.fps.max(1);
    let start = Instant::now();
    let mut last_encode: Option<Instant> = None;
    // Earliest time the next frame may be encoded.
    let mut next_slot = start;
    let mut last_change = start;
    let mut dirty = true;
    let mut need_input = 0u32;
    let mut config_sent: Vec<u8> = Vec::new();
    // Set when the network falls behind: frames are dropped until a keyframe,
    // which is requested right away instead of waiting for the next one.
    let mut skipping = false;
    let mut want_key = false;

    while !stop.load(Ordering::Relaxed) {
        while let Some(event) = encoder.poll()? {
            match event {
                Event::NeedInput => need_input += 1,
                Event::HaveOutput => {
                    let Some(out) = encoder.output()? else {
                        continue;
                    };
                    if skipping && !out.key {
                        continue;
                    }
                    let (config, frame) = h264::split_config(&out.data);
                    if let Some(config) = config
                        && config != config_sent
                    {
                        if tx.send(Packet::Config(config.clone())).is_err() {
                            return Ok(());
                        }
                        config_sent = config;
                    }
                    let packet = Packet::Frame {
                        pts_ms: (out.pts_100ns / 10_000) as u32,
                        key: out.key,
                        data: frame,
                    };
                    match tx.try_send(packet) {
                        Ok(()) => skipping = false,
                        Err(TrySendError::Full(_)) => {
                            if !skipping {
                                say("  network fell behind, skipping to a keyframe");
                            }
                            skipping = true;
                            want_key = true;
                        }
                        Err(TrySendError::Disconnected(_)) => return Ok(()),
                    }
                }
            }
        }

        if capture.update(Duration::from_millis(1))? {
            dirty = true;
            last_change = Instant::now();
        }

        let now = Instant::now();
        let since_encode = last_encode.map_or(Duration::MAX, |t| now - t);
        let settling = now - last_change < SETTLE;
        let due = now >= next_slot && (dirty || settling || since_encode >= IDLE_REFRESH);
        if need_input > 0 && due {
            let frame = capture.frame()?;
            let pts = (now - start).as_nanos() as i64 / 100;
            encoder.encode(&frame, pts, want_key)?;
            want_key = false;
            need_input -= 1;
            last_encode = Some(now);
            dirty = false;
            // Slots follow each other, not the moment the loop woke up; that
            // jitter alone cost ~4 fps. After an idle spell, start over.
            next_slot += interval;
            if next_slot <= now {
                next_slot = now + interval;
            }
        }
    }
    Ok(())
}
