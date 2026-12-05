//! Just enough FLV demuxing to read ffmpeg's H.264 output.
//!
//! ffmpeg writes FLV to a pipe because every tag carries its size up front, so a
//! frame can be forwarded the moment it is written. Raw Annex-B would only reveal
//! a frame's end when the next one starts, adding a frame of latency.

use std::io::{self, ErrorKind, Read};

const START_CODE: [u8; 4] = [0, 0, 0, 1];

#[derive(Debug, PartialEq)]
pub enum Packet {
    /// SPS + PPS as Annex-B.
    Config(Vec<u8>),
    /// One access unit as Annex-B.
    Frame {
        pts_ms: u32,
        key: bool,
        data: Vec<u8>,
    },
}

pub struct FlvReader<R> {
    r: R,
    started: bool,
    nal_len_size: usize,
}

impl<R: Read> FlvReader<R> {
    pub fn new(r: R) -> Self {
        Self {
            r,
            started: false,
            nal_len_size: 4,
        }
    }

    /// Next video packet, or `None` at a clean end of stream.
    pub fn next_packet(&mut self) -> io::Result<Option<Packet>> {
        if !self.started {
            let mut head = [0u8; 9];
            if !read_or_eof(&mut self.r, &mut head)? {
                return Ok(None);
            }
            if &head[..3] != b"FLV" {
                return Err(invalid("not an FLV stream"));
            }
            let header_len = u32::from_be_bytes([head[5], head[6], head[7], head[8]]) as usize;
            skip(&mut self.r, header_len.saturating_sub(9) + 4)?; // rest of header + PreviousTagSize0
            self.started = true;
        }
        loop {
            let mut tag = [0u8; 11];
            if !read_or_eof(&mut self.r, &mut tag)? {
                return Ok(None);
            }
            let size = u32::from_be_bytes([0, tag[1], tag[2], tag[3]]) as usize;
            let ts = u32::from_be_bytes([tag[7], tag[4], tag[5], tag[6]]);
            let mut body = vec![0u8; size];
            self.r.read_exact(&mut body)?;
            skip(&mut self.r, 4)?; // PreviousTagSize
            if tag[0] & 0x1f != 9 {
                continue; // script data (onMetaData) or audio
            }
            if let Some(p) = self.video(ts, &body)? {
                return Ok(Some(p));
            }
        }
    }

    fn video(&mut self, ts: u32, body: &[u8]) -> io::Result<Option<Packet>> {
        if body.len() < 5 {
            return Err(invalid("short video tag"));
        }
        if body[0] & 0x80 != 0 {
            return Err(invalid("enhanced FLV video tags are not supported"));
        }
        if body[0] & 0x0f != 7 {
            return Err(invalid("FLV video is not H.264"));
        }
        let key = body[0] >> 4 == 1;
        let cts = i32::from_be_bytes([body[2], body[3], body[4], 0]) >> 8; // signed 24-bit
        let data = &body[5..];
        match body[1] {
            0 => {
                let (config, len_size) = parse_avc_config(data)?;
                self.nal_len_size = len_size;
                Ok(Some(Packet::Config(config)))
            }
            1 => Ok(Some(Packet::Frame {
                pts_ms: ts.wrapping_add_signed(cts),
                key,
                data: to_annexb(data, self.nal_len_size)?,
            })),
            _ => Ok(None), // end of sequence
        }
    }
}

/// AVCDecoderConfigurationRecord -> (Annex-B SPS + PPS, NAL length size).
fn parse_avc_config(rec: &[u8]) -> io::Result<(Vec<u8>, usize)> {
    let mut c = Cursor(rec);
    let head = c.take(5)?;
    let len_size = (head[4] & 0x03) as usize + 1;
    let mut out = Vec::new();
    let sps_count = c.take(1)?[0] & 0x1f;
    for _ in 0..sps_count {
        c.nal_into(&mut out)?;
    }
    let pps_count = c.take(1)?[0];
    for _ in 0..pps_count {
        c.nal_into(&mut out)?;
    }
    Ok((out, len_size))
}

/// Length-prefixed NAL units -> Annex-B.
fn to_annexb(mut data: &[u8], len_size: usize) -> io::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(data.len() + 16);
    while !data.is_empty() {
        if data.len() < len_size {
            return Err(invalid("truncated NAL length"));
        }
        let len = data[..len_size]
            .iter()
            .fold(0usize, |n, &b| (n << 8) | b as usize);
        let nal = data
            .get(len_size..len_size + len)
            .ok_or_else(|| invalid("truncated NAL unit"))?;
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(nal);
        data = &data[len_size + len..];
    }
    Ok(out)
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        if self.0.len() < n {
            return Err(invalid("truncated AVC config"));
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }

    /// Reads a u16-length-prefixed NAL unit and appends it as Annex-B.
    fn nal_into(&mut self, out: &mut Vec<u8>) -> io::Result<()> {
        let len = self.take(2)?;
        let nal = self.take(u16::from_be_bytes([len[0], len[1]]) as usize)?;
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(nal);
        Ok(())
    }
}

/// `read_exact` that returns `false` on EOF before the first byte.
fn read_or_eof(r: &mut impl Read, buf: &mut [u8]) -> io::Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match r.read(&mut buf[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(n) => filled += n,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

fn skip(r: &mut impl Read, n: usize) -> io::Result<()> {
    let copied = io::copy(&mut r.take(n as u64), &mut io::sink())?;
    if copied as usize != n {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    Ok(())
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(ErrorKind::InvalidData, msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(kind: u8, ts: u32, body: &[u8]) -> Vec<u8> {
        let mut t = vec![kind];
        t.extend_from_slice(&(body.len() as u32).to_be_bytes()[1..]);
        t.extend_from_slice(&ts.to_be_bytes()[1..]);
        t.push((ts >> 24) as u8);
        t.extend_from_slice(&[0, 0, 0]);
        t.extend_from_slice(body);
        t.extend_from_slice(&(11 + body.len() as u32).to_be_bytes());
        t
    }

    fn stream() -> Vec<u8> {
        let mut s = b"FLV\x01\x01\x00\x00\x00\x09\x00\x00\x00\x00".to_vec();
        s.extend(tag(18, 0, b"\x02metadata"));
        // Sequence header: 4-byte NAL lengths, one SPS, one PPS.
        let mut seq = vec![
            0x17, 0, 0, 0, 0, 1, 0x42, 0xc0, 0x1e, 0xff, 0xe1, 0, 3, 0x67, 0xaa, 0xbb,
        ];
        seq.extend_from_slice(&[1, 0, 2, 0x68, 0xcc]);
        s.extend(tag(9, 0, &seq));
        // Keyframe with two NAL units.
        let mut key = vec![0x17, 1, 0, 0, 0];
        key.extend_from_slice(&[0, 0, 0, 2, 0x06, 0x01, 0, 0, 0, 3, 0x65, 0x88, 0x99]);
        s.extend(tag(9, 0, &key));
        // Inter frame at 33 ms.
        s.extend(tag(9, 33, &[0x27, 1, 0, 0, 0, 0, 0, 0, 2, 0x41, 0x9a]));
        s
    }

    #[test]
    fn demuxes_config_and_frames() {
        let data = stream();
        let mut flv = FlvReader::new(data.as_slice());
        assert_eq!(
            flv.next_packet().unwrap(),
            Some(Packet::Config(vec![
                0, 0, 0, 1, 0x67, 0xaa, 0xbb, 0, 0, 0, 1, 0x68, 0xcc
            ]))
        );
        assert_eq!(
            flv.next_packet().unwrap(),
            Some(Packet::Frame {
                pts_ms: 0,
                key: true,
                data: vec![0, 0, 0, 1, 0x06, 0x01, 0, 0, 0, 1, 0x65, 0x88, 0x99],
            })
        );
        assert_eq!(
            flv.next_packet().unwrap(),
            Some(Packet::Frame {
                pts_ms: 33,
                key: false,
                data: vec![0, 0, 0, 1, 0x41, 0x9a]
            })
        );
        assert_eq!(flv.next_packet().unwrap(), None);
    }

    #[test]
    fn truncated_stream_is_an_error() {
        let data = stream();
        let mut flv = FlvReader::new(&data[..data.len() - 6]);
        let mut last = flv.next_packet();
        while let Ok(Some(_)) = last {
            last = flv.next_packet();
        }
        assert!(last.is_err());
    }

    #[test]
    fn rejects_non_flv() {
        let mut flv = FlvReader::new(&b"MP4 not flv"[..]);
        assert!(flv.next_packet().is_err());
    }
}
