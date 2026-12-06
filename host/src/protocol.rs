//! Wire protocol shared with the Android client.
//!
//! Every message is `[kind: u8][len: u32 BE][payload]`. One TCP connection per
//! session: the host sends `CHALLENGE`, the client answers `HELLO`, and the
//! host either refuses (`PAIR_REQUIRED` or `ERROR`, then closes) or accepts:
//! `PAIRED` if it issued the client a new secret, then `STREAM_START`,
//! `CODEC_CONFIG` and a stream of `FRAME`s until either side hangs up. When
//! the PC ends the stream on purpose it sends `CLOSE` first, so the app
//! doesn't try to reconnect.
//!
//! Binary values inside JSON payloads (nonce, secret, auth) are lowercase hex.
//! Pairing rules and the auth formula: [`crate::pairing`] and plan/pairing.md.

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

pub const PROTO_VERSION: u32 = 2;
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
/// host -> client, JSON [`Challenge`]; the first message on every connection
pub const CHALLENGE: u8 = 6;
/// host -> client, JSON [`Paired`]: a new secret for this host; store it
pub const PAIRED: u8 = 7;
/// host -> client, JSON [`PairRequired`]; the host closes the connection after it
pub const PAIR_REQUIRED: u8 = 8;
/// host -> client, JSON [`Close`]: the PC ended the stream on purpose (the
/// user pressed Disconnect or forgot the device); the host closes after it
/// and the app must not reconnect by itself.
pub const CLOSE: u8 = 9;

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
    /// Random per-install ID the app makes on first run. Missing in v1 hellos.
    #[serde(default)]
    pub device_id: String,
    /// Hex HMAC-SHA256 over the challenge, keyed by the secret this host
    /// gave the device; see [`crate::pairing::auth_tag`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth: Option<String>,
    /// The 6-digit code shown on the PC, when the user typed one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pair_code: Option<String>,
    /// The screen's physical size in millimetres, in the same orientation as
    /// `width` and `height`; 0 from apps that don't say. The PC window draws
    /// the device to scale with it.
    #[serde(default)]
    pub width_mm: u32,
    #[serde(default)]
    pub height_mm: u32,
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

#[derive(Debug, Serialize, Deserialize)]
pub struct Challenge {
    /// Stable ID of this host (hex, 16 bytes); the app keys its secrets by it.
    pub host_id: String,
    pub host_name: String,
    /// 16 fresh random bytes, hex.
    pub nonce: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Paired {
    /// 32 random bytes, hex.
    pub secret: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct PairRequired {
    /// `unpaired`, `wrong_code`, `expired`, `busy` or `locked`.
    pub reason: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Close {
    /// [`CLOSE_DISCONNECTED`] or [`CLOSE_FORGOTTEN`].
    pub reason: String,
}

pub const CLOSE_DISCONNECTED: &str = "disconnected";
pub const CLOSE_FORGOTTEN: &str = "forgotten";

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
    read_msg_limit(r, MAX_MESSAGE)
}

/// Like [`read_msg`], but refuses payloads over `max` bytes before allocating.
pub fn read_msg_limit(r: &mut impl Read, max: usize) -> io::Result<(u8, Vec<u8>)> {
    let mut head = [0u8; 5];
    r.read_exact(&mut head)?;
    let len = u32::from_be_bytes([head[1], head[2], head[3], head[4]]) as usize;
    if len > max {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("message of {len} bytes"),
        ));
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload)?;
    Ok((head[0], payload))
}

/// Lowercase hex, the encoding of every binary value in the JSON messages.
pub fn to_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push(DIGITS[usize::from(b >> 4)] as char);
        s.push(DIGITS[usize::from(b & 15)] as char);
    }
    s
}

/// Parses hex (either case); `None` if it isn't an even number of hex digits.
pub fn from_hex(s: &str) -> Option<Vec<u8>> {
    let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    let s = s.as_bytes();
    if !s.len().is_multiple_of(2) {
        return None;
    }
    s.chunks(2)
        .map(|pair| Some(digit(pair[0])? << 4 | digit(pair[1])?))
        .collect()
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
        let mut buf = vec![HELLO];
        buf.extend_from_slice(&65u32.to_be_bytes());
        buf.extend_from_slice(&[b' '; 65]);
        assert!(read_msg_limit(&mut buf.as_slice(), 64).is_err());
    }

    #[test]
    fn hex_round_trip() {
        assert_eq!(to_hex(&[0x00, 0x0f, 0xa5, 0xff]), "000fa5ff");
        assert_eq!(from_hex("000FA5ff"), Some(vec![0x00, 0x0f, 0xa5, 0xff]));
        assert_eq!(from_hex(""), Some(vec![]));
        assert_eq!(from_hex("abc"), None);
        assert_eq!(from_hex("zz"), None);
        assert_eq!(from_hex("+1"), None);
    }

    #[test]
    fn v1_hello_still_parses_so_it_can_be_refused() {
        let hello: Hello =
            serde_json::from_str(r#"{"proto":1,"name":"Tab","width":2560,"height":1600}"#).unwrap();
        assert_eq!(hello.proto, 1);
        assert!(hello.device_id.is_empty() && hello.auth.is_none() && hello.pair_code.is_none());
        assert_eq!((hello.width_mm, hello.height_mm), (0, 0));
        let json = serde_json::to_string(&Hello {
            proto: PROTO_VERSION,
            name: "probe".into(),
            width: 1,
            height: 1,
            fps: 60,
            device_id: "d".into(),
            auth: None,
            pair_code: None,
            width_mm: 0,
            height_mm: 0,
        })
        .unwrap();
        assert!(
            !json.contains("auth") && !json.contains("pair_code"),
            "{json}"
        );
    }

    #[test]
    fn hello_carries_the_screens_size_in_millimetres() {
        let hello: Hello = serde_json::from_str(
            r#"{"proto":2,"name":"Tab","width":2560,"height":1600,"width_mm":227,"height_mm":142}"#,
        )
        .unwrap();
        assert_eq!((hello.width_mm, hello.height_mm), (227, 142));
    }
}
