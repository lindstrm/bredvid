//! Runs ffmpeg as the capture + encode pipeline and reads its FLV output.

use std::ffi::OsString;
use std::process::{Child, ChildStdout, Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Source {
    /// ffmpeg's `testsrc2` pattern; works anywhere, no capture involved.
    Test { width: u32, height: u32 },
    /// A Windows display via Desktop Duplication (`ddagrab`).
    Desktop {
        adapter: u32,
        output: u32,
        width: u32,
        height: u32,
    },
    /// The session's monitor of Bredvid's display driver (every session
    /// without `--output` or `--test`); only the native pipeline reads it, so
    /// [`Ffmpeg::spawn`] refuses it.
    Driver { width: u32, height: u32 },
}

impl Source {
    pub fn size(&self) -> (u32, u32) {
        match *self {
            Source::Test { width, height }
            | Source::Desktop { width, height, .. }
            | Source::Driver { width, height } => (width, height),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Encoder {
    Nvenc,
    X264,
}

impl Encoder {
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "nvenc" => Some(Encoder::Nvenc),
            "x264" => Some(Encoder::X264),
            _ => None,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Encoder::Nvenc => "nvenc",
            Encoder::X264 => "x264",
        }
    }
}

pub struct Settings {
    pub ffmpeg: OsString,
    pub fps: u32,
    pub bitrate_kbps: u32,
}

pub fn args(source: Source, encoder: Encoder, s: &Settings) -> Vec<String> {
    let mut a: Vec<String> = ["-hide_banner", "-loglevel", "error", "-nostats"]
        .map(String::from)
        .to_vec();
    let mut push = |items: &[&str]| a.extend(items.iter().map(|s| s.to_string()));
    let fps = s.fps;
    match source {
        Source::Test { width, height } => {
            push(&[
                "-re",
                "-f",
                "lavfi",
                "-i",
                &format!("testsrc2=size={width}x{height}:rate={fps}"),
            ]);
            push(&["-vf", "format=yuv420p"]);
        }
        Source::Desktop {
            adapter, output, ..
        } => {
            // ddagrab captures on the GPU and hands D3D11 frames to NVENC directly.
            // x264 needs them downloaded and converted to 4:2:0 (phones reject 4:4:4).
            let mut graph = format!("ddagrab=output_idx={output}:framerate={fps}");
            if encoder == Encoder::X264 {
                graph.push_str(",hwdownload,format=bgra,format=yuv420p");
            }
            push(&[
                "-init_hw_device",
                &format!("d3d11va=dx:{adapter}"),
                "-filter_hw_device",
                "dx",
            ]);
            push(&["-filter_complex", &graph]);
        }
        // Never run: `Ffmpeg::spawn` refuses it.
        Source::Driver { .. } => {}
    }
    match encoder {
        Encoder::Nvenc => push(&[
            "-c:v",
            "h264_nvenc",
            "-preset",
            "p1",
            "-tune",
            "ull",
            "-zerolatency",
            "1",
            "-delay",
            "0",
            "-rc",
            "cbr",
        ]),
        Encoder::X264 => push(&[
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-tune",
            "zerolatency",
        ]),
    }
    push(&[
        "-b:v",
        &format!("{}k", s.bitrate_kbps),
        "-bf",
        "0",
        "-g",
        &(fps * 2).to_string(),
        "-flush_packets",
        "1",
        "-f",
        "flv",
        "pipe:1",
    ]);
    a
}

/// A running ffmpeg; killed when dropped.
pub struct Ffmpeg {
    child: Child,
}

impl Ffmpeg {
    pub fn spawn(
        source: Source,
        encoder: Encoder,
        s: &Settings,
    ) -> std::io::Result<(Self, ChildStdout)> {
        if let Source::Driver { .. } = source {
            return Err(std::io::Error::other(
                "ffmpeg can't read Bredvid's display driver; use the native encoder",
            ));
        }
        let mut child = Command::new(&s.ffmpeg)
            .args(args(source, encoder, s))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let stdout = child.stdout.take().expect("stdout is piped");
        Ok((Self { child }, stdout))
    }
}

impl Drop for Ffmpeg {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings() -> Settings {
        Settings {
            ffmpeg: "ffmpeg".into(),
            fps: 60,
            bitrate_kbps: 20_000,
        }
    }

    #[test]
    fn desktop_nvenc_stays_on_gpu() {
        let a = args(
            Source::Desktop {
                adapter: 1,
                output: 2,
                width: 0,
                height: 0,
            },
            Encoder::Nvenc,
            &settings(),
        );
        let line = a.join(" ");
        assert!(line.contains("-init_hw_device d3d11va=dx:1 -filter_hw_device dx"));
        assert!(line.contains("-filter_complex ddagrab=output_idx=2:framerate=60 -c:v h264_nvenc"));
        assert!(line.ends_with("-b:v 20000k -bf 0 -g 120 -flush_packets 1 -f flv pipe:1"));
    }

    #[test]
    fn desktop_x264_downloads_to_420() {
        let a = args(
            Source::Desktop {
                adapter: 0,
                output: 0,
                width: 0,
                height: 0,
            },
            Encoder::X264,
            &settings(),
        );
        assert!(a.contains(
            &"ddagrab=output_idx=0:framerate=60,hwdownload,format=bgra,format=yuv420p".to_string()
        ));
    }
}
