use bredvid_host::discovery;
use bredvid_host::display;
use bredvid_host::ffmpeg::{Encoder, Ffmpeg, Settings, Source};
use bredvid_host::flv::{FlvReader, Packet};
use bredvid_host::protocol::{self, Hello, PROTO_VERSION, StreamStart};
use bredvid_host::usb;
use std::ffi::OsString;
use std::io::{self, BufReader, BufWriter, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::process::{ChildStdout, exit};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::thread;
use std::time::{Duration, Instant};

const USAGE: &str = "\
Usage: bredvid-host [options]

  --port N         TCP port to listen on (default 7373)
  --test           stream a test pattern instead of the desktop
  --list           list displays and exit (Windows)
  --output A:O     capture adapter A, output O (default: the first VDD display)
  --encoder NAME   native, nvenc or x264 (default: native for a display, nvenc
                   then x264 for --test); nvenc and x264 run through ffmpeg
  --fps N          capture rate (default: the client's refresh rate)
  --bitrate KBPS   video bitrate (default 20000)
  --ffmpeg PATH    ffmpeg executable for nvenc/x264 (default: ffmpeg on PATH)
";

/// How frames get captured and encoded.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Pipeline {
    /// In-process on Windows: Desktop Duplication + the GPU's Media Foundation encoder.
    Native,
    Ffmpeg(Encoder),
}

impl Pipeline {
    fn parse(s: &str) -> Option<Self> {
        match s {
            "native" => Some(Pipeline::Native),
            _ => Encoder::parse(s).map(Pipeline::Ffmpeg),
        }
    }

    fn name(&self) -> &'static str {
        match self {
            Pipeline::Native => "native",
            Pipeline::Ffmpeg(e) => e.name(),
        }
    }

    fn defaults(source: &Source) -> Vec<Self> {
        match source {
            Source::Desktop { .. } => vec![Pipeline::Native],
            Source::Test { .. } => vec![
                Pipeline::Ffmpeg(Encoder::Nvenc),
                Pipeline::Ffmpeg(Encoder::X264),
            ],
        }
    }
}

struct Args {
    port: u16,
    test: bool,
    list: bool,
    output: Option<(u32, u32)>,
    /// `None`: pick by source, see [`Pipeline::defaults`].
    encoders: Option<Vec<Pipeline>>,
    fps: Option<u32>,
    bitrate_kbps: u32,
    ffmpeg: OsString,
}

fn parse_args() -> Result<Args, String> {
    let mut a = Args {
        port: protocol::DEFAULT_PORT,
        test: false,
        list: false,
        output: None,
        encoders: None,
        fps: None,
        bitrate_kbps: 20_000,
        ffmpeg: "ffmpeg".into(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or(format!("{flag} needs a value"));
        let bad = |what: &str| format!("bad value for {what}");
        match flag.as_str() {
            "--port" => a.port = value()?.parse().map_err(|_| bad("--port"))?,
            "--test" => a.test = true,
            "--list" => a.list = true,
            "--output" => {
                let v = value()?;
                let (ad, out) = v.split_once(':').ok_or(bad("--output"))?;
                a.output = Some((
                    ad.parse().map_err(|_| bad("--output"))?,
                    out.parse().map_err(|_| bad("--output"))?,
                ));
            }
            "--encoder" => {
                a.encoders = Some(vec![Pipeline::parse(&value()?).ok_or(bad("--encoder"))?])
            }
            "--fps" => a.fps = Some(value()?.parse().map_err(|_| bad("--fps"))?),
            "--bitrate" => a.bitrate_kbps = value()?.parse().map_err(|_| bad("--bitrate"))?,
            "--ffmpeg" => a.ffmpeg = value()?.into(),
            "-h" | "--help" => {
                print!("{USAGE}");
                exit(0);
            }
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    Ok(a)
}

fn main() {
    let args = parse_args().unwrap_or_else(|e| {
        eprintln!("{e}\n\n{USAGE}");
        exit(2);
    });
    if args.list {
        list_outputs();
        return;
    }
    let listener = TcpListener::bind(("0.0.0.0", args.port)).unwrap_or_else(|e| {
        if e.kind() == io::ErrorKind::AddrInUse {
            eprintln!(
                "port {} is already in use; is another bredvid-host still running? Close it, or pick another port with --port",
                args.port
            );
        } else {
            eprintln!("can't listen on port {}: {e}", args.port);
        }
        exit(1);
    });
    println!(
        "bredvid-host {} listening on port {}",
        env!("CARGO_PKG_VERSION"),
        args.port
    );
    usb::watch(args.port);
    discovery::listen(args.port);
    let args: &'static Args = Box::leak(Box::new(args));
    // One client at a time: a new connection takes over from the current one.
    let mut current: Option<(TcpStream, thread::JoinHandle<()>)> = None;
    for stream in listener.incoming() {
        let (stream, ctl) = match stream.and_then(|s| s.try_clone().map(|c| (s, c))) {
            Ok(pair) => pair,
            Err(e) => {
                eprintln!("accept failed: {e}");
                continue;
            }
        };
        let peer = stream
            .peer_addr()
            .map(|a| a.to_string())
            .unwrap_or_default();
        if let Some((old, session)) = current.take() {
            println!("{peer}: connected, taking over");
            let _ = old.shutdown(Shutdown::Both);
            let _ = session.join();
        } else {
            println!("{peer}: connected");
        }
        let session = thread::spawn(move || match run_session(stream, args) {
            Err(e) if is_disconnect(&*e) => println!("{peer}: disconnected"),
            Err(e) => println!("{peer}: {e}"),
            Ok(()) => {}
        });
        current = Some((ctl, session));
    }
}

fn list_outputs() {
    match display::outputs() {
        Ok(list) if list.is_empty() => println!("no displays found"),
        Ok(list) => {
            for o in list {
                let tag = if o.is_virtual() { "  [virtual]" } else { "" };
                let id = if o.monitor_id.is_empty() {
                    "no monitor ID"
                } else {
                    &o.monitor_id
                };
                println!(
                    "{}:{}  {}x{}  {}  {}  {id}{tag}",
                    o.adapter, o.output, o.width, o.height, o.device_name, o.adapter_name
                );
            }
        }
        Err(e) => eprintln!("{e}"),
    }
}

type BoxResult<T> = Result<T, Box<dyn std::error::Error>>;

fn is_disconnect(e: &(dyn std::error::Error + 'static)) -> bool {
    use io::ErrorKind::*;
    e.downcast_ref::<io::Error>().is_some_and(|e| {
        matches!(
            e.kind(),
            BrokenPipe | ConnectionReset | ConnectionAborted | UnexpectedEof
        )
    })
}

/// One client: handshake, then stream until the client or ffmpeg goes away.
fn run_session(stream: TcpStream, args: &Args) -> BoxResult<()> {
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut w = BufWriter::with_capacity(1 << 16, stream.try_clone()?);

    let (kind, payload) = protocol::read_msg(&mut &stream)?;
    if kind != protocol::HELLO {
        return Err(format!("expected HELLO, got message type {kind}").into());
    }
    let hello: Hello = serde_json::from_slice(&payload)?;
    if hello.proto != PROTO_VERSION {
        return refuse(
            &mut w,
            format!(
                "client speaks protocol {}, host speaks {PROTO_VERSION}",
                hello.proto
            ),
        );
    }
    println!(
        "  {} wants {}x{} at {} Hz",
        hello.name, hello.width, hello.height, hello.fps
    );

    let source = match pick_source(args, &hello) {
        Ok(s) => s,
        Err(msg) => return refuse(&mut w, msg),
    };
    let (width, height) = source.size();
    let start = StreamStart {
        codec: "h264".into(),
        width,
        height,
    };
    protocol::write_msg(&mut w, protocol::STREAM_START, &serde_json::to_vec(&start)?)?;
    w.flush()?;

    let settings = Settings {
        ffmpeg: args.ffmpeg.clone(),
        fps: args.fps.unwrap_or(hello.fps).clamp(1, 240),
        bitrate_kbps: args.bitrate_kbps,
    };
    let pipelines = args
        .encoders
        .clone()
        .unwrap_or_else(|| Pipeline::defaults(&source));
    for (i, &pipeline) in pipelines.iter().enumerate() {
        println!(
            "  streaming {width}x{height} at {} fps with {}",
            settings.fps,
            pipeline.name()
        );
        let encoder = match pipeline {
            Pipeline::Native => return run_native(source, &settings, &mut w),
            Pipeline::Ffmpeg(encoder) => encoder,
        };
        // Declared before ffmpeg so ffmpeg is killed first when the session ends;
        // otherwise it would log broken-pipe errors as the pump thread lets go.
        let (tx, rx) = mpsc::sync_channel(4);
        let (_ffmpeg, stdout) = Ffmpeg::spawn(source, encoder, &settings)
            .map_err(|e| format!("can't start {}: {e}", settings.ffmpeg.to_string_lossy()))?;
        thread::spawn(move || pump(stdout, tx));
        let frames = forward(&rx, &mut w)?;
        if frames > 0 || i + 1 == pipelines.len() {
            return Err(format!("ffmpeg stopped after {frames} frames").into());
        }
        println!(
            "  {} produced no video, trying the next encoder",
            pipeline.name()
        );
    }
    Ok(())
}

/// Streams with the in-process Windows pipeline (no ffmpeg).
#[cfg(windows)]
fn run_native(source: Source, settings: &Settings, w: &mut impl Write) -> BoxResult<()> {
    use bredvid_host::native::{Config, Session};
    let Source::Desktop {
        adapter, output, ..
    } = source
    else {
        return refuse(
            w,
            "the native encoder captures a display; use --encoder nvenc or x264 with --test".into(),
        );
    };
    let (tx, rx) = mpsc::sync_channel(4);
    let session = Session::start(
        Config {
            adapter,
            output,
            fps: settings.fps,
            bitrate_kbps: settings.bitrate_kbps,
        },
        tx,
    );
    let sent = forward(&rx, w);
    drop(rx); // unblocks the capture thread if it's waiting to send
    match (session.stop(), sent) {
        (Some(failure), _) => {
            // Tell the tablet why, if it's still there.
            let _ = protocol::write_msg(w, protocol::ERROR, failure.as_bytes());
            let _ = w.flush();
            Err(failure.into())
        }
        (None, Err(e)) => Err(e.into()),
        (None, Ok(frames)) => Err(format!("capture stopped after {frames} frames").into()),
    }
}

#[cfg(not(windows))]
fn run_native(_: Source, _: &Settings, w: &mut impl Write) -> BoxResult<()> {
    refuse(
        w,
        "the native encoder is Windows-only for now; use --encoder nvenc or x264".into(),
    )
}

fn refuse(w: &mut impl Write, msg: String) -> BoxResult<()> {
    protocol::write_msg(w, protocol::ERROR, msg.as_bytes())?;
    w.flush()?;
    Err(msg.into())
}

fn pick_source(args: &Args, hello: &Hello) -> Result<Source, String> {
    if args.test {
        return Ok(Source::Test {
            width: hello.width,
            height: hello.height,
        });
    }
    let outputs = display::outputs()?;
    let out = match args.output {
        Some((a, o)) => outputs
            .iter()
            .find(|x| x.adapter == a && x.output == o)
            .ok_or(format!("no display {a}:{o}; see --list"))?,
        None => outputs.iter().find(|x| x.is_virtual()).ok_or(
            "no Virtual Display Driver monitor found: install VDD and enable a display, or pick one with --output (see --list)",
        )?,
    };
    if (out.width, out.height) != (hello.width, hello.height) {
        println!(
            "  note: {} is {}x{} but the client is {}x{}; set the display to {}x{} in Windows display settings for a sharp picture",
            out.device_name,
            out.width,
            out.height,
            hello.width,
            hello.height,
            hello.width,
            hello.height
        );
    }
    Ok(Source::Desktop {
        adapter: out.adapter,
        output: out.output,
        width: out.width,
        height: out.height,
    })
}

/// Reads ffmpeg's output and queues packets for the socket. When the socket
/// can't keep up the queue fills; then frames are dropped until the next
/// keyframe so latency never builds up.
fn pump(stdout: ChildStdout, tx: SyncSender<Packet>) {
    let mut flv = FlvReader::new(BufReader::new(stdout));
    let mut skipping = false;
    loop {
        let packet = match flv.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => return,
            Err(e) => {
                eprintln!("  bad ffmpeg output: {e}");
                return;
            }
        };
        let key = !matches!(packet, Packet::Frame { key: false, .. });
        if skipping && !key {
            continue;
        }
        skipping = false;
        match tx.try_send(packet) {
            Ok(()) => {}
            Err(TrySendError::Full(p @ Packet::Config(_))) => {
                if tx.send(p).is_err() {
                    return;
                }
            }
            Err(TrySendError::Full(_)) => skipping = true,
            Err(TrySendError::Disconnected(_)) => return,
        }
    }
}

/// Writes packets to the client until ffmpeg stops; returns the frame count.
fn forward(rx: &Receiver<Packet>, w: &mut impl Write) -> io::Result<u64> {
    let (mut frames, mut window_frames, mut window_bytes) = (0u64, 0u32, 0usize);
    let mut window = Instant::now();
    for packet in rx.iter() {
        match packet {
            Packet::Config(c) => protocol::write_msg(w, protocol::CODEC_CONFIG, &c)?,
            Packet::Frame { pts_ms, key, data } => {
                protocol::write_frame(w, u64::from(pts_ms) * 1000, key, &data)?;
                frames += 1;
                window_frames += 1;
                window_bytes += data.len();
            }
        }
        w.flush()?;
        let elapsed = window.elapsed();
        if elapsed >= Duration::from_secs(5) {
            let secs = elapsed.as_secs_f64();
            println!(
                "  {:.0} fps, {:.1} Mbit/s",
                f64::from(window_frames) / secs,
                window_bytes as f64 * 8.0 / secs / 1e6
            );
            (window, window_frames, window_bytes) = (Instant::now(), 0, 0);
        }
    }
    Ok(frames)
}
