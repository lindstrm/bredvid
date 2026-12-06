//! One place for the lines the library prints. The console host leaves the
//! default (stdout); the tray app points it at its log file with [`set_sink`],
//! since a windows-subsystem exe has no console to print to.
//!
//! The server's own lines travel as [`crate::server::Event::Log`]; this sink
//! carries the rest (USB watcher, discovery, capture and encoder notes).

use std::sync::{Arc, RwLock};

/// Receives one line at a time, without a trailing newline. Called from many
/// threads; it must be quick and must not call [`say`] itself.
pub type Sink = Arc<dyn Fn(&str) + Send + Sync>;

static SINK: RwLock<Option<Sink>> = RwLock::new(None);

/// Sends every later line to `sink` instead of stdout.
pub fn set_sink(sink: Sink) {
    *SINK.write().unwrap_or_else(|e| e.into_inner()) = Some(sink);
}

/// Back to printing on stdout.
pub fn reset_sink() {
    *SINK.write().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Logs one line: to the sink if one is set, else to stdout.
pub fn say(line: impl AsRef<str>) {
    let line = line.as_ref();
    let sink = SINK.read().unwrap_or_else(|e| e.into_inner()).clone();
    match sink {
        Some(sink) => sink(line),
        None => println!("{line}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn lines_go_to_the_sink_once_set() {
        let got = Arc::new(Mutex::new(Vec::<String>::new()));
        let into = got.clone();
        set_sink(Arc::new(move |l| into.lock().unwrap().push(l.to_string())));
        say("USB: adb not found");
        say(format!("  encoder: {}", "NVIDIA H.264 Encoder MFT"));
        reset_sink();
        assert_eq!(
            *got.lock().unwrap(),
            ["USB: adb not found", "  encoder: NVIDIA H.264 Encoder MFT"]
        );
    }
}
