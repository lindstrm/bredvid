//! Wire protocol shared with the Android client.
//!
//! Every message is `[kind: u8][len: u32 BE][payload]`. One TCP connection per
//! session: the client sends `HELLO`, the host answers `STREAM_START`, then
//! `CODEC_CONFIG` and a stream of `FRAME`s until either side hangs up.

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

pub const PROTO_VERSION: u32 = 1;
pub const DEFAULT_PORT: u16 = 7373;
pub const MAX_MESSAGE: usize = 32 << 20;

/// client -> host, JSON [`Hello`]
pub const HELLO: u8 = 1;
/// host -> client, JSON [`StreamStart`]
pub const STREAM_START: u8 = 2;
/// host -> client, Annex-B SPS + PPS
pub const CODEC_CONFIG: u8 = 3;
/// host -> client, `[pts_us: u64 BE][flags: u8][Annex-B access unit]`
pub const FRAME: u8 = 4;
/// host -> client, UTF-8 text; the host closes the connection after it
pub const ERROR: u8 = 5;

pub const FLAG_KEY: u8 = 1;

#[derive(Debug, Serialize, Deserialize)]
pub struct Hello {
    pub proto: u32,
    pub name: String,
    /// Client screen size in pixels, in the orientation it will be shown.
    pub width: u32,
    pub height: u32,
    #[serde(default = "default_fps")]
    pub fps: u32,
}

fn default_fps() -> u32 {
    60
}

#[derive(Debug, Serialize, Deserialize)]
pub struct StreamStart {
    pub codec: String,
    pub width: u32,
    pub height: u32,
}

pub fn write_msg(w: &mut impl Write, kind: u8, payload: &[u8]) -> io::Result<()> {
    write_head(w, kind, payload.len())?;
    w.write_all(payload)
}

pub fn write_frame(w: &mut impl Write, pts_us: u64, key: bool, data: &[u8]) -> io::Result<()> {
    write_head(w, FRAME, 9 + data.len())?;
    w.write_all(&pts_us.to_be_bytes())?;
    w.write_all(&[if key { FLAG_KEY } else { 0 }])?;
    w.write_all(data)
}

fn write_head(w: &mut impl Write, kind: u8, len: usize) -> io::Result<()> {
    let len = u32::try_from(len).map_err(|_| io::Error::other("message too large"))?;
    let mut head = [0u8; 5];
    head[0] = kind;
    head[1..].copy_from_slice(&len.to_be_bytes());
    w.write_all(&head)
}

pub fn read_msg(r: &mut impl Read) -> io::Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head)?;
    let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if len > MAX_MESSAGE {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("message of {len} bytes"),
        ));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok((head[0], payload))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_round_trip() {
        let mut buf = Vec::new();
        write_frame(&mut buf, 16_000, true, &[0, 0, 0, 1, 0x65]).unwrap();
        let (kind, payload) = read_msg(&mut buf.as_slice()).unwrap();
        assert_eq!(kind, FRAME);
        assert_eq!(&payload[..8], &16_000u64.to_be_bytes());
        assert_eq!(payload[8], FLAG_KEY);
        assert_eq!(&payload[9..], &[0, 0, 0, 1, 0x65]);
    }

    #[test]
    fn rejects_huge_messages() {
        let mut buf = vec![FRAME];
        buf.extend_from_slice(&u32::MAX.to_be_bytes());
        assert!(read_msg(&mut buf.as_slice()).is_err());
    }
}
