//! Checks the UI-facing server API end to end, without a UI or a phone:
//! a test-pattern server (ffmpeg + x264) streams to a client in this process
//! over loopback, then `Control::disconnect` and `Control::forget` must each
//! end the stream with CLOSE, and the session events must arrive.
//!
//!   XDG_CONFIG_HOME=/tmp/somewhere cargo run --example control -- PORT [FFMPEG]
//!
//! Point XDG_CONFIG_HOME somewhere disposable: the server writes pairing.json there.

use bredvid_host::protocol::{self, Close, Hello, PROTO_VERSION, StreamStart};
use bredvid_host::server::{
    Config, EndReason, Event, OnEvent, Pipeline, Server, SessionEnd, StreamSettings,
};
use bredvid_host::{ffmpeg::Encoder, log};
use std::net::TcpStream;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

const DEVICE: &str = "control-check-device";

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
        match_resolution: true,
    });
    thread::spawn(move || server.serve());

    // 1: disconnect
    let client = thread::spawn(move || stream_until_close(port, DEVICE));
    thread::sleep(Duration::from_secs(3));
    let session = control.session().expect("a session is running");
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
    let (frames, reason) = client.join().unwrap();
    println!("1. disconnect: client got {frames} frames, then CLOSE {reason:?}");
    assert!(frames > 0);
    assert_eq!(reason.as_deref(), Some(protocol::CLOSE_DISCONNECTED));
    assert!(control.wait_idle(Duration::from_secs(2)));
    assert!(!control.disconnect(), "nothing should be running now");

    // 2: forget the streaming device
    let client = thread::spawn(move || stream_until_close(port, DEVICE));
    thread::sleep(Duration::from_secs(2));
    let paired = control.pairing().devices();
    assert!(paired.iter().any(|d| d.device_id == DEVICE), "{paired:?}");
    assert!(control.forget(DEVICE).unwrap(), "it was paired");
    let (frames, reason) = client.join().unwrap();
    println!("2. forget: client got {frames} frames, then CLOSE {reason:?}");
    assert_eq!(reason.as_deref(), Some(protocol::CLOSE_FORGOTTEN));
    assert!(
        control
            .pairing()
            .devices()
            .iter()
            .all(|d| d.device_id != DEVICE)
    );
    assert!(control.wait_idle(Duration::from_secs(2)));

    // 3: a second device takes over a running stream (no CLOSE for the first)
    let first = thread::spawn(move || stream_until_close(port, "first-device"));
    thread::sleep(Duration::from_secs(2));
    let second = thread::spawn(move || stream_until_close(port, "second-device"));
    let (frames, reason) = first.join().unwrap();
    println!(
        "3. takeover: first client got {frames} frames, then the socket closed, CLOSE {reason:?}"
    );
    assert!(frames > 0 && reason.is_none());
    thread::sleep(Duration::from_secs(2));
    assert_eq!(
        control.session().map(|s| s.device_id),
        Some("second-device".into())
    );
    assert!(control.disconnect());
    let (frames, reason) = second.join().unwrap();
    println!("   then disconnect: second client got {frames} frames, then CLOSE {reason:?}");
    assert_eq!(reason.as_deref(), Some(protocol::CLOSE_DISCONNECTED));
    assert!(control.wait_idle(Duration::from_secs(2)));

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
        ends.iter().map(|e| e.reason).collect::<Vec<_>>()
    );
    if let Some(Event::Stats(s)) = events.iter().find(|e| matches!(e, Event::Stats(_))) {
        println!("first stats: {:.1} fps, {:.2} Mbit/s", s.fps, s.mbps);
    }
    assert_eq!(started, 4);
    assert!(stats >= 2, "stats come every second while streaming");
    assert_eq!(
        paired_events, 4,
        "loopback pairs on first contact (again without auth)"
    );
    assert_eq!(
        ends.iter()
            .map(|e| (e.reason, e.started))
            .collect::<Vec<_>>(),
        [
            (EndReason::Disconnected, true),
            (EndReason::Forgotten, true),
            (EndReason::TakenOver, true),
            (EndReason::Disconnected, true)
        ]
    );
    let lines = lines.lock().unwrap();
    println!("log sink got {} lines: {:?}", lines.len(), *lines);
    println!("control check passed");
}

/// Streams as a loopback client until the host closes; returns the frame
/// count and the CLOSE reason (None if it closed without CLOSE).
fn stream_until_close(port: u16, device_id: &str) -> (u32, Option<String>) {
    let stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let (mut r, mut w) = (&stream, &stream);
    let (kind, _) = protocol::read_msg(&mut r).expect("challenge");
    assert_eq!(kind, protocol::CHALLENGE);
    let hello = Hello {
        proto: PROTO_VERSION,
        name: "Control Check".into(),
        width: 320,
        height: 240,
        fps: 60,
        device_id: device_id.into(),
        auth: None,
        pair_code: None,
    };
    protocol::write_msg(
        &mut w,
        protocol::HELLO,
        &serde_json::to_vec(&hello).unwrap(),
    )
    .unwrap();
    let mut frames = 0;
    loop {
        let (kind, payload) = match protocol::read_msg(&mut r) {
            Ok(m) => m,
            Err(_) => return (frames, None),
        };
        match kind {
            protocol::FRAME => frames += 1,
            protocol::STREAM_START => {
                let s: StreamStart = serde_json::from_slice(&payload).unwrap();
                assert_eq!((s.width, s.height), (320, 240));
            }
            protocol::CLOSE => {
                let c: Close = serde_json::from_slice(&payload).unwrap();
                // The host closes right after CLOSE.
                let after = protocol::read_msg(&mut r);
                assert!(after.is_err(), "nothing may follow CLOSE");
                return (frames, Some(c.reason));
            }
            protocol::ERROR => panic!("host error: {}", String::from_utf8_lossy(&payload)),
            _ => {}
        }
    }
}
