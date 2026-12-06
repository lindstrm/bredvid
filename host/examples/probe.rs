//! Connects to a host the way the Android app does and saves the stream, so the
//! host can be tested without a phone.
//!
//! cargo run --example probe -- [HOST:PORT] [WIDTHxHEIGHT] [FRAMES] [OUT.h264]
//!     [--device ID] [--secret-file PATH] [--code CODE] [--name NAME]
//!
//! --device ID         device ID sent in HELLO (default "probe")
//! --secret-file PATH  hex secret for this host: used for `auth` if the file
//!                     exists, and (over)written when the host sends PAIRED
//! --code CODE         pairing code shown by the host, sent as `pair_code`
//! --name NAME         device name sent in HELLO (default "probe")
//!
//! FRAMES 0 stops right after STREAM_START. Exits with 3 on PAIR_REQUIRED.
//! A connection from 127.0.0.1 counts as USB (trusted); use the PC's LAN
//! address to test pairing as a Wi-Fi device would.

use bredvid_host::pairing;
use bredvid_host::protocol::{
    self, Challenge, Hello, PROTO_VERSION, PairRequired, Paired, StreamStart, from_hex, to_hex,
};
use std::error::Error;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Opts {
    positional: Vec<String>,
    device: Option<String>,
    secret_file: Option<PathBuf>,
    code: Option<String>,
    name: Option<String>,
}

fn parse() -> Result<Opts, String> {
    let mut o = Opts::default();
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        let mut value = || it.next().ok_or(format!("{a} needs a value"));
        match a.as_str() {
            "--device" => o.device = Some(value()?),
            "--secret-file" => o.secret_file = Some(value()?.into()),
            "--code" => o.code = Some(value()?),
            "--name" => o.name = Some(value()?),
            _ if a.starts_with("--") => return Err(format!("unknown option {a}")),
            _ => o.positional.push(a),
        }
    }
    Ok(o)
}

fn main() -> Result<(), Box<dyn Error>> {
    let opts = parse()?;
    let mut args = opts.positional.iter().cloned();
    let addr = args
        .next()
        .unwrap_or_else(|| format!("127.0.0.1:{}", protocol::DEFAULT_PORT));
    let size = args.next().unwrap_or_else(|| "1280x800".into());
    let (w, h) = size.split_once('x').ok_or("size must be WIDTHxHEIGHT")?;
    let want: u64 = args.next().map(|s| s.parse()).transpose()?.unwrap_or(120);
    let out_path = args.next().unwrap_or_else(|| "probe.h264".into());
    let device_id = opts.device.clone().unwrap_or_else(|| "probe".into());

    let mut s = TcpStream::connect(&addr)?;
    s.set_nodelay(true)?;
    // Like the app: generous until the stream starts (a takeover can take seconds).
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    let (kind, payload) = protocol::read_msg(&mut s)?;
    if kind != protocol::CHALLENGE {
        return Err(format!("expected CHALLENGE, got message type {kind}").into());
    }
    let challenge: Challenge = serde_json::from_slice(&payload)?;
    let nonce = from_hex(&challenge.nonce).ok_or("bad nonce")?;
    println!(
        "challenge: {} (host id {})",
        challenge.host_name, challenge.host_id
    );

    let secret = match &opts.secret_file {
        Some(path) if path.exists() => {
            let text = fs::read_to_string(path)?;
            Some(from_hex(text.trim()).ok_or("the secret file isn't hex")?)
        }
        _ => None,
    };
    let hello = Hello {
        proto: PROTO_VERSION,
        name: opts.name.clone().unwrap_or_else(|| "probe".into()),
        width: w.parse()?,
        height: h.parse()?,
        fps: 60,
        auth: secret
            .as_ref()
            .map(|k| to_hex(&pairing::auth_tag(k, &nonce, &device_id))),
        device_id,
        pair_code: opts.code.clone(),
        width_mm: 0,
        height_mm: 0,
    };
    println!(
        "hello: device {}, auth {}, code {}",
        hello.device_id,
        if hello.auth.is_some() { "yes" } else { "no" },
        hello.pair_code.as_deref().unwrap_or("none")
    );
    protocol::write_msg(&mut s, protocol::HELLO, &serde_json::to_vec(&hello)?)?;

    let mut out = BufWriter::new(File::create(&out_path)?);
    let started = Instant::now();
    let mut first_frame = None;
    let (mut frames, mut keys, mut bytes) = (0u64, 0u64, 0usize);
    let mut streaming = false;
    let report = |frames: u64, keys: u64, bytes: usize, first: Option<Instant>| {
        let Some(first) = first else {
            return "no frames".to_string();
        };
        let secs = first.elapsed().as_secs_f64();
        format!(
            "{frames} frames ({keys} key), first after {} ms, then {:.1} fps at {:.1} Mbit/s; saved {out_path}",
            (first - started).as_millis(),
            frames.saturating_sub(1) as f64 / secs,
            bytes as f64 * 8.0 / secs / 1e6
        )
    };
    while !(streaming && frames >= want) {
        let (kind, payload) = match protocol::read_msg(&mut s) {
            Ok(m) => m,
            Err(e) if streaming => {
                out.flush()?;
                println!("{}", report(frames, keys, bytes, first_frame));
                return Err(format!("stream ended after {frames} frames: {e}").into());
            }
            Err(e) => return Err(e.into()),
        };
        match kind {
            protocol::PAIRED => {
                let paired: Paired = serde_json::from_slice(&payload)?;
                match &opts.secret_file {
                    Some(path) => {
                        fs::write(path, format!("{}\n", paired.secret))?;
                        println!("paired: got a new secret, saved to {}", path.display());
                    }
                    None => println!("paired: got a new secret (no --secret-file to keep it)"),
                }
            }
            protocol::PAIR_REQUIRED => {
                let pr: PairRequired = serde_json::from_slice(&payload)?;
                println!("pair required: {}", pr.reason);
                std::process::exit(3);
            }
            protocol::STREAM_START => {
                let st: StreamStart = serde_json::from_slice(&payload)?;
                println!("stream: {} {}x{}", st.codec, st.width, st.height);
                streaming = true;
                s.set_read_timeout(Some(Duration::from_secs(3)))?;
            }
            protocol::CODEC_CONFIG => {
                println!("codec config: {} bytes", payload.len());
                out.write_all(&payload)?;
            }
            protocol::FRAME => {
                let (head, data) = payload.split_at_checked(9).ok_or("short frame")?;
                keys += u64::from(head[8] & protocol::FLAG_KEY);
                out.write_all(data)?;
                bytes += data.len();
                frames += 1;
                first_frame.get_or_insert_with(Instant::now);
            }
            protocol::ERROR => {
                return Err(format!("host refused: {}", String::from_utf8_lossy(&payload)).into());
            }
            other => return Err(format!("unexpected message type {other}").into()),
        }
    }
    out.flush()?;
    if want > 0 {
        println!("{}", report(frames, keys, bytes, first_frame));
    }
    Ok(())
}
