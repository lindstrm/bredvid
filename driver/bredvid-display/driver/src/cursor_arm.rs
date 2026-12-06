//! Lock-free arming epoch state machine and IddCx status classifiers for hardware cursor
//! separation (`hardware_cursor.rs`).
//!
//! Pure `core`-only module compiled into the driver and unit-tested directly from
//! `bredvid-display-proto` without requiring the WDK linker.

use core::sync::atomic::{AtomicU64, Ordering};

/// `STATUS_NOT_IMPLEMENTED`.
pub const STATUS_NOT_IMPLEMENTED: i32 = 0xC000_0002u32 as i32;
/// `STATUS_NOT_SUPPORTED`.
pub const STATUS_NOT_SUPPORTED: i32 = 0xC000_00BBu32 as i32;
/// `E_NOTIMPL` (HRESULT).
pub const E_NOTIMPL: i32 = 0x8000_4001u32 as i32;
/// `HRESULT_FROM_NT(STATUS_NOT_IMPLEMENTED)` (`FACILITY_NT_BIT = 0x1000_0000`).
pub const HRESULT_NOT_IMPLEMENTED: i32 = 0xD000_0002u32 as i32;
/// `HRESULT_FROM_NT(STATUS_NOT_SUPPORTED)`.
pub const HRESULT_NOT_SUPPORTED: i32 = 0xD000_00BBu32 as i32;
/// `STATUS_GRAPHICS_PATH_NOT_IN_TOPOLOGY`: monitor path is not currently active in topology.
pub const STATUS_GRAPHICS_PATH_NOT_IN_TOPOLOGY: i32 = 0xC01E_0327u32 as i32;
/// `HRESULT_FROM_NT(STATUS_GRAPHICS_PATH_NOT_IN_TOPOLOGY)`.
pub const HRESULT_GRAPHICS_PATH_NOT_IN_TOPOLOGY: i32 = 0xD01E_0327u32 as i32;

/// Whether a status returned by `IddCxMonitorQueryHardwareCursor3` indicates the `*3` DDI is
/// unsupported by the runtime so the worker should latch fallback to `*2`.
#[must_use]
pub const fn is_v3_unsupported(status: i32) -> bool {
    matches!(
        status,
        STATUS_NOT_SUPPORTED
            | STATUS_NOT_IMPLEMENTED
            | E_NOTIMPL
            | HRESULT_NOT_SUPPORTED
            | HRESULT_NOT_IMPLEMENTED
    )
}

/// Whether a status returned by hardware-cursor setup or query indicates the monitor path is
/// transiently inactive in topology (treat as `State::Inactive`, not permanent `State::Failed`).
#[must_use]
pub const fn is_path_inactive_status(status: i32) -> bool {
    matches!(
        status,
        STATUS_GRAPHICS_PATH_NOT_IN_TOPOLOGY | HRESULT_GRAPHICS_PATH_NOT_IN_TOPOLOGY
    )
}

/// Cursor dimension bound (`MaxX` / `MaxY`) passed to `IddCxMonitorSetupHardwareCursor` when
/// disarming hardware cursor separation back to DWM software composition (`nightjar#262`).
///
/// Must be strictly positive (`1`): Windows IddCx validates `MaxX > 0 && MaxY > 0` and rejects
/// `0` with `STATUS_INVALID_PARAMETER`, which would leave the previously armed `256x256`
/// hardware cursor active while the host stopped reading it. Combined with `AlphaCursorSupport = 0`
/// and `IDDCX_XOR_CURSOR_SUPPORT_NONE`, a `1x1` cap forces every OS cursor (`>= 32x32`) onto
/// DWM software composition.
pub const DISARM_CURSOR_MAX_DIM: u32 = 1;

/// Whether `IddCxMonitorSetupHardwareCursor` disarm returned a non-success `NTSTATUS`
/// (e.g. `STATUS_INVALID_PARAMETER = 0xC000000D`), meaning IddCx kept hardware cursor caps
/// armed and the monitor must keep `cursor_ddi_armed = true`.
#[must_use]
pub const fn cursor_ddi_remains_armed_after_disarm(nt_status: i32) -> bool {
    nt_status < 0
}

/// Whether an initial `IddCxMonitorQueryHardwareCursor*` result needs an explicit retry
/// with a distinct `LastShapeId` because Windows reported the cursor visible without a
/// shape payload before any shape has ever been published (`shape_seq == 0`).
///
/// Must NOT require `ShapeId == last_shape_id`: WDDM/IddCx can report `ShapeId == 0`
/// with `fCursorShapeUpdated == FALSE` on the initial query after setup even when the
/// driver passed `u32::MAX` as its sentinel (`#262`).
#[must_use]
pub const fn needs_initial_shape_refresh(
    is_visible: bool,
    shape_updated: bool,
    shape_seq: u64,
) -> bool {
    is_visible && !shape_updated && shape_seq == 0
}

/// Snapshot of `(epoch, want_armed)` packed into one `u64` (bit 0 = `want_armed`, bits 1..=63
/// = monotonic epoch).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ArmSnapshot(u64);

impl ArmSnapshot {
    #[must_use]
    pub const fn want_armed(self) -> bool {
        (self.0 & 1) != 0
    }

    #[cfg(test)]
    #[must_use]
    pub const fn epoch(self) -> u64 {
        self.0 >> 1
    }
}

/// Decision made after `IddCxMonitorSetupHardwareCursor` + initial query finish.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitDecision {
    /// Epoch unchanged, still wants armed, and monitor is alive: safe to publish `Active`.
    Activate,
    /// A newer `request_rearm` arrived while arming was in flight: re-run setup immediately.
    Retry,
    /// Monitor tore down or `mark_inactive` cancelled arming while in flight: stay `Inactive`.
    StayInactive,
}

/// Atomic `(epoch, want_armed)` coordinator preventing an in-flight `try_arm` from
/// overwriting a concurrent `mark_inactive` or newer `request_rearm`.
pub struct ArmControl(AtomicU64);

impl ArmControl {
    /// Start at epoch 1 with `want_armed = true` so the newly spawned worker attempts to arm.
    #[must_use]
    pub const fn new_armed() -> Self {
        Self(AtomicU64::new((1u64 << 1) | 1))
    }

    fn advance(&self, want_armed: bool) -> ArmSnapshot {
        let bit = u64::from(want_armed);
        let prev = self
            .0
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                let next_epoch = (current >> 1).wrapping_add(1);
                Some((next_epoch << 1) | bit)
            })
            .expect("unconditional fetch_update succeeds");
        let next_epoch = (prev >> 1).wrapping_add(1);
        ArmSnapshot((next_epoch << 1) | bit)
    }

    /// Bump epoch and request hardware cursor arming (e.g., active mode commit / swap-chain assign).
    pub fn request_rearm(&self) -> ArmSnapshot {
        self.advance(true)
    }

    /// Bump epoch and cancel arming (e.g., inactive mode commit / swap-chain unassign).
    pub fn mark_inactive(&self) -> ArmSnapshot {
        self.advance(false)
    }

    /// Read the current `(epoch, want_armed)` pair atomically.
    #[must_use]
    pub fn snapshot(&self) -> ArmSnapshot {
        ArmSnapshot(self.0.load(Ordering::Acquire))
    }

    /// Decide whether an arm attempt started at `started` may publish `State::Active`.
    #[must_use]
    pub fn commit_decision(&self, started: ArmSnapshot, gone: bool) -> CommitDecision {
        if gone {
            return CommitDecision::StayInactive;
        }
        let current = self.snapshot();
        if current == started && current.want_armed() {
            CommitDecision::Activate
        } else if current.want_armed() {
            CommitDecision::Retry
        } else {
            CommitDecision::StayInactive
        }
    }

    /// Whether `armed_at` is still the live armed epoch.
    #[must_use]
    pub fn matches_active(&self, armed_at: ArmSnapshot) -> bool {
        let current = self.snapshot();
        current == armed_at && current.want_armed()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mark_inactive_mid_arm_blocks_stale_activation() {
        let ctrl = ArmControl::new_armed();
        let snap = ctrl.snapshot();
        assert!(snap.want_armed());
        assert_eq!(snap.epoch(), 1);

        // Unassign / inactive mode commit arrives while `try_arm` is inside the DDI.
        let cancelled = ctrl.mark_inactive();
        assert!(!cancelled.want_armed());
        assert_eq!(cancelled.epoch(), 2);

        assert_eq!(
            ctrl.commit_decision(snap, false),
            CommitDecision::StayInactive
        );
        assert!(!ctrl.matches_active(snap));
    }

    #[test]
    fn concurrent_rearm_mid_arm_forces_retry_for_newer_epoch() {
        let ctrl = ArmControl::new_armed();
        let first = ctrl.snapshot();

        // A second mode commit requests re-arm while the first arm attempt is still in flight.
        let second = ctrl.request_rearm();
        assert!(second.want_armed());
        assert_eq!(second.epoch(), 2);

        assert_eq!(ctrl.commit_decision(first, false), CommitDecision::Retry);
        assert!(!ctrl.matches_active(first));
        assert_eq!(
            ctrl.commit_decision(second, false),
            CommitDecision::Activate
        );
        assert!(ctrl.matches_active(second));
    }

    #[test]
    fn gone_monitor_never_activates_even_if_epoch_matches() {
        let ctrl = ArmControl::new_armed();
        let snap = ctrl.snapshot();
        assert_eq!(
            ctrl.commit_decision(snap, true),
            CommitDecision::StayInactive
        );
    }

    #[test]
    fn mark_inactive_followed_by_rearm_recovers_cleanly() {
        let ctrl = ArmControl::new_armed();
        let inactive = ctrl.mark_inactive();
        assert!(!inactive.want_armed());
        assert_eq!(
            ctrl.commit_decision(inactive, false),
            CommitDecision::StayInactive
        );

        let rearmed = ctrl.request_rearm();
        assert!(rearmed.want_armed());
        assert_eq!(
            ctrl.commit_decision(rearmed, false),
            CommitDecision::Activate
        );
        assert!(ctrl.matches_active(rearmed));
    }

    #[test]
    fn status_classifiers_cover_ntstatus_and_hresult_forms() {
        for st in [
            STATUS_NOT_SUPPORTED,
            STATUS_NOT_IMPLEMENTED,
            E_NOTIMPL,
            HRESULT_NOT_SUPPORTED,
            HRESULT_NOT_IMPLEMENTED,
        ] {
            assert!(is_v3_unsupported(st), "{st:#010x}");
            assert!(!is_path_inactive_status(st), "{st:#010x}");
        }
        for st in [
            STATUS_GRAPHICS_PATH_NOT_IN_TOPOLOGY,
            HRESULT_GRAPHICS_PATH_NOT_IN_TOPOLOGY,
        ] {
            assert!(is_path_inactive_status(st), "{st:#010x}");
            assert!(!is_v3_unsupported(st), "{st:#010x}");
        }
        assert!(!is_v3_unsupported(0));
        assert!(!is_path_inactive_status(0));
    }

    #[test]
    fn initial_shape_refresh_triggers_for_any_shape_id_before_first_publish() {
        // `#262`: initial query with visible cursor, no shape payload, and `shape_seq == 0`
        // must retry regardless of whether `ShapeId` (`0`, etc.) matched `u32::MAX`.
        assert!(needs_initial_shape_refresh(true, false, 0));
        assert!(!needs_initial_shape_refresh(true, true, 0));
        assert!(!needs_initial_shape_refresh(false, false, 0));
        assert!(!needs_initial_shape_refresh(true, false, 1));
    }

    #[test]
    fn disarm_cursor_bounds_are_nonzero_and_smaller_than_os_cursors() {
        // `#262`: 0 triggers STATUS_INVALID_PARAMETER in IddCx; 1 satisfies validation while
        // forcing every standard OS cursor (>= 32x32) onto DWM software composition.
        assert_eq!(DISARM_CURSOR_MAX_DIM, 1);
    }

    #[test]
    fn failed_disarm_status_keeps_cursor_ddi_armed() {
        // Non-success NTSTATUS (e.g. STATUS_INVALID_PARAMETER 0xC000000D) means IddCx
        // rejected disarm and hardware cursor caps remain armed on the monitor.
        assert!(cursor_ddi_remains_armed_after_disarm(0xC000_000Du32 as i32));
        assert!(cursor_ddi_remains_armed_after_disarm(STATUS_NOT_SUPPORTED));
        assert!(!cursor_ddi_remains_armed_after_disarm(0));
    }
}
