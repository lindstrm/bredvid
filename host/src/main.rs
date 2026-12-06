use bredvid_host::server::{self, Capture, Config, Event, Pipeline};
use bredvid_host::{display, vdd};
use std::process::exit;
use std::sync::Arc;
use std::time::Duration;

const USAGE: &str = "\
Usage: bredvid-host [options]

  --port N         TCP port to listen on (default 7373)
  --test           stream a test pattern instead of the desktop
  --list           list displays and exit (Windows)
  --output A:O     capture adapter A, output O, one device at a time (default:
                   each device gets its own VDD display, up to 4 at once)
  --encoder NAME   native, nvenc or x264 (default: native for a display, nvenc
                   then x264 for --test); nvenc and x264 run through ffmpeg
  --fps N          capture rate (default: the client's refresh rate)
  --bitrate KBPS   video bitrate (default 20000)
  --ffmpeg PATH    ffmpeg executable for nvenc/x264 (default: ffmpeg on PATH)
  --keep-resolution
                   leave the virtual display's resolution alone (by default it
                   is switched to the device's, adding the mode to the Virtual
                   Display Driver's settings when needed)
  --capture NAME   duplication (default: a VDD display through Desktop
                   Duplication) or idd (spike: each device gets a display of
                   Bredvid's own display driver, read from the driver itself)
";

struct Args {
    list: bool,
    server: Config,
}

fn parse_args() -> Result<Args, String> {
    let mut list = false;
    let mut a = Config {
        console: true,
        ..Config::default()
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        let mut value = || it.next().ok_or(format!("{flag} needs a value"));
        let bad = |what: &str| format!("bad value for {what}");
        match flag.as_str() {
            "--port" => a.port = value()?.parse().map_err(|_| bad("--port"))?,
            "--test" => a.test = true,
            "--list" => list = true,
            "--output" => {
                let v = value()?;
                let (ad, out) = v.split_once(':').ok_or(bad("--output"))?;
                a.output = Some((
                    ad.parse().map_err(|_| bad("--output"))?,
                    out.parse().map_err(|_| bad("--output"))?,
                ));
            }
            "--encoder" => {
                a.encoders = Some(vec![Pipeline::parse(&value()?).ok_or(bad("--encoder"))?])
            }
            "--fps" => a.fps = Some(value()?.parse().map_err(|_| bad("--fps"))?),
            "--bitrate" => a.bitrate_kbps = value()?.parse().map_err(|_| bad("--bitrate"))?,
            "--ffmpeg" => a.ffmpeg = value()?.into(),
            "--keep-resolution" => a.match_resolution = false,
            "--capture" => a.capture = Capture::parse(&value()?).ok_or(bad("--capture"))?,
            "-h" | "--help" => {
                print!("{USAGE}");
                exit(0);
            }
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    if a.capture == Capture::Idd {
        if a.test || a.output.is_some() {
            return Err(
                "--capture idd makes its own display; leave out --test and --output".into(),
            );
        }
        if a.encoders
            .as_ref()
            .is_some_and(|e| e != &[Pipeline::Native])
        {
            return Err("--capture idd needs the native encoder".into());
        }
    }
    Ok(Args { list, server: a })
}

fn main() {
    // The elevated helper the host starts to change VDD's settings
    // (`--vdd-add-mode WxH@HZ`, `--vdd-set-count N`); handled before anything else.
    if let Some(code) = vdd::helper_exit_code() {
        exit(code);
    }
    let args = parse_args().unwrap_or_else(|e| {
        eprintln!("{e}\n\n{USAGE}");
        exit(2);
    });
    if args.list {
        list_outputs();
        return;
    }
    if let Err(e) = server::run(args.server, Arc::new(print_event)) {
        eprintln!("{e}");
        exit(1);
    }
}

fn print_event(event: Event) {
    match event {
        Event::Log(line) => println!("{line}"),
        Event::PairRequest {
            device,
            code,
            expires_in,
        } => println!(
            "{device} wants to pair: enter {code} on it (valid for {})",
            spell(expires_in)
        ),
        Event::Paired { device } => println!("{device} is paired"),
        // For a UI; the console already has the log lines.
        Event::SessionStarted(_)
        | Event::SessionUpdated(_)
        | Event::SessionEnded(_)
        | Event::Stats(_) => {}
    }
}

/// "2 minutes", "87 seconds".
fn spell(d: Duration) -> String {
    let secs = d.as_secs();
    match secs {
        60 => "1 minute".into(),
        s if s >= 60 && s % 60 == 0 => format!("{} minutes", s / 60),
        1 => "1 second".into(),
        s => format!("{s} seconds"),
    }
}

fn list_outputs() {
    match display::outputs() {
        Ok(list) if list.is_empty() => println!("no displays found"),
        Ok(list) => {
            for o in list {
                let tag = if o.is_virtual() { "  [virtual]" } else { "" };
                let primary = if o.primary { "  [primary]" } else { "" };
                let id = if o.monitor_id.is_empty() {
                    "no monitor ID"
                } else {
                    &o.monitor_id
                };
                let name = if o.name.is_empty() {
                    String::new()
                } else {
                    format!("  \"{}\"", o.name)
                };
                println!(
                    "{}:{}  {}x{} at {},{}  {}{name}  {}  {id}{tag}{primary}",
                    o.adapter, o.output, o.width, o.height, o.x, o.y, o.device_name, o.adapter_name
                );
            }
        }
        Err(e) => eprintln!("{e}"),
    }
}
