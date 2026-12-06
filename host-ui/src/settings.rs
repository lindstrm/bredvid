//! settings.json, next to pairing.json (`%APPDATA%\Bredvid` on Windows).

use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const DEFAULT_BITRATE_KBPS: u32 = 20_000;
pub const MIN_BITRATE_KBPS: u32 = 1_000;
pub const MAX_BITRATE_KBPS: u32 = 100_000;
pub const MAX_FPS: u32 = 240;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Video bitrate for the next session.
    pub bitrate_kbps: u32,
    /// Capture rate for the next session; 0 = match the device's refresh rate.
    pub fps: u32,
    /// Open Bredvid on a tablet plugged in over USB (runs adb).
    pub connect_on_usb: bool,
    /// Start (hidden, in the tray) when signing in to Windows.
    pub start_with_windows: bool,
    /// Switch the virtual display to the device's resolution when it
    /// connects (adding the mode to the driver's settings if needed).
    pub match_resolution: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            bitrate_kbps: DEFAULT_BITRATE_KBPS,
            fps: 0,
            connect_on_usb: true,
            start_with_windows: false,
            match_resolution: true,
        }
    }
}

impl Settings {
    /// Clamps the numbers into what the host accepts.
    pub fn sanitized(mut self) -> Self {
        self.bitrate_kbps = self.bitrate_kbps.clamp(MIN_BITRATE_KBPS, MAX_BITRATE_KBPS);
        self.fps = self.fps.min(MAX_FPS);
        self
    }
}

/// `settings.json` in the folder that holds pairing.json.
pub fn default_path() -> Option<PathBuf> {
    Some(
        bredvid_host::pairing::default_path()?
            .parent()?
            .join("settings.json"),
    )
}

/// Reads the settings; a missing file gives the defaults. A damaged file
/// also gives the defaults, plus the reason (it's replaced on the next save).
pub fn load(path: &Path) -> (Settings, Option<String>) {
    match fs::read(path) {
        Ok(bytes) => match serde_json::from_slice::<Settings>(&bytes) {
            Ok(s) => (s.sanitized(), None),
            Err(e) => (
                Settings::default(),
                Some(format!(
                    "{} is damaged ({e}); using the default settings",
                    path.display()
                )),
            ),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => (Settings::default(), None),
        Err(e) => (
            Settings::default(),
            Some(format!("can't read {}: {e}", path.display())),
        ),
    }
}

/// Writes atomically: a temp file in the same folder, then a rename.
pub fn save(path: &Path, settings: &Settings) -> Result<(), String> {
    let dir = path.parent().ok_or("settings path has no folder")?;
    fs::create_dir_all(dir).map_err(|e| format!("can't create {}: {e}", dir.display()))?;
    let tmp = dir.join(format!(".settings.json.{}.tmp", std::process::id()));
    let json = serde_json::to_vec_pretty(settings).map_err(|e| e.to_string())?;
    let write = || -> std::io::Result<()> {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(&json)?;
        f.sync_all()?;
        fs::rename(&tmp, path)
    };
    write().map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("can't save {}: {e}", path.display())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bredvid-ui-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("settings.json")
    }

    #[test]
    fn missing_file_gives_the_defaults() {
        let (s, problem) = load(&scratch("missing"));
        assert_eq!(s, Settings::default());
        assert_eq!(
            (
                s.bitrate_kbps,
                s.fps,
                s.connect_on_usb,
                s.start_with_windows,
                s.match_resolution
            ),
            (20_000, 0, true, false, true)
        );
        assert!(problem.is_none());
    }

    #[test]
    fn saves_and_loads_and_fills_in_missing_fields() {
        let path = scratch("roundtrip");
        let s = Settings {
            bitrate_kbps: 35_000,
            fps: 30,
            connect_on_usb: false,
            start_with_windows: true,
            match_resolution: false,
        };
        save(&path, &s).unwrap();
        assert_eq!(load(&path), (s, None));
        // A file from before match_resolution existed turns it on.
        fs::write(
            &path,
            br#"{"bitrate_kbps":35000,"fps":30,"connect_on_usb":false,"start_with_windows":true}"#,
        )
        .unwrap();
        assert_eq!(
            load(&path).0,
            Settings {
                match_resolution: true,
                ..s
            }
        );
        fs::write(&path, br#"{"fps":60}"#).unwrap();
        assert_eq!(
            load(&path).0,
            Settings {
                fps: 60,
                ..Settings::default()
            }
        );
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn damaged_file_gives_the_defaults_and_says_so() {
        let path = scratch("damaged");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"{not json").unwrap();
        let (s, problem) = load(&path);
        assert_eq!(s, Settings::default());
        assert!(problem.unwrap().contains("damaged"));
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn clamps_out_of_range_numbers() {
        let s = Settings {
            bitrate_kbps: 5,
            fps: 1000,
            ..Settings::default()
        }
        .sanitized();
        assert_eq!((s.bitrate_kbps, s.fps), (MIN_BITRATE_KBPS, MAX_FPS));
    }
}
