//! Which virtual display each device gets when several stream at once.
//!
//! Every device streams its own Virtual Display Driver (VDD) display, so the
//! desktop extends onto each of them. A device gets the display it had last
//! time when that one is free ([`Sticky`]): Windows remembers where every
//! display sits, so the tablet comes back where the user put it. Otherwise
//! it gets the first free one, in monitor-ID order. With none free the host
//! asks the driver for one more ([`crate::vdd::grow`]); if that fails, the
//! newcomer is refused, like a fifth device. (Taking over a running session
//! instead would churn: that device reconnects and takes over the next.)
//!
//! [`plan`] makes the decision over a [`Screens`] seam (tests drive it with
//! fake displays and a fake reload); `server.rs` carries it out.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

/// Devices that may stream at the same time.
pub const MAX_SESSIONS: usize = 4;
/// The sticky assignments, next to pairing.json.
pub const FILE_NAME: &str = "displays.json";

/// The VDD displays as [`plan`] needs them (and a fake in the tests).
pub trait Screens {
    /// The VDD displays now: their `display::Output::id`s, any order.
    fn list(&mut self) -> Result<Vec<String>, String>;
    /// Asks the driver for `want` displays and waits for them.
    fn grow(&mut self, want: usize) -> crate::vdd::Grown;
}

#[derive(Debug, Clone, PartialEq)]
pub enum Plan {
    /// Stream this display (it's free).
    Use(String),
    /// Refuse the connection with this text: no display is free and none
    /// could be added, a UAC prompt is up, or Windows couldn't list the
    /// displays.
    Refuse(String),
    /// There is no VDD display at all.
    NoDriver,
}

/// The display a device should get: its `sticky` one if that exists and is
/// free, else the first free one in ID order (VDD's monitor IDs end in a
/// zero-padded number, so that's the order the driver made them in).
/// `held` are the displays other sessions stream.
pub fn first_free(screens: &[String], held: &[String], sticky: Option<&str>) -> Option<String> {
    let free = |id: &str| !held.iter().any(|h| h == id);
    if let Some(s) = sticky
        && screens.iter().any(|x| x == s)
        && free(s)
    {
        return Some(s.to_string());
    }
    let mut ids: Vec<&String> = screens.iter().filter(|s| free(s)).collect();
    ids.sort();
    ids.first().map(|s| s.to_string())
}

/// Picks the display for a new session (see the module docs). `held` are
/// the displays the other running sessions stream.
pub fn plan(screens: &mut impl Screens, held: &[String], sticky: Option<&str>) -> Plan {
    let list = match screens.list() {
        Ok(l) => l,
        Err(e) => return Plan::Refuse(e),
    };
    if list.is_empty() {
        return Plan::NoDriver;
    }
    if let Some(id) = first_free(&list, held, sticky) {
        return Plan::Use(id);
    }
    let why = if list.len() >= MAX_SESSIONS {
        format!("there are {} virtual displays already", list.len())
    } else {
        match screens.grow(list.len() + 1) {
            crate::vdd::Grown::Added => match screens.list() {
                Ok(now) => match first_free(&now, held, sticky) {
                    Some(id) => return Plan::Use(id),
                    None => "the driver added no display".to_string(),
                },
                Err(e) => return Plan::Refuse(e),
            },
            crate::vdd::Grown::Refuse(msg) => return Plan::Refuse(msg),
            crate::vdd::Grown::Failed(why) => why,
        }
    };
    Plan::Refuse(format!(
        "no virtual display is free ({why}); disconnect a device or add one in Virtual Driver Control"
    ))
}

/// Remembers which display each device had (`device_id` → display ID) in
/// displays.json, so it gets the same one next time. Best effort: a file
/// that can't be read or written only loses the memory.
pub struct Sticky {
    path: Option<PathBuf>,
    map: Mutex<BTreeMap<String, String>>,
}

#[derive(Default, Serialize, Deserialize)]
struct StickyFile {
    #[serde(default)]
    displays: BTreeMap<String, String>,
}

impl Sticky {
    /// Reads `path` (missing or damaged: start empty). None keeps it in memory.
    pub fn open(path: Option<PathBuf>) -> Self {
        let map = path
            .as_ref()
            .and_then(|p| fs::read(p).ok())
            .and_then(|b| serde_json::from_slice::<StickyFile>(&b).ok())
            .unwrap_or_default()
            .displays;
        Self {
            path,
            map: Mutex::new(map),
        }
    }

    fn lock(&self) -> MutexGuard<'_, BTreeMap<String, String>> {
        self.map.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn get(&self, device_id: &str) -> Option<String> {
        self.lock().get(device_id).cloned()
    }

    pub fn set(&self, device_id: &str, display: &str) {
        let mut map = self.lock();
        if map.get(device_id).map(String::as_str) != Some(display) {
            map.insert(device_id.to_string(), display.to_string());
            self.save(&map);
        }
    }

    /// For a forgotten device.
    pub fn forget(&self, device_id: &str) {
        let mut map = self.lock();
        if map.remove(device_id).is_some() {
            self.save(&map);
        }
    }

    fn save(&self, map: &BTreeMap<String, String>) {
        let Some(path) = &self.path else { return };
        let file = StickyFile {
            displays: map.clone(),
        };
        let write = || -> io::Result<()> {
            if let Some(dir) = path.parent() {
                fs::create_dir_all(dir)?;
            }
            let tmp = path.with_extension("json.tmp");
            let mut f = fs::File::create(&tmp)?;
            f.write_all(&serde_json::to_vec_pretty(&file).map_err(io::Error::other)?)?;
            f.sync_all()?;
            drop(f);
            fs::rename(&tmp, path)
        };
        if let Err(e) = write() {
            crate::log::say(format!("can't save {}: {e}", path.display()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vdd::Grown;

    fn id(n: usize) -> String {
        format!(r"MONITOR\MTT1337\{{4d36e96e-e325-11ce-bfc1-08002be10318}}\{n:04}")
    }

    /// A driver with `n` displays; `grow` adds them (or doesn't).
    struct Fake {
        n: usize,
        grows: bool,
        grow_answer: Option<Grown>,
        calls: Vec<String>,
    }

    impl Fake {
        fn new(n: usize) -> Self {
            Self {
                n,
                grows: true,
                grow_answer: None,
                calls: Vec::new(),
            }
        }
    }

    impl Screens for Fake {
        fn list(&mut self) -> Result<Vec<String>, String> {
            // Not in ID order, as DXGI may list them.
            Ok((1..=self.n).rev().map(id).collect())
        }

        fn grow(&mut self, want: usize) -> Grown {
            self.calls.push(format!("grow {want}"));
            if let Some(answer) = self.grow_answer.clone() {
                return answer;
            }
            if self.grows {
                self.n = want;
                Grown::Added
            } else {
                Grown::Failed("the driver didn't add a display within 5 s of the reload".into())
            }
        }
    }

    #[test]
    fn the_first_device_gets_the_first_display() {
        let mut fake = Fake::new(1);
        assert_eq!(plan(&mut fake, &[], None), Plan::Use(id(1)));
        assert!(fake.calls.is_empty());
        let mut none = Fake::new(0);
        assert_eq!(plan(&mut none, &[], None), Plan::NoDriver);
    }

    #[test]
    fn a_second_device_gets_a_free_display_or_a_new_one() {
        // Two displays, one in use: the free one, no reload.
        let mut fake = Fake::new(2);
        let tab = [id(1)];
        assert_eq!(plan(&mut fake, &tab, None), Plan::Use(id(2)));
        assert!(fake.calls.is_empty());
        // One display, in use: the driver is asked for a second.
        let mut fake = Fake::new(1);
        assert_eq!(plan(&mut fake, &tab, None), Plan::Use(id(2)));
        assert_eq!(fake.calls, ["grow 2"]);
    }

    #[test]
    fn devices_get_their_own_display_back() {
        let mut fake = Fake::new(3);
        // The Pixel had display 3 last time; 1 and 2 are free but it gets 3.
        assert_eq!(plan(&mut fake, &[], Some(&id(3))), Plan::Use(id(3)));
        // Its display is busy: the first free one in ID order.
        let busy = [id(3)];
        assert_eq!(plan(&mut fake, &busy, Some(&id(3))), Plan::Use(id(1)));
        // Its display is gone (the count went down by hand): the first free one.
        assert_eq!(plan(&mut fake, &[], Some(&id(7))), Plan::Use(id(1)));
        assert_eq!(first_free(&[], &[], Some(&id(1))), None);
    }

    #[test]
    fn a_failed_reload_refuses_the_newcomer() {
        let mut fake = Fake::new(2);
        fake.grows = false;
        let both = [id(2), id(1)];
        match plan(&mut fake, &both, None) {
            Plan::Refuse(msg) => {
                assert!(msg.starts_with("no virtual display is free"), "{msg}");
                assert!(msg.contains("didn't add"), "{msg}");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(fake.calls, ["grow 3"]);
    }

    #[test]
    fn no_growing_past_the_cap_and_a_uac_prompt_refuses() {
        let mut fake = Fake::new(MAX_SESSIONS);
        let all: Vec<String> = (1..=MAX_SESSIONS).map(id).collect();
        assert!(matches!(
            plan(&mut fake, &all, None),
            Plan::Refuse(msg) if msg.contains("4 virtual displays already")
        ));
        assert!(fake.calls.is_empty(), "never asks for a fifth display");

        let mut fake = Fake::new(1);
        fake.grow_answer = Some(Grown::Refuse("Windows is asking…".into()));
        let tab = [id(1)];
        assert_eq!(
            plan(&mut fake, &tab, None),
            Plan::Refuse("Windows is asking…".into())
        );
    }

    #[test]
    fn sticky_assignments_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("bredvid-sticky-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join(FILE_NAME);
        let s = Sticky::open(Some(path.clone()));
        assert_eq!(s.get("tab"), None);
        s.set("tab", &id(1));
        s.set("pixel", &id(2));
        let again = Sticky::open(Some(path.clone()));
        assert_eq!(again.get("tab"), Some(id(1)));
        assert_eq!(again.get("pixel"), Some(id(2)));
        again.forget("tab");
        assert_eq!(Sticky::open(Some(path.clone())).get("tab"), None);
        // Damaged: starts empty, and the next save replaces it.
        fs::write(&path, "{nope").unwrap();
        let damaged = Sticky::open(Some(path.clone()));
        assert_eq!(damaged.get("pixel"), None);
        damaged.set("pixel", &id(2));
        assert_eq!(Sticky::open(Some(path)).get("pixel"), Some(id(2)));
        let _ = fs::remove_dir_all(&dir);
        // In memory only.
        let mem = Sticky::open(None);
        mem.set("a", "b");
        assert_eq!(mem.get("a").as_deref(), Some("b"));
    }
}
