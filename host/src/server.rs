//! The host's network side: accepts connections, runs the pairing handshake
//! off the accept thread, and streams to one client at a time (an accepted
//! newcomer takes over). Used by the console binary (`main.rs`) and later by
//! the desktop UI, which gets everything worth showing through [`Event`]s.
//!
//! Threads: the accept loop hands every connection to its own handshake
//! thread (at most [`MAX_HANDSHAKES`] at once, each with a [`HELLO_TIMEOUT`]
//! deadline). Accepted connections go over a channel to one coordinator
//! thread, which stops the running session (shutdown + join, so the capture
//! is released) and starts the new one. A connection that is refused or
//! never says hello never touches the running stream.
//!
//! A UI follows the server through [`Event`]s (session started/updated/ended,
//! stats every second, pairing) and steers it with a [`Control`] handle
//! (disconnect, forget, stream settings, the USB watcher switch).

use crate::discovery;
use crate::display;
use crate::ffmpeg::{Encoder, Ffmpeg, Settings, Source};
use crate::flv::{FlvReader, Packet};
use crate::pairing::{self, Decision, Pairing, Request};
use crate::protocol::{
    self, Challenge, Close, Hello, PROTO_VERSION, PairRequired, Paired, StreamStart, to_hex,
};
use crate::usb;
use crate::vdd;
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::process::ChildStdout;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// How long a new connection has to send its HELLO after the CHALLENGE.
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Connections handshaking at once; more are closed straight away.
pub const MAX_HANDSHAKES: usize = 8;
/// A HELLO is a few hundred bytes of JSON.
const MAX_HELLO: usize = 64 << 10;
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a session gets to send CLOSE and stop after [`Control::disconnect`]
/// before its socket is shut down anyway.
const CLOSE_GRACE: Duration = Duration::from_secs(2);

/// Receives everything the server has to say.
pub type OnEvent = Arc<dyn Fn(Event) + Send + Sync>;

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// A line for the log; the console host prints these as they come.
    Log(String),
    /// A device on the network asked to pair: show `code` so it can be typed
    /// on `device`. Sent again (with the time left) if it asks again.
    PairRequest {
        device: String,
        code: String,
        expires_in: Duration,
    },
    /// `device` was given a new secret (over USB, or with the code) and is
    /// about to stream; any code shown for it can go away.
    Paired { device: String },
    /// A device is streaming: STREAM_START went out and the pipeline runs.
    SessionStarted(SessionInfo),
    /// More is known about the running session (the encoder and the capture
    /// adapter once the native pipeline has opened them, or a fallback
    /// encoder); replaces what [`Event::SessionStarted`] said.
    SessionUpdated(SessionInfo),
    /// An accepted connection is over, whether or not it got to stream.
    SessionEnded(SessionEnd),
    /// Every second while streaming: what went out in the last second.
    Stats(Stats),
}

/// How the device reaches this PC: through `adb reverse` (a loopback peer)
/// or over the network.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Transport {
    Usb,
    Wifi,
}

/// What a running session looks like, for a UI.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionInfo {
    /// The device's name from its HELLO, cleaned up ("SM-T860").
    pub device: String,
    pub device_id: String,
    pub transport: Transport,
    /// The peer's address, e.g. "127.0.0.1:52144" over USB.
    pub peer: String,
    /// What the device asked for (its screen and refresh rate).
    pub client_width: u32,
    pub client_height: u32,
    pub client_fps: u32,
    /// The captured display's device name (`\\.\DISPLAY11`); `None` for the
    /// test pattern.
    pub display: Option<String>,
    /// What is sent: the captured display's size (or the test pattern's).
    pub width: u32,
    pub height: u32,
    /// Capture rate in use (the device's rate unless overridden).
    pub fps: u32,
    pub bitrate_kbps: u32,
    /// "native", "nvenc" or "x264".
    pub pipeline: String,
    /// e.g. "NVIDIA H.264 Encoder MFT"; `None` until known.
    pub encoder: Option<String>,
    /// The capturing GPU; `None` until known (and for the ffmpeg pipelines).
    pub adapter: Option<String>,
    /// When streaming started, Unix seconds.
    pub since: u64,
}

/// Why a session ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EndReason {
    /// The device closed the connection or the link dropped.
    Left,
    /// [`Control::disconnect`]: the PC sent CLOSE.
    Disconnected,
    /// [`Control::forget`] on the streaming device: the PC sent CLOSE.
    Forgotten,
    /// Another accepted connection took over.
    TakenOver,
    /// The pipeline or the setup failed; see [`SessionEnd::error`].
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionEnd {
    pub device: String,
    pub device_id: String,
    pub reason: EndReason,
    /// The error text (as logged and, where possible, sent to the device).
    pub error: Option<String>,
    /// Whether it got as far as streaming ([`Event::SessionStarted`] was sent).
    pub started: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    /// Frames sent per second. A still screen sends 1 fps on the native pipeline.
    pub fps: f64,
    /// Video megabits per second.
    pub mbps: f64,
}

/// Stream settings read when each session starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamSettings {
    pub bitrate_kbps: u32,
    /// Capture rate; 0 = the device's refresh rate.
    pub fps: u32,
    /// Switch the virtual display to the device's resolution before
    /// streaming (adding the mode to VDD's settings if needed); see [`vdd`].
    pub match_resolution: bool,
}

/// How frames get captured and encoded.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pipeline {
    /// In-process on Windows: Desktop Duplication + the GPU's Media Foundation encoder.
    Native,
    Ffmpeg(Encoder),
}

impl Pipeline {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "native" => Some(Pipeline::Native),
            _ => Encoder::parse(s).map(Pipeline::Ffmpeg),
        }
    }

    pub fn name(&self) -> &'static str {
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

/// What to stream and how; the console host builds this from its flags.
#[derive(Debug, Clone)]
pub struct Config {
    /// TCP port for streams; discovery answers on the same UDP port.
    pub port: u16,
    /// Stream a test pattern instead of the desktop.
    pub test: bool,
    /// Capture adapter and output; `None` picks the first VDD display.
    pub output: Option<(u32, u32)>,
    /// `None`: pick by source (native for a display, nvenc then x264 for --test).
    pub encoders: Option<Vec<Pipeline>>,
    /// Capture rate; `None` uses the client's refresh rate.
    pub fps: Option<u32>,
    pub bitrate_kbps: u32,
    /// ffmpeg executable for the nvenc/x264 pipelines.
    pub ffmpeg: OsString,
    /// Errors may name the console host's flags (--port, --output, --list,
    /// --encoder); a UI leaves this false for plain wording.
    pub console: bool,
    /// Make the virtual display the device's size before streaming (the
    /// console host's `--keep-resolution` turns it off); see [`vdd`].
    pub match_resolution: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            port: protocol::DEFAULT_PORT,
            test: false,
            output: None,
            encoders: None,
            fps: None,
            bitrate_kbps: 20_000,
            ffmpeg: "ffmpeg".into(),
            console: false,
            match_resolution: true,
        }
    }
}

/// A bound server; [`Server::serve`] runs it.
pub struct Server {
    listener: TcpListener,
    ctx: Arc<Ctx>,
}

struct Ctx {
    config: Config,
    on_event: OnEvent,
    pairing: Arc<Pairing>,
    host_id: String,
    host_name: String,
    control: Control,
}

/// Steers a running server from another thread (the UI). Cheap to clone.
#[derive(Clone)]
pub struct Control(Arc<ControlInner>);

struct ControlInner {
    pairing: Arc<Pairing>,
    settings: Mutex<StreamSettings>,
    usb: Arc<AtomicBool>,
    current: Mutex<Option<Arc<Live>>>,
}

/// Why the PC is ending a session.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Stop {
    Disconnected,
    Forgotten,
    TakenOver,
}

/// The running session as the coordinator and [`Control`] see it.
struct Live {
    device_id: String,
    /// A clone of the session's socket, for shutting it down.
    stream: TcpStream,
    stop: Mutex<Option<Stop>>,
    ended: AtomicBool,
    info: Mutex<Option<SessionInfo>>,
}

impl Live {
    fn stop_reason(&self) -> Option<Stop> {
        *lock(&self.stop)
    }

    /// The PC is ending the session on purpose and will send CLOSE. (A
    /// takeover just shuts the socket, as before, so the session ends on its
    /// next write.)
    fn closing(&self) -> bool {
        matches!(
            self.stop_reason(),
            Some(Stop::Disconnected | Stop::Forgotten)
        )
    }

    /// Asks the session to stop; the first reason given wins.
    fn request_stop(&self, why: Stop) {
        lock(&self.stop).get_or_insert(why);
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Control {
    fn new(pairing: Arc<Pairing>, config: &Config) -> Self {
        Self(Arc::new(ControlInner {
            pairing,
            settings: Mutex::new(StreamSettings {
                bitrate_kbps: config.bitrate_kbps,
                fps: config.fps.unwrap_or(0),
                match_resolution: config.match_resolution,
            }),
            usb: Arc::new(AtomicBool::new(true)),
            current: Mutex::new(None),
        }))
    }

    /// Ends the running session, if any: the device gets CLOSE and goes back
    /// to its start screen without reconnecting. Returns at once; false if
    /// nothing was streaming.
    pub fn disconnect(&self) -> bool {
        self.stop_current(Stop::Disconnected, |_| true)
    }

    /// Unpairs `device_id` (see [`Pairing::forget`]) and ends its stream if
    /// it's the one running. Ok(false) if it wasn't paired.
    pub fn forget(&self, device_id: &str) -> Result<bool, String> {
        let removed = self.0.pairing.forget(device_id)?;
        self.stop_current(Stop::Forgotten, |live| live.device_id == device_id);
        Ok(removed)
    }

    /// Waits until no session runs (after [`Control::disconnect`]); false on timeout.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let until = Instant::now() + timeout;
        while lock(&self.0.current).is_some() {
            if Instant::now() >= until {
                return false;
            }
            thread::sleep(Duration::from_millis(20));
        }
        true
    }

    /// The running session once it streams.
    pub fn session(&self) -> Option<SessionInfo> {
        let live = lock(&self.0.current).clone()?;
        lock(&live.info).clone()
    }

    pub fn settings(&self) -> StreamSettings {
        *lock(&self.0.settings)
    }

    /// Used from the next session on; the running one keeps its settings.
    pub fn set_settings(&self, settings: StreamSettings) {
        *lock(&self.0.settings) = settings;
    }

    pub fn usb_enabled(&self) -> bool {
        self.0.usb.load(Ordering::Relaxed)
    }

    /// Turns the USB watcher (adb) on or off; checked on each poll.
    pub fn set_usb_enabled(&self, on: bool) {
        self.0.usb.store(on, Ordering::Relaxed);
    }

    pub fn pairing(&self) -> Arc<Pairing> {
        self.0.pairing.clone()
    }

    fn stop_current(&self, why: Stop, which: impl Fn(&Live) -> bool) -> bool {
        let Some(live) = lock(&self.0.current).clone().filter(|l| which(l)) else {
            return false;
        };
        live.request_stop(why);
        // The session notices within ~100 ms and sends CLOSE itself; if it's
        // stuck in a write, cut the connection.
        thread::spawn(move || {
            thread::sleep(CLOSE_GRACE);
            if !live.ended.load(Ordering::Acquire) {
                let _ = live.stream.shutdown(Shutdown::Both);
            }
        });
        true
    }

    fn set_current(&self, live: Option<Arc<Live>>) {
        *lock(&self.0.current) = live;
    }

    /// Forgets `live` as the current session, unless another one replaced it.
    fn clear_current(&self, live: &Arc<Live>) {
        let mut current = lock(&self.0.current);
        if current.as_ref().is_some_and(|c| Arc::ptr_eq(c, live)) {
            *current = None;
        }
    }
}

impl Ctx {
    fn emit(&self, event: Event) {
        (self.on_event)(event)
    }

    fn log(&self, line: impl Into<String>) {
        self.emit(Event::Log(line.into()))
    }
}

/// Binds and serves forever; errors only if it can't start (port in use,
/// unreadable pairing file). The messages are meant for the user.
pub fn run(config: Config, on_event: OnEvent) -> Result<(), String> {
    Server::bind(config, on_event)?.serve();
    Ok(())
}

impl Server {
    /// Binds the port and opens pairing.json (see [`pairing::default_path`]).
    pub fn bind(config: Config, on_event: OnEvent) -> Result<Self, String> {
        let port = config.port;
        let listener = TcpListener::bind(("0.0.0.0", port)).map_err(|e| match e.kind() {
            io::ErrorKind::AddrInUse if config.console => format!(
                "port {port} is already in use; is another bredvid-host still running? Close it, or pick another port with --port"
            ),
            io::ErrorKind::AddrInUse => {
                format!("port {port} is already in use; is bredvid-host still running? Close it")
            }
            _ => format!("can't listen on port {port}: {e}"),
        })?;
        let path = pairing::default_path()
            .ok_or("can't find a folder for settings: neither APPDATA nor HOME is set")?;
        let pairing = Arc::new(Pairing::open(path)?);
        let host_id = pairing.host_id();
        let control = Control::new(pairing.clone(), &config);
        Ok(Self {
            listener,
            ctx: Arc::new(Ctx {
                config,
                on_event,
                pairing,
                host_id,
                host_name: discovery::computer_name(),
                control,
            }),
        })
    }

    /// The paired devices and the pending code, for listing and forgetting.
    pub fn pairing(&self) -> Arc<Pairing> {
        self.ctx.pairing.clone()
    }

    /// For disconnecting, forgetting and settings while [`Server::serve`] runs.
    pub fn control(&self) -> Control {
        self.ctx.control.clone()
    }

    /// Accepts connections until the process ends. Also starts the USB
    /// watcher and the discovery responder.
    pub fn serve(self) {
        let ctx = self.ctx;
        let port = ctx.config.port;
        ctx.log(format!(
            "bredvid-host {} listening on port {port}",
            env!("CARGO_PKG_VERSION")
        ));
        ctx.log(format!(
            "paired devices are kept in {} (delete it to unpair them all)",
            ctx.pairing.path().display()
        ));
        usb::watch(port, ctx.control.0.usb.clone());
        discovery::listen(port, ctx.host_id.clone());

        let (accepted, queue) = mpsc::channel();
        let coordinator = ctx.clone();
        thread::spawn(move || coordinate(&coordinator, queue));
        let handshaking = Arc::new(AtomicUsize::new(0));
        for stream in self.listener.incoming() {
            let (stream, peer) = match stream.and_then(|s| s.peer_addr().map(|a| (s, a))) {
                Ok(pair) => pair,
                Err(e) => {
                    ctx.log(format!("accept failed: {e}"));
                    continue;
                }
            };
            let Some(slot) = Slot::take(&handshaking) else {
                ctx.log(format!(
                    "{peer}: closed, {MAX_HANDSHAKES} other connections are still saying hello"
                ));
                continue;
            };
            let (ctx, accepted) = (ctx.clone(), accepted.clone());
            thread::spawn(move || {
                let _slot = slot;
                welcome(stream, peer, &ctx, &accepted);
            });
        }
    }
}

/// One of the [`MAX_HANDSHAKES`] handshake places, given back on drop.
struct Slot(Arc<AtomicUsize>);

impl Slot {
    fn take(count: &Arc<AtomicUsize>) -> Option<Self> {
        let taken = count
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |n| {
                (n < MAX_HANDSHAKES).then_some(n + 1)
            })
            .is_ok();
        taken.then(|| Slot(count.clone()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

/// A connection that passed the handshake, on its way to the coordinator.
struct Accepted {
    stream: TcpStream,
    hello: Hello,
    peer: SocketAddr,
}

/// Handshake thread: hands the connection on if it's accepted, logs why not.
fn welcome(stream: TcpStream, peer: SocketAddr, ctx: &Ctx, accepted: &Sender<Accepted>) {
    match handshake(stream, peer, ctx) {
        Ok(Some(conn)) => {
            let _ = accepted.send(conn);
        }
        Ok(None) => {}
        Err(e) if is_disconnect(&*e) => ctx.log(format!("{peer}: left during the handshake")),
        Err(e) => ctx.log(format!("{peer}: {e}")),
    }
}

/// CHALLENGE, HELLO, then PAIRED / PAIR_REQUIRED / ERROR as the pairing
/// rules say. `Ok(None)`: refused, and told why.
fn handshake(stream: TcpStream, peer: SocketAddr, ctx: &Ctx) -> BoxResult<Option<Accepted>> {
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let mut w = &stream;
    let nonce = pairing::random_bytes::<{ pairing::NONCE_LEN }>();
    let challenge = Challenge {
        host_id: ctx.host_id.clone(),
        host_name: ctx.host_name.clone(),
        nonce: to_hex(&nonce),
    };
    protocol::write_msg(
        &mut w,
        protocol::CHALLENGE,
        &serde_json::to_vec(&challenge)?,
    )?;

    let mut r = Deadline {
        stream: &stream,
        until: Instant::now() + HELLO_TIMEOUT,
    };
    let (kind, payload) = protocol::read_msg_limit(&mut r, MAX_HELLO).map_err(|e| {
        if matches!(
            e.kind(),
            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
        ) {
            format!("no hello within {} s, closed", HELLO_TIMEOUT.as_secs()).into()
        } else {
            Box::<dyn std::error::Error>::from(e)
        }
    })?;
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
    if hello.device_id.is_empty() || hello.device_id.len() > pairing::MAX_DEVICE_ID {
        return refuse(&mut w, "the app sent no usable device ID".into());
    }

    let name = pairing::clean_name(&hello.name);
    let request = Request {
        device_id: &hello.device_id,
        name: &hello.name,
        nonce: &nonce,
        auth: hello.auth.as_deref(),
        pair_code: hello.pair_code.as_deref(),
    };
    let trusted = pairing::is_trusted_peer(peer.ip());
    let decision = match ctx.pairing.decide(&request, trusted) {
        Ok(d) => d,
        Err(e) => return refuse(&mut w, e),
    };
    match decision {
        Decision::Refuse { reason, show } => {
            ctx.log(format!("{peer}: {name} has to pair first ({reason})"));
            if let Some(code) = show {
                ctx.emit(Event::PairRequest {
                    device: code.device,
                    code: code.code,
                    expires_in: code.expires_in,
                });
            }
            let msg = PairRequired {
                reason: reason.as_str().into(),
            };
            protocol::write_msg(&mut w, protocol::PAIR_REQUIRED, &serde_json::to_vec(&msg)?)?;
            Ok(None)
        }
        Decision::Accept { new_secret } => {
            if let Some(secret) = new_secret {
                protocol::write_msg(
                    &mut w,
                    protocol::PAIRED,
                    &serde_json::to_vec(&Paired { secret })?,
                )?;
                ctx.emit(Event::Paired { device: name });
            }
            Ok(Some(Accepted {
                stream,
                hello,
                peer,
            }))
        }
    }
}

/// Reads with an overall deadline, so a client trickling bytes can't keep
/// a handshake thread forever.
struct Deadline<'a> {
    stream: &'a TcpStream,
    until: Instant,
}

impl Read for Deadline<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.until.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream.set_read_timeout(Some(left))?;
        let mut s = self.stream;
        s.read(buf)
    }
}

/// One client at a time: an accepted connection takes over from the current one.
fn coordinate(ctx: &Arc<Ctx>, queue: Receiver<Accepted>) {
    let mut current: Option<(Arc<Live>, thread::JoinHandle<()>)> = None;
    for conn in queue {
        let ctl = match conn.stream.try_clone() {
            Ok(c) => c,
            Err(e) => {
                ctx.log(format!("accept failed: {e}"));
                continue;
            }
        };
        let peer = conn.peer;
        if let Some((old, session)) = current.take() {
            // A session that already ended has nothing to take over; joining
            // it still keeps its SessionEnded ahead of the new session's events.
            if old.ended.load(Ordering::Acquire) {
                ctx.log(format!("{peer}: connected"));
            } else {
                ctx.log(format!("{peer}: connected, taking over"));
                old.request_stop(Stop::TakenOver);
                let _ = old.stream.shutdown(Shutdown::Both);
            }
            let _ = session.join();
        } else {
            ctx.log(format!("{peer}: connected"));
        }
        let live = Arc::new(Live {
            device_id: conn.hello.device_id.clone(),
            stream: ctl,
            stop: Mutex::new(None),
            ended: AtomicBool::new(false),
            info: Mutex::new(None),
        });
        ctx.control.set_current(Some(live.clone()));
        let (ctx, session_live) = (ctx.clone(), live.clone());
        let session = thread::spawn(move || session_thread(conn, &ctx, &session_live));
        current = Some((live, session));
    }
}

/// Runs one accepted connection's session, then reports how it ended.
fn session_thread(conn: Accepted, ctx: &Arc<Ctx>, live: &Arc<Live>) {
    let peer = conn.peer;
    let result = run_session(conn.stream, &conn.hello, peer, ctx, live);
    let stop = live.stop_reason();
    let (reason, error) = match stop {
        Some(why @ (Stop::Disconnected | Stop::Forgotten)) => {
            let (reason, text, line) = if why == Stop::Forgotten {
                (
                    EndReason::Forgotten,
                    protocol::CLOSE_FORGOTTEN,
                    "forgotten, disconnected",
                )
            } else {
                (
                    EndReason::Disconnected,
                    protocol::CLOSE_DISCONNECTED,
                    "disconnected from this PC",
                )
            };
            // The session's writer is gone, so nothing else writes to the socket now.
            let close = serde_json::to_vec(&Close {
                reason: text.into(),
            })
            .unwrap_or_default();
            let _ = protocol::write_msg(&mut &live.stream, protocol::CLOSE, &close);
            let _ = live.stream.shutdown(Shutdown::Both);
            ctx.log(format!("{peer}: {line}"));
            (reason, None)
        }
        _ => {
            let reason = if stop == Some(Stop::TakenOver) {
                EndReason::TakenOver
            } else {
                EndReason::Left
            };
            match result {
                Err(e) if is_disconnect(&*e) => {
                    ctx.log(format!("{peer}: disconnected"));
                    (reason, None)
                }
                Err(e) => {
                    ctx.log(format!("{peer}: {e}"));
                    let failed = if stop.is_some() {
                        reason
                    } else {
                        EndReason::Failed
                    };
                    (failed, Some(e.to_string()))
                }
                Ok(()) => (reason, None),
            }
        }
    };
    let started = lock(&live.info).is_some();
    live.ended.store(true, Ordering::Release);
    ctx.control.clear_current(live);
    ctx.emit(Event::SessionEnded(SessionEnd {
        device: pairing::clean_name(&conn.hello.name),
        device_id: conn.hello.device_id.clone(),
        reason,
        error,
        started,
    }));
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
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

/// One accepted client: stream until the client or the pipeline goes away,
/// or the PC closes it ([`Live::closing`]).
fn run_session(
    stream: TcpStream,
    hello: &Hello,
    peer: SocketAddr,
    ctx: &Arc<Ctx>,
    live: &Arc<Live>,
) -> BoxResult<()> {
    stream.set_nodelay(true)?;
    stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
    let mut w = BufWriter::with_capacity(1 << 16, stream.try_clone()?);
    ctx.log(format!(
        "  {} wants {}x{} at {} Hz",
        pairing::clean_name(&hello.name),
        hello.width,
        hello.height,
        hello.fps
    ));

    let config = &ctx.config;
    let wanted = ctx.control.settings();
    let (source, display) = match pick_source(ctx, hello, wanted.match_resolution, live) {
        Ok(s) => s,
        Err(msg) => return refuse(&mut w, msg),
    };
    // Stopped (taken over, disconnected) while the display was switching.
    if live.stop_reason().is_some() {
        return Ok(());
    }
    let (width, height) = source.size();
    let start = StreamStart {
        codec: "h264".into(),
        width,
        height,
    };
    protocol::write_msg(&mut w, protocol::STREAM_START, &serde_json::to_vec(&start)?)?;
    w.flush()?;

    let fps = if wanted.fps > 0 {
        wanted.fps
    } else {
        hello.fps
    };
    let settings = Settings {
        ffmpeg: config.ffmpeg.clone(),
        fps: fps.clamp(1, 240),
        bitrate_kbps: wanted.bitrate_kbps,
    };
    let mut info = SessionInfo {
        device: pairing::clean_name(&hello.name),
        device_id: hello.device_id.clone(),
        transport: if pairing::is_trusted_peer(peer.ip()) {
            Transport::Usb
        } else {
            Transport::Wifi
        },
        peer: peer.to_string(),
        client_width: hello.width,
        client_height: hello.height,
        client_fps: hello.fps,
        display,
        width,
        height,
        fps: settings.fps,
        bitrate_kbps: settings.bitrate_kbps,
        pipeline: String::new(),
        encoder: None,
        adapter: None,
        since: unix_now(),
    };
    let pipelines = config
        .encoders
        .clone()
        .unwrap_or_else(|| Pipeline::defaults(&source));
    for (i, &pipeline) in pipelines.iter().enumerate() {
        ctx.log(format!(
            "  streaming {width}x{height} at {} fps with {}",
            settings.fps,
            pipeline.name()
        ));
        info.pipeline = pipeline.name().into();
        info.encoder = match pipeline {
            Pipeline::Native => None,
            Pipeline::Ffmpeg(Encoder::Nvenc) => Some("h264_nvenc (ffmpeg)".into()),
            Pipeline::Ffmpeg(Encoder::X264) => Some("libx264 (ffmpeg)".into()),
        };
        publish(ctx, live, &info, i == 0);
        let encoder = match pipeline {
            Pipeline::Native => return run_native(source, &settings, &mut w, ctx, live, info),
            Pipeline::Ffmpeg(encoder) => encoder,
        };
        // Declared before ffmpeg so ffmpeg is killed first when the session ends;
        // otherwise it would log broken-pipe errors as the pump thread lets go.
        let (tx, rx) = mpsc::sync_channel(4);
        let (_ffmpeg, stdout) = Ffmpeg::spawn(source, encoder, &settings)
            .map_err(|e| format!("can't start {}: {e}", settings.ffmpeg.to_string_lossy()))?;
        let on_event = ctx.on_event.clone();
        thread::spawn(move || pump(stdout, tx, &on_event));
        let frames = forward(&rx, &mut w, ctx, live)?;
        if live.closing() {
            return Ok(());
        }
        if frames > 0 || i + 1 == pipelines.len() {
            return Err(format!("ffmpeg stopped after {frames} frames").into());
        }
        ctx.log(format!(
            "  {} produced no video, trying the next encoder",
            pipeline.name()
        ));
    }
    Ok(())
}

/// Records the session's details and tells the UI (started, or updated).
fn publish(ctx: &Ctx, live: &Live, info: &SessionInfo, first: bool) {
    *lock(&live.info) = Some(info.clone());
    ctx.emit(if first {
        Event::SessionStarted(info.clone())
    } else {
        Event::SessionUpdated(info.clone())
    });
}

/// Streams with the in-process Windows pipeline (no ffmpeg).
#[cfg(windows)]
fn run_native(
    source: Source,
    settings: &Settings,
    w: &mut impl Write,
    ctx: &Arc<Ctx>,
    live: &Arc<Live>,
    info: SessionInfo,
) -> BoxResult<()> {
    use crate::native::{Config, Session, Started};
    let Source::Desktop {
        adapter, output, ..
    } = source
    else {
        let msg = if ctx.config.console {
            "the native encoder captures a display; use --encoder nvenc or x264 with --test"
        } else {
            "the native encoder captures a display, not the test pattern"
        };
        return refuse(w, msg.into());
    };
    let (tx, rx) = mpsc::sync_channel(4);
    let (started_ctx, started_live) = (ctx.clone(), live.clone());
    let on_started = Box::new(move |s: Started| {
        let mut info = info;
        info.encoder = Some(s.encoder);
        info.adapter = Some(s.adapter);
        publish(&started_ctx, &started_live, &info, false);
    });
    let session = Session::start(
        Config {
            adapter,
            output,
            fps: settings.fps,
            bitrate_kbps: settings.bitrate_kbps,
        },
        tx,
        on_started,
    );
    let sent = forward(&rx, w, ctx, live);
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
fn run_native(
    _: Source,
    _: &Settings,
    w: &mut impl Write,
    ctx: &Arc<Ctx>,
    _: &Arc<Live>,
    _: SessionInfo,
) -> BoxResult<()> {
    let msg = if ctx.config.console {
        "the native encoder is Windows-only for now; use --encoder nvenc or x264"
    } else {
        "the native encoder is Windows-only for now"
    };
    refuse(w, msg.into())
}

/// Sends ERROR (the client shows it) and fails with the same text.
fn refuse<T>(w: &mut impl Write, msg: String) -> BoxResult<T> {
    protocol::write_msg(w, protocol::ERROR, msg.as_bytes())?;
    w.flush()?;
    Err(msg.into())
}

/// What to capture, and the captured display's device name (`None` for the
/// test pattern). With `match_resolution`, a VDD display that isn't the
/// device's size is switched to it first ([`vdd::match_display`]); that can
/// refuse the connection while Windows asks for permission to add the mode.
fn pick_source(
    ctx: &Ctx,
    hello: &Hello,
    match_resolution: bool,
    live: &Live,
) -> Result<(Source, Option<String>), String> {
    let config = &ctx.config;
    if config.test {
        return Ok((
            Source::Test {
                width: hello.width,
                height: hello.height,
            },
            None,
        ));
    }
    let mut outputs = display::outputs()?;
    let mut out = choose_output(ctx, &outputs)?;
    if match_resolution
        && out.is_virtual()
        && (out.width, out.height) != (hello.width, hello.height)
    {
        let nth = outputs[..out_index(&outputs, out)]
            .iter()
            .filter(|o| o.is_virtual())
            .count();
        let req = vdd::Request {
            width: hello.width,
            height: hello.height,
            fps: hello.fps,
            nth,
        };
        let cancel = || live.stop_reason().is_some();
        if let vdd::Outcome::Refuse(msg) = vdd::match_display(&req, &cancel, &|l| ctx.log(l)) {
            return Err(msg);
        }
        // Read again: the size changed, and after a driver reload the
        // display may have another name (or still be on its way back).
        outputs = display::outputs()?;
        out = choose_output(ctx, &outputs).map_err(|e| {
            if config.output.is_none() {
                "the virtual display went away while Bredvid was changing its resolution; connect again in a moment".to_string()
            } else {
                e
            }
        })?;
    }
    if (out.width, out.height) != (hello.width, hello.height) {
        ctx.log(format!(
            "  note: {} is {}x{} but the client is {}x{}; set the display to {}x{} in Windows display settings for a sharp picture",
            out.device_name,
            out.width,
            out.height,
            hello.width,
            hello.height,
            hello.width,
            hello.height
        ));
    }
    Ok((
        Source::Desktop {
            adapter: out.adapter,
            output: out.output,
            width: out.width,
            height: out.height,
        },
        Some(out.device_name.clone()),
    ))
}

fn out_index(outputs: &[display::Output], out: &display::Output) -> usize {
    outputs
        .iter()
        .position(|o| std::ptr::eq(o, out))
        .unwrap_or(0)
}

/// The display to capture: `--output`, or else the first VDD display.
fn choose_output<'a>(
    ctx: &Ctx,
    outputs: &'a [display::Output],
) -> Result<&'a display::Output, String> {
    let config = &ctx.config;
    let see_list = if config.console { "; see --list" } else { "" };
    let no_vdd = if config.console {
        "no Virtual Display Driver monitor found: install VDD and enable a display, or pick one with --output (see --list)"
    } else {
        "no virtual display on this PC; run Bredvid Setup again to install it"
    };
    match config.output {
        Some((a, o)) => outputs
            .iter()
            .find(|x| x.adapter == a && x.output == o)
            .ok_or(format!("no display {a}:{o}{see_list}")),
        None => outputs
            .iter()
            .find(|x| x.is_virtual())
            .ok_or_else(|| no_vdd.to_string()),
    }
}

/// Reads ffmpeg's output and queues packets for the socket. When the socket
/// can't keep up the queue fills; then frames are dropped until the next
/// keyframe so latency never builds up.
fn pump(stdout: ChildStdout, tx: SyncSender<Packet>, on_event: &OnEvent) {
    let mut flv = FlvReader::new(BufReader::new(stdout));
    let mut skipping = false;
    loop {
        let packet = match flv.next_packet() {
            Ok(Some(p)) => p,
            Ok(None) => return,
            Err(e) => {
                on_event(Event::Log(format!("  bad ffmpeg output: {e}")));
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

/// Writes packets to the client until the pipeline stops or the PC stops the
/// session; returns the frame count. Logs stats every 5 s and sends
/// [`Event::Stats`] every second.
fn forward(rx: &Receiver<Packet>, w: &mut impl Write, ctx: &Ctx, live: &Live) -> io::Result<u64> {
    let (mut frames, mut window_frames, mut window_bytes) = (0u64, 0u32, 0usize);
    let (mut second_frames, mut second_bytes) = (0u32, 0usize);
    let mut window = Instant::now();
    let mut second = Instant::now();
    loop {
        if live.closing() {
            return Ok(frames);
        }
        let packet = match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(p) => p,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };
        match packet {
            Packet::Config(c) => protocol::write_msg(w, protocol::CODEC_CONFIG, &c)?,
            Packet::Frame { pts_ms, key, data } => {
                protocol::write_frame(w, u64::from(pts_ms) * 1000, key, &data)?;
                frames += 1;
                window_frames += 1;
                window_bytes += data.len();
                second_frames += 1;
                second_bytes += data.len();
            }
        }
        w.flush()?;
        let elapsed = second.elapsed();
        if elapsed >= Duration::from_secs(1) {
            let secs = elapsed.as_secs_f64();
            ctx.emit(Event::Stats(Stats {
                fps: f64::from(second_frames) / secs,
                mbps: second_bytes as f64 * 8.0 / secs / 1e6,
            }));
            (second, second_frames, second_bytes) = (Instant::now(), 0, 0);
        }
        let elapsed = window.elapsed();
        if elapsed >= Duration::from_secs(5) {
            let secs = elapsed.as_secs_f64();
            ctx.log(format!(
                "  {:.0} fps, {:.1} Mbit/s",
                f64::from(window_frames) / secs,
                window_bytes as f64 * 8.0 / secs / 1e6
            ));
            (window, window_frames, window_bytes) = (Instant::now(), 0, 0);
        }
    }
    Ok(frames)
}
