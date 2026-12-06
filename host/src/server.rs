//! The host's network side: accepts connections, runs the pairing handshake
//! off the accept thread, and streams to up to [`MAX_SESSIONS`] devices at
//! once, each on its own virtual display (see [`assign`]). Used by the
//! console binary (`main.rs`) and the tray app, which gets everything worth
//! showing through [`Event`]s.
//!
//! Threads: the accept loop hands every connection to its own handshake
//! thread (at most [`MAX_HANDSHAKES`] at once, each with a [`HELLO_TIMEOUT`]
//! deadline). Accepted connections go over a channel to one coordinator
//! thread. A device that is already streaming (say, it switched from Wi-Fi
//! to USB) replaces its own session: the old one is shut down and joined, so
//! its capture is released, before the new one starts. Another device gets
//! a session of its own, which picks a free virtual display (or has the
//! driver add one, and is refused when that fails). A fifth device is
//! refused. With `--output` (one fixed
//! display) the newest connection takes over, as it always did. A
//! connection that is refused or never says hello never touches a stream.
//!
//! A UI follows the server through [`Event`]s (per session: started,
//! updated, ended, stats every second; pairing) and steers it with a
//! [`Control`] handle (disconnect one device or all, forget, stream
//! settings, the USB watcher switch).

use crate::assign::{self, Plan, Sticky};
use crate::discovery;
use crate::display;
use crate::ffmpeg::{Encoder, Ffmpeg, Settings, Source};
use crate::flv::{FlvReader, Packet};
use crate::idd;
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
/// Devices that may stream at once (each on its own virtual display).
pub const MAX_SESSIONS: usize = assign::MAX_SESSIONS;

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
    /// Several devices can stream at once; `device_id` tells them apart (a
    /// device has one session at a time).
    SessionStarted(SessionInfo),
    /// More is known about a running session (the encoder and the capture
    /// adapter once the native pipeline has opened them, or a fallback
    /// encoder); replaces what [`Event::SessionStarted`] said for its device.
    SessionUpdated(SessionInfo),
    /// An accepted connection is over, whether or not it got to stream.
    SessionEnded(SessionEnd),
    /// Every second while a device streams: what went out to it in the last second.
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
    /// test pattern. A driver reload can rename it; `display_id` stays.
    pub display: Option<String>,
    /// The captured display's `display::Output::id` (its monitor ID); `None`
    /// for the test pattern.
    pub display_id: Option<String>,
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
    /// Another accepted connection took over: the same device connecting
    /// again, or (with `--output`) any device.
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Stats {
    /// Which session these are for.
    pub device_id: String,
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
            Source::Desktop { .. } | Source::Driver { .. } => vec![Pipeline::Native],
            Source::Test { .. } => vec![
                Pipeline::Ffmpeg(Encoder::Nvenc),
                Pipeline::Ffmpeg(Encoder::X264),
            ],
        }
    }
}

/// Where the native pipeline takes a session's frames from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Capture {
    /// A VDD display through Desktop Duplication.
    #[default]
    Duplication,
    /// Spike: a monitor of Bredvid's own display driver per session, read
    /// from the driver's frame ring ([`idd`]); shows DRM video, no VDD.
    Idd,
}

impl Capture {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "duplication" => Some(Capture::Duplication),
            "idd" => Some(Capture::Idd),
            _ => None,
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
    /// Capture adapter and output (one device at a time, the newest takes
    /// over); `None` gives each device its own VDD display.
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
    /// Desktop Duplication of a VDD display, or (spike) Bredvid's display driver.
    pub capture: Capture,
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
            capture: Capture::Duplication,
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
    /// One session picks (and maybe adds) a virtual display at a time.
    assigning: Mutex<()>,
}

/// Steers a running server from another thread (the UI). Cheap to clone.
#[derive(Clone)]
pub struct Control(Arc<ControlInner>);

struct ControlInner {
    pairing: Arc<Pairing>,
    settings: Mutex<StreamSettings>,
    usb: Arc<AtomicBool>,
    /// Sessions that haven't ended, oldest first.
    sessions: Mutex<Vec<Arc<Live>>>,
    /// Which virtual display each device had last.
    sticky: Sticky,
}

/// Why the PC is ending a session.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Stop {
    Disconnected,
    Forgotten,
    TakenOver,
}

/// A running session as the coordinator and [`Control`] see it.
struct Live {
    /// Unique for this server run.
    id: u64,
    device_id: String,
    /// A clone of the session's socket, for shutting it down.
    stream: TcpStream,
    stop: Mutex<Option<Stop>>,
    ended: AtomicBool,
    info: Mutex<Option<SessionInfo>>,
    /// The virtual display it holds (`display::Output::id`), once it has one;
    /// None for the test pattern and `--output`.
    display: Mutex<Option<String>>,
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
    fn new(pairing: Arc<Pairing>, config: &Config, sticky: Sticky) -> Self {
        Self(Arc::new(ControlInner {
            pairing,
            settings: Mutex::new(StreamSettings {
                bitrate_kbps: config.bitrate_kbps,
                fps: config.fps.unwrap_or(0),
                match_resolution: config.match_resolution,
            }),
            usb: Arc::new(AtomicBool::new(true)),
            sessions: Mutex::new(Vec::new()),
            sticky,
        }))
    }

    /// Ends every running session: each device gets CLOSE and goes back to
    /// its start screen without reconnecting. Returns at once; false if
    /// nothing was streaming.
    pub fn disconnect(&self) -> bool {
        self.stop_where(Stop::Disconnected, |_| true)
    }

    /// Ends `device_id`'s session like [`Control::disconnect`]; the others
    /// keep streaming. False if that device wasn't streaming.
    pub fn disconnect_device(&self, device_id: &str) -> bool {
        self.stop_where(Stop::Disconnected, |live| live.device_id == device_id)
    }

    /// Unpairs `device_id` (see [`Pairing::forget`]), forgets its display and
    /// ends its stream if it has one. Ok(false) if it wasn't paired.
    pub fn forget(&self, device_id: &str) -> Result<bool, String> {
        let removed = self.0.pairing.forget(device_id)?;
        self.0.sticky.forget(device_id);
        self.stop_where(Stop::Forgotten, |live| live.device_id == device_id);
        Ok(removed)
    }

    /// Waits until no session runs (after [`Control::disconnect`]); false on timeout.
    pub fn wait_idle(&self, timeout: Duration) -> bool {
        let until = Instant::now() + timeout;
        while !lock(&self.0.sessions).is_empty() {
            if Instant::now() >= until {
                return false;
            }
            thread::sleep(Duration::from_millis(20));
        }
        true
    }

    /// The sessions that are streaming, in the order they started.
    pub fn sessions(&self) -> Vec<SessionInfo> {
        let lives = lock(&self.0.sessions).clone();
        lives.iter().filter_map(|l| lock(&l.info).clone()).collect()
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

    fn stop_where(&self, why: Stop, which: impl Fn(&Live) -> bool) -> bool {
        let lives: Vec<Arc<Live>> = lock(&self.0.sessions)
            .iter()
            .filter(|l| which(l) && !l.ended.load(Ordering::Acquire))
            .cloned()
            .collect();
        for live in &lives {
            live.request_stop(why);
            // The session notices within ~100 ms and sends CLOSE itself; if
            // it's stuck in a write, cut the connection.
            let live = live.clone();
            thread::spawn(move || {
                thread::sleep(CLOSE_GRACE);
                if !live.ended.load(Ordering::Acquire) {
                    let _ = live.stream.shutdown(Shutdown::Both);
                }
            });
        }
        !lives.is_empty()
    }

    fn add(&self, live: Arc<Live>) {
        lock(&self.0.sessions).push(live);
    }

    fn remove(&self, live: &Arc<Live>) {
        lock(&self.0.sessions).retain(|l| !Arc::ptr_eq(l, live));
    }

    /// The displays other running sessions hold.
    fn held(&self, me: &Live) -> Vec<String> {
        let lives = lock(&self.0.sessions).clone();
        lives
            .iter()
            .filter(|l| l.id != me.id && !l.ended.load(Ordering::Acquire))
            .filter_map(|l| lock(&l.display).clone())
            .collect()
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
        let sticky = Sticky::open(path.parent().map(|d| d.join(assign::FILE_NAME)));
        let pairing = Arc::new(Pairing::open(path)?);
        let host_id = pairing.host_id();
        let control = Control::new(pairing.clone(), &config, sticky);
        Ok(Self {
            listener,
            ctx: Arc::new(Ctx {
                config,
                on_event,
                pairing,
                host_id,
                host_name: discovery::computer_name(),
                control,
                assigning: Mutex::new(()),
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

/// What the coordinator does with an accepted connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Admit {
    /// A session of its own.
    New,
    /// End running session `i` first (no CLOSE), then start: the same device
    /// connecting again, or anyone with one fixed display (`single`).
    Replace(usize),
    /// [`MAX_SESSIONS`] devices are streaming already: refuse it.
    Full,
}

/// `running`: the device IDs of the sessions that haven't ended, oldest first.
fn admit(running: &[&str], device_id: &str, single: bool) -> Admit {
    if let Some(i) = running.iter().position(|d| single || *d == device_id) {
        Admit::Replace(i)
    } else if running.len() >= MAX_SESSIONS {
        Admit::Full
    } else {
        Admit::New
    }
}

/// Starts a session per accepted connection, replacing the device's own
/// earlier one (see [`admit`]).
fn coordinate(ctx: &Arc<Ctx>, queue: Receiver<Accepted>) {
    let mut running: Vec<(Arc<Live>, thread::JoinHandle<()>)> = Vec::new();
    let single = ctx.config.output.is_some();
    let mut next_id = 1u64;
    for conn in queue {
        let ctl = match conn.stream.try_clone() {
            Ok(c) => c,
            Err(e) => {
                ctx.log(format!("accept failed: {e}"));
                continue;
            }
        };
        let peer = conn.peer;
        // Join the sessions that ended by themselves: keeps their
        // SessionEnded ahead of the new session's events.
        let (done, still): (Vec<_>, Vec<_>) = running
            .drain(..)
            .partition(|(l, _)| l.ended.load(Ordering::Acquire));
        running = still;
        for (_, session) in done {
            let _ = session.join();
        }
        let name = pairing::clean_name(&conn.hello.name);
        let devices: Vec<&str> = running.iter().map(|(l, _)| l.device_id.as_str()).collect();
        match admit(&devices, &conn.hello.device_id, single) {
            Admit::Replace(i) => {
                let (old, session) = running.remove(i);
                if old.ended.load(Ordering::Acquire) {
                    ctx.log(format!("{peer}: connected"));
                } else {
                    if old.device_id == conn.hello.device_id && !single {
                        ctx.log(format!(
                            "{peer}: connected, taking over {name}'s earlier connection"
                        ));
                    } else {
                        ctx.log(format!("{peer}: connected, taking over"));
                    }
                    old.request_stop(Stop::TakenOver);
                    let _ = old.stream.shutdown(Shutdown::Both);
                }
                let _ = session.join();
            }
            Admit::Full => {
                refuse_full(ctx, conn, name);
                continue;
            }
            Admit::New => ctx.log(format!("{peer}: connected")),
        }
        let live = Arc::new(Live {
            id: next_id,
            device_id: conn.hello.device_id.clone(),
            stream: ctl,
            stop: Mutex::new(None),
            ended: AtomicBool::new(false),
            info: Mutex::new(None),
            display: Mutex::new(None),
        });
        next_id += 1;
        ctx.control.add(live.clone());
        let (ctx, session_live) = (ctx.clone(), live.clone());
        let session = thread::spawn(move || session_thread(conn, &ctx, &session_live));
        running.push((live, session));
    }
}

/// A fifth device: told why (ERROR, which the app shows) and closed.
fn refuse_full(ctx: &Ctx, conn: Accepted, device: String) {
    let msg = format!(
        "Bredvid is already showing {MAX_SESSIONS} devices; disconnect one of them on the PC first"
    );
    ctx.log(format!("{}: refused, {msg}", conn.peer));
    let _ = protocol::write_msg(&mut &conn.stream, protocol::ERROR, msg.as_bytes());
    let _ = conn.stream.shutdown(Shutdown::Both);
    ctx.emit(Event::SessionEnded(SessionEnd {
        device,
        device_id: conn.hello.device_id,
        reason: EndReason::Failed,
        error: Some(msg),
        started: false,
    }));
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
    ctx.control.remove(live);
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
    let (source, display, display_id, monitor) =
        match pick(ctx, hello, wanted.match_resolution, live) {
            Ok(s) => s,
            // Disconnected (or taken over) while it was being set up: no ERROR,
            // so a Disconnect still ends with CLOSE only.
            Err(_) if live.stop_reason().is_some() => return Ok(()),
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
        display_id: (!display_id.is_empty()).then(|| display_id.clone()),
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
            Pipeline::Native => {
                let input = (source, display_id, monitor);
                return run_native(input, &settings, &mut w, ctx, live, info);
            }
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

/// What to capture: the source, its `display::Output::id`, and with
/// `--capture idd` the session's driver monitor.
type Input = (Source, String, Option<idd::Monitor>);

/// Streams with the in-process Windows pipeline (no ffmpeg).
#[cfg(windows)]
fn run_native(
    (source, display_id, monitor): Input,
    settings: &Settings,
    w: &mut impl Write,
    ctx: &Arc<Ctx>,
    live: &Arc<Live>,
    info: SessionInfo,
) -> BoxResult<()> {
    use crate::native::{Config, Input, Session, Started};
    let input = match (source, monitor) {
        (_, Some(monitor)) => Input::Driver(monitor),
        (
            Source::Desktop {
                adapter, output, ..
            },
            None,
        ) => Input::Desktop {
            adapter,
            output,
            display_id,
        },
        _ => {
            let msg = if ctx.config.console {
                "the native encoder captures a display; use --encoder nvenc or x264 with --test"
            } else {
                "the native encoder captures a display, not the test pattern"
            };
            return refuse(w, msg.into());
        }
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
            input,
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
    _: Input,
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

/// [`pick_source`], or with `--capture idd` a monitor of Bredvid's display
/// driver at the device's size, made before STREAM_START so a missing or
/// failing driver refuses the connection with a reason ([`idd::Monitor`]).
#[allow(clippy::type_complexity)]
fn pick(
    ctx: &Ctx,
    hello: &Hello,
    match_resolution: bool,
    live: &Live,
) -> Result<(Source, Option<String>, String, Option<idd::Monitor>), String> {
    if ctx.config.capture != Capture::Idd || ctx.config.test {
        let (source, display, id) = pick_source(ctx, hello, match_resolution, live)?;
        return Ok((source, display, id, None));
    }
    let deadline = Instant::now() + vdd::BUDGET;
    // A takeover joins this session before the newcomer starts, so stop
    // waiting for Windows as soon as the session is told to stop.
    let cancel = || live.stop_reason().is_some();
    let monitor = idd::Monitor::create(
        &hello.device_id,
        hello.width,
        hello.height,
        hello.fps,
        deadline,
        &cancel,
        &|l| ctx.log(l),
    )?;
    let (width, height) = monitor.size();
    Ok((
        Source::Driver { width, height },
        Some(idd::DISPLAY_NAME.into()),
        monitor.display_id(),
        Some(monitor),
    ))
}

/// What to capture, the captured display's device name (`None` for the
/// test pattern) and its `display::Output::id` ("" for the test pattern).
/// Without `--output` the session gets a virtual display of its own first
/// ([`assign_display`]). With `match_resolution`, a VDD display that isn't the
/// device's size is switched to it ([`vdd::match_display`]); that can refuse
/// the connection while Windows asks for permission to add the mode. All of
/// it fits in [`vdd::BUDGET`], because the app waits 10 s for STREAM_START.
fn pick_source(
    ctx: &Ctx,
    hello: &Hello,
    match_resolution: bool,
    live: &Live,
) -> Result<(Source, Option<String>, String), String> {
    let config = &ctx.config;
    if config.test {
        return Ok((
            Source::Test {
                width: hello.width,
                height: hello.height,
            },
            None,
            String::new(),
        ));
    }
    let deadline = Instant::now() + vdd::BUDGET;
    let mut out = match config.output {
        Some(_) => choose_output(ctx, &display::outputs()?)?.clone(),
        None => assign_display(ctx, hello, live, deadline)?,
    };
    if match_resolution
        && out.is_virtual()
        && (out.width, out.height) != (hello.width, hello.height)
    {
        let req = vdd::Request {
            width: hello.width,
            height: hello.height,
            fps: hello.fps,
            display: out.id().to_string(),
        };
        let cancel = || live.stop_reason().is_some();
        if let vdd::Outcome::Refuse(msg) =
            vdd::match_display(&req, deadline, &cancel, &|l| ctx.log(l))
        {
            return Err(msg);
        }
        // Read again: the size changed, and after a driver reload the
        // display may have another name (or still be on its way back).
        let gone = || {
            "the virtual display went away while Bredvid was changing its resolution; connect again in a moment".to_string()
        };
        out = match config.output {
            Some(_) => choose_output(ctx, &display::outputs()?)?.clone(),
            None => display::find_vdd(&req.display)?.ok_or_else(gone)?,
        };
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
        out.id().to_string(),
    ))
}

fn no_vdd(config: &Config) -> &'static str {
    if config.console {
        "no Virtual Display Driver monitor found: install VDD and enable a display, or pick one with --output (see --list)"
    } else {
        "no virtual display on this PC; run Bredvid Setup again to install it"
    }
}

/// `--output`: the display to capture.
fn choose_output<'a>(
    ctx: &Ctx,
    outputs: &'a [display::Output],
) -> Result<&'a display::Output, String> {
    let config = &ctx.config;
    let see_list = if config.console { "; see --list" } else { "" };
    match config.output {
        Some((a, o)) => outputs
            .iter()
            .find(|x| x.adapter == a && x.output == o)
            .ok_or(format!("no display {a}:{o}{see_list}")),
        None => outputs
            .iter()
            .find(|x| x.is_virtual())
            .ok_or_else(|| no_vdd(config).to_string()),
    }
}

/// Gives the session a virtual display of its own ([`assign::plan`]): its
/// device's last one if free, another free one, or one the driver adds.
/// Otherwise the connection is refused.
fn assign_display(
    ctx: &Ctx,
    hello: &Hello,
    live: &Live,
    deadline: Instant,
) -> Result<display::Output, String> {
    let sticky = &ctx.control.0.sticky;
    let picking = lock(&ctx.assigning);
    // Adding a display leaves a second for the resolution switch after it.
    let until = deadline
        .checked_sub(Duration::from_secs(1))
        .unwrap_or(deadline);
    let mut screens = VddScreens { ctx, live, until };
    let held = ctx.control.held(live);
    let plan = assign::plan(&mut screens, &held, sticky.get(&hello.device_id).as_deref());
    if live.stop_reason().is_some() {
        // Stopped while a display was being added: use nothing.
        return Err("stopped".into());
    }
    let id = match plan {
        Plan::Use(id) => {
            // Taken before the next session looks.
            *lock(&live.display) = Some(id.clone());
            drop(picking);
            sticky.set(&hello.device_id, &id);
            id
        }
        Plan::Refuse(msg) => return Err(msg),
        Plan::NoDriver => return Err(no_vdd(&ctx.config).to_string()),
    };
    display::find_vdd(&id)?
        .ok_or_else(|| "the virtual display went away; connect again in a moment".to_string())
}

/// The real VDD displays for [`assign::plan`].
struct VddScreens<'a> {
    ctx: &'a Ctx,
    live: &'a Live,
    until: Instant,
}

impl assign::Screens for VddScreens<'_> {
    fn list(&mut self) -> Result<Vec<String>, String> {
        display::vdd_ids()
    }

    fn grow(&mut self, want: usize) -> vdd::Grown {
        let cancel = || self.live.stop_reason().is_some();
        vdd::grow(want, self.until, &cancel, &|l| self.ctx.log(l))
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
                device_id: live.device_id.clone(),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn admits_new_devices_replaces_their_own_and_refuses_a_fifth() {
        assert_eq!(admit(&[], "tab", false), Admit::New);
        assert_eq!(admit(&["tab"], "pixel", false), Admit::New);
        // Wi-Fi to USB: the same device replaces its own session only.
        assert_eq!(admit(&["tab", "pixel"], "pixel", false), Admit::Replace(1));
        let four = ["a", "b", "c", "d"];
        assert_eq!(admit(&four, "e", false), Admit::Full);
        assert_eq!(admit(&four, "c", false), Admit::Replace(2));
        // One fixed display (--output): the newest takes over, as before.
        assert_eq!(admit(&["tab"], "pixel", true), Admit::Replace(0));
        assert_eq!(admit(&[], "pixel", true), Admit::New);
    }
}
