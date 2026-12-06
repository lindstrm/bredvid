//! Checks the UI-facing server API end to end, without a UI or a phone:
//! a test-pattern server (ffmpeg + x264) streams to clients in this process
//! over loopback. `Control::disconnect` and `Control::forget` must each end a
//! stream with CLOSE, the same device connecting again must replace its own
//! session (no CLOSE), two devices must stream at once with per-device
//! events and per-device disconnect, and a fifth device must be refused.
//!
//!   XDG_CONFIG_HOME=/tmp/somewhere cargo run --example control -- PORT [FFMPEG]
//!
//! Point XDG_CONFIG_HOME somewhere disposable: the server writes pairing.json there.

use bredvid_host::protocol::{self, Close, Hello, PROTO_VERSION, StreamStart};
use bredvid_host::server::{
    Config, EndReason, Event, MAX_SESSIONS, OnEvent, Pipeline, Server, SessionEnd, StreamSettings,
};
use bredvid_host::{ffmpeg::Encoder, log};
use std::net::TcpStream;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const DEVICE: &str = "control-check-device";

/// How a client's stream ended.
#[derive(Debug, PartialEq)]
enum End {
    /// CLOSE with this reason.
    Close(String),
    /// The socket closed without CLOSE.
    Dropped,
    /// ERROR with this text.
    Error(String),
}

/// A loopback client streaming in the background.
struct Client {
    frames: Arc<AtomicU32>,
    end: JoinHandle<End>,
}

impl Client {
    fn start(port: u16, device_id: &str) -> Self {
        let frames = Arc::new(AtomicU32::new(0));
        let (count, id) = (frames.clone(), device_id.to_string());
        let end = thread::spawn(move || stream_until_close(port, &id, &count));
        Self { frames, end }
    }

    fn frames(&self) -> u32 {
        self.frames.load(Ordering::Relaxed)
    }

    fn join(self) -> (u32, End) {
        let end = self.end.join().unwrap();
        (self.frames.load(Ordering::Relaxed), end)
    }
}

fn main() {
    let mut args = std::env::args().skip(1);
    let port: u16 = args.next().and_then(|p| p.parse().ok()).expect("PORT");
    let ffmpeg = args.next().unwrap_or_else(|| "ffmpeg".into());

    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = lines.clone();
    log::set_sink(Arc::new(move |l| sink.lock().unwrap().push(l.to_string())));
    let events = Arc::new(Mutex::new(Vec::<Event>::new()));
    let into = events.clone();
    let on_event: OnEvent = Arc::new(move |e| {
        if let Event::Log(l) = &e {
            println!("host: {l}");
        }
        into.lock().unwrap().push(e)
    });
    let config = Config {
        port,
        test: true,
        encoders: Some(vec![Pipeline::Ffmpeg(Encoder::X264)]),
        ffmpeg: ffmpeg.into(),
        ..Config::default()
    };
    let server = Server::bind(config, on_event).expect("bind");
    let control = server.control();
    control.set_settings(StreamSettings {
        bitrate_kbps: 4000,
        fps: 15,
    });
    thread::spawn(move || server.serve());

    // 1: disconnect
    let client = Client::start(port, DEVICE);
    thread::sleep(Duration::from_secs(3));
    let sessions = control.sessions();
    assert_eq!(sessions.len(), 1, "{sessions:?}");
    let session = &sessions[0];
    println!(
        "session: {} via {:?}, {}x{} at {} fps, {} kbit/s, pipeline {}, encoder {:?}",
        session.device,
        session.transport,
        session.width,
        session.height,
        session.fps,
        session.bitrate_kbps,
        session.pipeline,
        session.encoder
    );
    assert_eq!((session.fps, session.bitrate_kbps), (15, 4000));
    assert!(control.disconnect(), "disconnect found no session");
    let (frames, end) = client.join();
    println!("1. disconnect: client got {frames} frames, then {end:?}");
    assert!(frames > 0);
    assert_eq!(end, End::Close(protocol::CLOSE_DISCONNECTED.into()));
    assert!(control.wait_idle(Duration::from_secs(2)));
    assert!(!control.disconnect(), "nothing should be running now");

    // 2: forget the streaming device
    let client = Client::start(port, DEVICE);
    thread::sleep(Duration::from_secs(2));
    let paired = control.pairing().devices();
    assert!(paired.iter().any(|d| d.device_id == DEVICE), "{paired:?}");
    assert!(control.forget(DEVICE).unwrap(), "it was paired");
    let (frames, end) = client.join();
    println!("2. forget: client got {frames} frames, then {end:?}");
    assert_eq!(end, End::Close(protocol::CLOSE_FORGOTTEN.into()));
    assert!(
        control
            .pairing()
            .devices()
            .iter()
            .all(|d| d.device_id != DEVICE)
    );
    assert!(control.wait_idle(Duration::from_secs(2)));

    // 3: the same device connects again (Wi-Fi -> USB): it replaces its own
    // session, and the old connection just closes (no CLOSE)
    let first = Client::start(port, "same-device");
    thread::sleep(Duration::from_secs(2));
    let again = Client::start(port, "same-device");
    let (frames, end) = first.join();
    println!("3. same device again: first connection got {frames} frames, then {end:?}");
    assert!(frames > 0 && end == End::Dropped);
    thread::sleep(Duration::from_secs(2));
    let ids: Vec<String> = control
        .sessions()
        .into_iter()
        .map(|s| s.device_id)
        .collect();
    assert_eq!(ids, ["same-device"]);
    assert!(again.frames() > 0);
    assert!(control.disconnect());
    let (frames, end) = again.join();
    println!("   then disconnect: second connection got {frames} frames, then {end:?}");
    assert_eq!(end, End::Close(protocol::CLOSE_DISCONNECTED.into()));
    assert!(control.wait_idle(Duration::from_secs(2)));

    // 4: two devices at once; disconnect one, the other keeps streaming
    let stats_before = events.lock().unwrap().len();
    let tab = Client::start(port, "tab");
    let pixel = Client::start(port, "pixel");
    thread::sleep(Duration::from_secs(3));
    let ids: Vec<String> = control
        .sessions()
        .into_iter()
        .map(|s| s.device_id)
        .collect();
    println!(
        "4. two devices: sessions {ids:?}, frames tab {} pixel {}",
        tab.frames(),
        pixel.frames()
    );
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&"tab".into()) && ids.contains(&"pixel".into()));
    assert!(tab.frames() > 0 && pixel.frames() > 0);
    assert!(control.disconnect_device("tab"));
    assert!(!control.disconnect_device("nobody"));
    let (tab_frames, end) = tab.join();
    println!("   disconnect tab: it got {tab_frames} frames, then {end:?}");
    assert_eq!(end, End::Close(protocol::CLOSE_DISCONNECTED.into()));
    let at_close = pixel.frames();
    thread::sleep(Duration::from_secs(2));
    let later = pixel.frames();
    println!("   pixel kept streaming: {at_close} -> {later} frames");
    assert!(later > at_close, "the other device must keep streaming");
    let ids: Vec<String> = control
        .sessions()
        .into_iter()
        .map(|s| s.device_id)
        .collect();
    assert_eq!(ids, ["pixel"]);

    // 5: up to four at once; a fifth is refused with a message
    let more: Vec<Client> = ["b", "c", "d"]
        .iter()
        .map(|d| Client::start(port, d))
        .collect();
    thread::sleep(Duration::from_secs(3));
    assert_eq!(control.sessions().len(), MAX_SESSIONS);
    let fifth = Client::start(port, "fifth");
    let (frames, end) = fifth.join();
    println!("5. a fifth device: {frames} frames, then {end:?}");
    assert!(
        matches!(&end, End::Error(m) if m.contains("already showing 4 devices")),
        "{end:?}"
    );
    assert_eq!(
        control.sessions().len(),
        MAX_SESSIONS,
        "nobody was taken over"
    );
    assert!(control.disconnect());
    for c in more.into_iter().chain([pixel]) {
        let (_, end) = c.join();
        assert_eq!(end, End::Close(protocol::CLOSE_DISCONNECTED.into()));
    }
    assert!(control.wait_idle(Duration::from_secs(3)));

    let events = events.lock().unwrap();
    let count = |f: fn(&Event) -> bool| events.iter().filter(|e| f(e)).count();
    let started = count(|e| matches!(e, Event::SessionStarted(_)));
    let stats = count(|e| matches!(e, Event::Stats(_)));
    let ends: Vec<&SessionEnd> = events
        .iter()
        .filter_map(|e| match e {
            Event::SessionEnded(end) => Some(end),
            _ => None,
        })
        .collect();
    let paired_events = count(|e| matches!(e, Event::Paired { .. }));
    println!(
        "events: {started} started, {stats} stats, {paired_events} paired, ended: {:?}",
        ends.iter()
            .map(|e| (e.device_id.as_str(), e.reason))
            .collect::<Vec<_>>()
    );
    if let Some(Event::Stats(s)) = events.iter().find(|e| matches!(e, Event::Stats(_))) {
        println!(
            "first stats: {} {:.1} fps, {:.2} Mbit/s",
            s.device_id, s.fps, s.mbps
        );
    }
    // Stats are per device: both of step 4's devices got their own.
    let stats_for = |id: &str| {
        events[stats_before..]
            .iter()
            .filter(|e| matches!(e, Event::Stats(s) if s.device_id == id))
            .count()
    };
    println!(
        "step 4+ stats: tab {}, pixel {}",
        stats_for("tab"),
        stats_for("pixel")
    );
    assert!(stats_for("tab") >= 2 && stats_for("pixel") >= 4);
    assert_eq!(started, 9, "1 + 1 + 2 + 2 + 3");
    assert!(stats >= 2, "stats come every second while streaming");
    assert_eq!(
        paired_events, 10,
        "loopback pairs on first contact (again without auth), the fifth too"
    );
    let reasons: Vec<(&str, EndReason, bool)> = ends
        .iter()
        .map(|e| (e.device_id.as_str(), e.reason, e.started))
        .collect();
    assert_eq!(
        reasons[..6],
        [
            (DEVICE, EndReason::Disconnected, true),
            (DEVICE, EndReason::Forgotten, true),
            ("same-device", EndReason::TakenOver, true),
            ("same-device", EndReason::Disconnected, true),
            ("tab", EndReason::Disconnected, true),
            ("fifth", EndReason::Failed, false),
        ]
    );
    let mut rest: Vec<&str> = reasons[6..]
        .iter()
        .map(|(id, reason, started)| {
            assert_eq!((*reason, *started), (EndReason::Disconnected, true));
            *id
        })
        .collect();
    rest.sort();
    assert_eq!(rest, ["b", "c", "d", "pixel"]);
    let lines = lines.lock().unwrap();
    println!("log sink got {} lines: {:?}", lines.len(), *lines);
    println!("control check passed");
}

/// Streams as a loopback client until the host closes, counting frames.
fn stream_until_close(port: u16, device_id: &str, frames: &AtomicU32) -> End {
    let stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let (mut r, mut w) = (&stream, &stream);
    let (kind, _) = protocol::read_msg(&mut r).expect("challenge");
    assert_eq!(kind, protocol::CHALLENGE);
    let hello = Hello {
        proto: PROTO_VERSION,
        name: format!("Control Check {device_id}"),
        width: 320,
        height: 240,
        fps: 60,
        device_id: device_id.into(),
        auth: None,
        pair_code: None,
        width_mm: 0,
        height_mm: 0,
    };
    protocol::write_msg(
        &mut w,
        protocol::HELLO,
        &serde_json::to_vec(&hello).unwrap(),
    )
    .unwrap();
    loop {
        let (kind, payload) = match protocol::read_msg(&mut r) {
            Ok(m) => m,
            Err(_) => return End::Dropped,
        };
        match kind {
            protocol::FRAME => {
                frames.fetch_add(1, Ordering::Relaxed);
            }
            protocol::STREAM_START => {
                let s: StreamStart = serde_json::from_slice(&payload).unwrap();
                assert_eq!((s.width, s.height), (320, 240));
            }
            protocol::CLOSE => {
                let c: Close = serde_json::from_slice(&payload).unwrap();
                // The host closes right after CLOSE.
                let after = protocol::read_msg(&mut r);
                assert!(after.is_err(), "nothing may follow CLOSE");
                return End::Close(c.reason);
            }
            protocol::ERROR => return End::Error(String::from_utf8_lossy(&payload).into()),
            _ => {}
        }
    }
}
