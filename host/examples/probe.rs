//! Connects to a host the way the Android app does and saves the stream, so the
//! host can be tested without a phone.
//!
//! cargo run --example probe -- [HOST:PORT] [WIDTHxHEIGHT] [FRAMES] [OUT.h264]

use bredvid_host::protocol::{self, Hello, PROTO_VERSION, StreamStart};
use std::error::Error;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::net::TcpStream;
use std::time::Instant;

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args().skip(1);
    let addr = args
        .next()
        .unwrap_or_else(|| format!("127.0.0.1:{}", protocol::DEFAULT_PORT));
    let size = args.next().unwrap_or_else(|| "1280x800".into());
    let (w, h) = size.split_once('x').ok_or("size must be WIDTHxHEIGHT")?;
    let want: u64 = args.next().map(|s| s.parse()).transpose()?.unwrap_or(120);
    let out_path = args.next().unwrap_or_else(|| "probe.h264".into());

    let mut s = TcpStream::connect(&addr)?;
    s.set_nodelay(true)?;
    let hello = Hello {
        proto: PROTO_VERSION,
        name: "probe".into(),
        width: w.parse()?,
        height: h.parse()?,
        fps: 60,
    };
    protocol::write_msg(&mut s, protocol::HELLO, &serde_json::to_vec(&hello)?)?;

    let mut out = BufWriter::new(File::create(&out_path)?);
    let started = Instant::now();
    let mut first_frame = None;
    let (mut frames, mut keys, mut bytes) = (0u64, 0u64, 0usize);
    while frames < want {
        let (kind, payload) = protocol::read_msg(&mut s)?;
        match kind {
            protocol::STREAM_START => {
                let st: StreamStart = serde_json::from_slice(&payload)?;
                println!("stream: {} {}x{}", st.codec, st.width, st.height);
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
    let first = first_frame.ok_or("no frames")?;
    let secs = first.elapsed().as_secs_f64();
    println!(
        "{frames} frames ({keys} key), first after {} ms, then {:.1} fps at {:.1} Mbit/s; saved {out_path}",
        (first - started).as_millis(),
        (frames - 1) as f64 / secs,
        bytes as f64 * 8.0 / secs / 1e6
    );
    Ok(())
}
