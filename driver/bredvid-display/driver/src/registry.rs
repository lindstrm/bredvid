//! The live-monitor registry: the one strong owner of every [`Monitor`], plus each monitor
//! id's mode history.
//!
//! From punktfunk's pf-vdisplay `registry.rs` by Enrico Bühler (unom), MIT OR Apache-2.0.
//!
//! A process `static` because the IddCx monitor and mode DDIs receive only an IddCx handle.
//! With one devnode and `ProcessSharingDisabled`, WUDFHost dies with the device, so this is
//! device-scoped already. The lock covers lookups, insert and remove only: a removal hands
//! the `Arc` back and the caller tears it down with the lock released. Lock order is
//! `REGISTRY -> Monitor.*`; workers never take this lock.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bredvid_display_proto::modes::{self, IdError, Mode};

use crate::monitor::Monitor;

struct Registry {
    monitors: Vec<Arc<Monitor>>,
    /// The last list of a departed monitor per user and EDID serial (per client), unioned
    /// into that user's next monitor with that serial: Windows pins the settable modes at
    /// arrival, so this is what lets a return to an earlier size be an in-place mode set
    /// instead of a hotplug.
    mode_history: Vec<(String, u32, Vec<Mode>)>,
}

impl Registry {
    const fn new() -> Self {
        Self {
            monitors: Vec::new(),
            mode_history: Vec::new(),
        }
    }

    fn insert(
        &mut self,
        owner: u32,
        sid: &str,
        session_id: u64,
        preferred_id: u32,
        exact: bool,
        requested_mhz: u32,
        mut modes: Vec<Mode>,
    ) -> Result<Arc<Monitor>, IdError> {
        let serial = bredvid_display_proto::edid::session_serial(session_id);
        // Bredvid: a live serial is one user's. The mode DDIs find a monitor by its serial
        // alone, and the serial comes from the host's session key, which is no secret (the
        // driver log shows it), so another user's monitor with it would answer for this one.
        // Busy, as for a held id: the host retries until the monitor departs or its setup
        // budget runs out. The same user's overlap stays allowed: a restarted host's monitor
        // can meet the one its predecessor left behind.
        if self
            .monitors
            .iter()
            .any(|m| m.serial == serial && m.owner_sid != sid)
        {
            return Err(IdError::Busy);
        }
        let live: Vec<(u32, bool)> = self
            .monitors
            .iter()
            .map(|m| (m.id, m.is_callers(owner, sid)))
            .collect();
        let id = modes::choose_id(&live, preferred_id, exact)?;
        if let Some((_, _, prev)) = self
            .mode_history
            .iter()
            .find(|(user, s, _)| user == sid && *s == serial)
        {
            modes::union_history(&mut modes, prev, requested_mhz);
        }
        let monitor = Arc::new(Monitor::pending(owner, sid.into(), id, session_id, modes));
        self.monitors.push(monitor.clone());
        Ok(monitor)
    }

    fn remove_entry(&mut self, target: &Arc<Monitor>) -> Option<Arc<Monitor>> {
        let pos = self.monitors.iter().position(|m| Arc::ptr_eq(m, target))?;
        Some(self.monitors.remove(pos))
    }
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry::new());

/// Lock `m`, recovering the guard on poison (unreachable with `panic = "abort"`).
pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn registry() -> MutexGuard<'static, Registry> {
    lock(&REGISTRY)
}

/// The first live monitor matching `pred`.
pub fn find(pred: impl Fn(&Monitor) -> bool) -> Option<Arc<Monitor>> {
    registry().monitors.iter().find(|m| pred(m)).cloned()
}

/// The most recently added live monitor matching `pred`.
pub fn find_last(pred: impl Fn(&Monitor) -> bool) -> Option<Arc<Monitor>> {
    registry().monitors.iter().rev().find(|m| pred(m)).cloned()
}

/// Snapshot for power transitions; workers are joined after releasing the registry lock.
pub fn all() -> Vec<Arc<Monitor>> {
    registry().monitors.clone()
}

/// Unlink every monitor matching `pred` for the caller to tear down lock-free.
pub fn remove(pred: impl Fn(&Monitor) -> bool) -> Vec<Arc<Monitor>> {
    let mut reg = registry();
    let (gone, keep): (Vec<_>, Vec<_>) = reg.monitors.drain(..).partition(|m| pred(m));
    reg.monitors = keep;
    for m in &gone {
        record_modes(&mut reg, m);
    }
    gone
}

fn record_modes(reg: &mut Registry, monitor: &Monitor) {
    let modes = monitor.modes();
    if let Some(slot) = reg
        .mode_history
        .iter_mut()
        .find(|(user, s, _)| *user == monitor.owner_sid && *s == monitor.serial)
    {
        slot.2 = modes;
    } else {
        reg.mode_history
            .push((monitor.owner_sid.clone(), monitor.serial, modes));
    }
}

/// Unlink the exact registry entry `target` by `Arc::ptr_eq`, leaving any concurrent
/// replacement that reused the same monitor id untouched.
pub fn remove_entry(target: &Arc<Monitor>) -> Option<Arc<Monitor>> {
    registry().remove_entry(target)
}

/// Register `owner`'s pending monitor for `session_id` under the id [`modes::choose_id`]
/// picks, with the client's history unioned into `modes` at no rate above `requested_mhz`.
/// `sid` is the user `owner` runs as; [`IdError::Busy`] while another user has a live monitor
/// with this key's EDID serial. Choosing and inserting share one guard, so two concurrent
/// ADDs never take the same id.
pub fn insert(
    owner: u32,
    sid: &str,
    session_id: u64,
    preferred_id: u32,
    exact: bool,
    requested_mhz: u32,
    modes: Vec<Mode>,
) -> Result<Arc<Monitor>, IdError> {
    registry().insert(
        owner,
        sid,
        session_id,
        preferred_id,
        exact,
        requested_mhz,
        modes,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "S-1-5-21-1004336348-1177238915-682003330-1001";
    const B: &str = "S-1-5-21-1004336348-1177238915-682003330-1002";

    fn mode(width: u32, height: u32) -> Mode {
        Mode {
            width,
            height,
            refresh_mhz: vec![60_000],
        }
    }

    #[test]
    fn remove_entry_matches_arc_ptr_eq_and_preserves_concurrent_same_id_monitor() {
        let mut reg = Registry::new();
        let first = reg.insert(10, A, 1, 1, true, 60_000, Vec::new()).unwrap();
        assert_eq!(first.id, 1);

        // Another path unlinks `first` before its create/arrival fails, freeing id 1.
        let removed = reg.remove_entry(&first).expect("first monitor removed");
        assert!(Arc::ptr_eq(&removed, &first));

        // A concurrent ADD reuses connector id 1 with a distinct Monitor Arc.
        let second = reg.insert(20, A, 2, 1, true, 60_000, Vec::new()).unwrap();
        assert_eq!(second.id, 1);
        assert!(!Arc::ptr_eq(&first, &second));

        // The first ADD's error path must NOT unlink `second`.
        assert!(reg.remove_entry(&first).is_none());
        assert_eq!(reg.monitors.len(), 1);
        assert!(Arc::ptr_eq(&reg.monitors[0], &second));

        // Removing `second` by its own Arc succeeds.
        let removed_second = reg.remove_entry(&second).expect("second monitor removed");
        assert!(Arc::ptr_eq(&removed_second, &second));
        assert!(reg.monitors.is_empty());
    }

    #[test]
    fn a_live_serial_is_one_users() {
        let mut reg = Registry::new();
        let tab = 0x1234_5678_9abc_def0;
        let a = reg
            .insert(10, A, tab, 1, false, 60_000, Vec::new())
            .unwrap();
        // Another user with the same session key (any process id): refused while A's lives.
        assert_eq!(
            reg.insert(20, B, tab, 2, false, 60_000, Vec::new()).err(),
            Some(IdError::Busy)
        );
        assert_eq!(
            reg.insert(10, B, tab, 2, false, 60_000, Vec::new()).err(),
            Some(IdError::Busy)
        );
        // A's restarted host (another process, same user) may overlap its old monitor.
        let again = reg
            .insert(11, A, tab, 1, false, 60_000, Vec::new())
            .unwrap();
        assert_ne!(again.id, a.id);
        assert_eq!(again.serial, a.serial);
        // B's own devices are unaffected.
        assert!(
            reg.insert(20, B, tab + 1, 3, false, 60_000, Vec::new())
                .is_ok()
        );
        // Once every one of A's monitors with that serial has gone, B may have it.
        reg.remove_entry(&a);
        reg.remove_entry(&again);
        assert!(reg.insert(20, B, tab, 2, false, 60_000, Vec::new()).is_ok());
    }

    #[test]
    fn mode_history_is_per_user() {
        let mut reg = Registry::new();
        let tab = 0x1234_5678_9abc_def0;
        let a = reg
            .insert(10, A, tab, 1, false, 60_000, vec![mode(1920, 1080)])
            .unwrap();
        reg.remove_entry(&a);
        record_modes(&mut reg, &a);
        // Another user with A's key neither gets A's history nor writes into it.
        let b = reg
            .insert(20, B, tab, 1, false, 60_000, vec![mode(2560, 1600)])
            .unwrap();
        assert_eq!(b.modes(), [mode(2560, 1600)]);
        reg.remove_entry(&b);
        record_modes(&mut reg, &b);
        // A's next monitor with that key returns to A's earlier size, and only A's.
        let back = reg
            .insert(10, A, tab, 1, false, 60_000, vec![mode(2410, 1080)])
            .unwrap();
        let modes = back.modes();
        assert!(modes.contains(&mode(1920, 1080)), "{modes:?}");
        assert!(!modes.contains(&mode(2560, 1600)), "{modes:?}");
    }
}
