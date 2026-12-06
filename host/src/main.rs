use bredvid_host::display;
use bredvid_host::server::{self, Config, Event, Pipeline};
use std::process::exit;
use std::sync::Arc;
use std::time::Duration;

const USAGE: &str = "\
Usage: bredvid-host [options]

Each device gets a display of its own from Bredvid's display driver, made at
the device's resolution when it connects and removed when it leaves (up to 4
at once).

  --port N         TCP port to listen on (default 7373)
  --test           stream a test pattern instead of the desktop
  --list           list displays and exit (Windows)
  --output A:O     stream an existing display instead (adapter A, output O,
                   see --list) through Desktop Duplication, one device at a time
  --encoder NAME   native, nvenc or x264 (default: native for a display, nvenc
                   then x264 for --test); nvenc and x264 run through ffmpeg and
                   need --output or --test
  --fps N          capture rate (default: the client's refresh rate)
  --bitrate KBPS   video bitrate (default 20000)
  --ffmpeg PATH    ffmpeg executable for nvenc/x264 (default: ffmpeg on PATH)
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
            "-h" | "--help" => {
                print!("{USAGE}");
                exit(0);
            }
            _ => return Err(format!("unknown option {flag}")),
        }
    }
    let driver = !a.test && a.output.is_none();
    if driver
        && a.encoders
            .as_ref()
            .is_some_and(|e| e != &[Pipeline::Native])
    {
        return Err(
            "the display driver's frames go to the native encoder; nvenc and x264 need --output or --test"
                .into(),
        );
    }
    Ok(Args { list, server: a })
}

fn main() {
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
                let tag = if o.is_bredvid() { "  [bredvid]" } else { "" };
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
