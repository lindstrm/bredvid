//! bredvid.log: what the console host would have printed, with a time stamp.
//! The previous run's log is kept as bredvid.old.log; a log that grows past
//! [`MAX_BYTES`] is rotated the same way, so the two never exceed ~2 MB.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_BYTES: u64 = 1 << 20;

pub struct LogFile {
    path: PathBuf,
    state: Mutex<Option<(File, u64)>>,
}

impl LogFile {
    /// Starts a fresh log at `path`, keeping the last one as `*.old.log`.
    pub fn open(path: PathBuf) -> Result<Self, String> {
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
        }
        let file = start(&path).map_err(|e| format!("can't write {}: {e}", path.display()))?;
        Ok(Self {
            path,
            state: Mutex::new(Some((file, 0))),
        })
    }

    /// Appends one line. Never fails loudly: a log that can't be written is
    /// dropped rather than taking the app down.
    pub fn write(&self, line: &str) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.as_ref().is_some_and(|(_, size)| *size >= MAX_BYTES) {
            *state = start(&self.path).ok().map(|f| (f, 0));
        }
        if let Some((file, size)) = state.as_mut() {
            let text = format!("{} {line}\n", timestamp(now_unix()));
            if file.write_all(text.as_bytes()).is_ok() {
                *size += text.len() as u64;
            }
        }
    }
}

/// Moves `path` to `*.old.log` and opens a new empty file.
fn start(path: &Path) -> std::io::Result<File> {
    if path.exists() {
        let _ = fs::rename(path, path.with_extension("old.log"));
    }
    OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `2026-12-06 01:02:03Z` (UTC; no time zone database needed).
pub fn timestamp(unix: u64) -> String {
    let (days, secs) = (unix / 86_400, unix % 86_400);
    // Howard Hinnant's civil_from_days.
    let z = days as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}Z",
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamps_are_utc_dates() {
        assert_eq!(timestamp(0), "1970-01-01 00:00:00Z");
        assert_eq!(timestamp(951_782_400), "2000-02-29 00:00:00Z");
        assert_eq!(timestamp(1_796_515_741), "2026-12-06 00:09:01Z");
    }

    #[test]
    fn keeps_the_previous_log_and_rotates_when_big() {
        let dir = std::env::temp_dir().join(format!("bredvid-ui-log-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("bredvid.log");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, "last run\n").unwrap();
        let log = LogFile::open(path.clone()).unwrap();
        assert_eq!(
            fs::read_to_string(dir.join("bredvid.old.log")).unwrap(),
            "last run\n"
        );
        log.write("listening on port 7373");
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.ends_with("Z listening on port 7373\n"), "{text}");
        let big = "x".repeat(4096);
        for _ in 0..(MAX_BYTES / 4096 + 2) {
            log.write(&big);
        }
        assert!(fs::metadata(&path).unwrap().len() < MAX_BYTES);
        assert!(fs::metadata(dir.join("bredvid.old.log")).unwrap().len() >= MAX_BYTES);
        let _ = fs::remove_dir_all(&dir);
    }
}
