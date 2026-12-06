//! GPU-independent state for delivering the final image after a busy ring becomes free,
//! throttling retained snapshot copies, and pacing sustained over-rate swap-chain bursts.

use std::time::{Duration, Instant};

/// Minimum interval between retained-texture snapshots during continuous presentation
/// (at most 2 extra copies/s instead of duplicating every published frame).
pub const RETAINED_REFRESH_INTERVAL: Duration = Duration::from_millis(500);
/// Gap since the last published frame above which a published frame is retained immediately,
/// keeping sparse idle desktop updates (clock ticks, clicks, menus) fresh.
pub const RETAINED_IDLE_GAP: Duration = Duration::from_millis(50);

/// Policy deciding whether a `Pushed::Published` frame should also update the driver-owned
/// retained snapshot texture used to seed replacement and reconnect rings.
pub struct RetainedSnapshotPolicy;

impl RetainedSnapshotPolicy {
    pub fn should_snapshot(
        shape_matches: bool,
        had_pending: bool,
        now: Instant,
        last_published: Option<Instant>,
        last_retained: Option<Instant>,
    ) -> bool {
        if !shape_matches || had_pending {
            return true;
        }
        let Some(retained_at) = last_retained else {
            return true;
        };
        if now.saturating_duration_since(retained_at) >= RETAINED_REFRESH_INTERVAL {
            return true;
        }
        last_published
            .is_some_and(|published| now.saturating_duration_since(published) >= RETAINED_IDLE_GAP)
    }
}

/// Number of consecutive sub-interval acquisitions allowed with zero pacing delay before
/// burst pacing engages (lets paired DWM compositions `<2 ms` apart pass unpaced).
pub const BURST_GRACE: u32 = 2;

/// Maximum wake-up slack after a paced wait for the next acquisition to still count as part
/// of the same sustained burst (covers timer jitter plus one 480 Hz VSync period without
/// keeping burst pacing latched across a slower 60–90 fps game or an idle pause).
pub const PACE_CONTINUE_SLACK: Duration = Duration::from_millis(3);

/// Minimum acquisition interval enforced during sustained over-rate bursts. Active games at
/// `<= 2x stream_fps` never trip this threshold and see zero added latency.
pub fn burst_min_interval(ring_open: bool, stream_rate_mhz: u32) -> Duration {
    if !ring_open {
        return Duration::from_millis(16);
    }
    if stream_rate_mhz >= 1_000 {
        let period_us = 1_000_000_000u64 / u64::from(stream_rate_mhz);
        Duration::from_micros((period_us / 2).clamp(2_000, 8_000))
    } else {
        Duration::from_millis(4)
    }
}

/// Paces sustained over-rate swap-chain bursts (e.g. desktop animations on a 1000 Hz virtual
/// display) after `IddCxSwapChainFinishedProcessingFrame`, without adding latency to idle
/// updates, paired compositions, or games presenting at or below `2x stream_fps`.
#[derive(Default, Debug)]
pub struct BurstPacer {
    last_acquire: Option<Instant>,
    paced_until: Option<Instant>,
    fast_streak: u32,
}

impl BurstPacer {
    pub fn on_frame(
        &mut self,
        acquire_at: Instant,
        finish_at: Instant,
        min_interval: Duration,
    ) -> Duration {
        let previous = self.last_acquire.replace(acquire_at);
        let continue_window = PACE_CONTINUE_SLACK.min(min_interval);
        let fast = previous
            .is_some_and(|prev| acquire_at.saturating_duration_since(prev) < min_interval)
            || self.paced_until.is_some_and(|target| {
                acquire_at.saturating_duration_since(target) < continue_window
            });
        if fast {
            self.fast_streak = self.fast_streak.saturating_add(1);
        } else {
            self.fast_streak = 0;
        }
        if self.fast_streak < BURST_GRACE {
            self.paced_until = None;
            return Duration::ZERO;
        }
        let wait = acquire_at
            .checked_add(min_interval)
            .map_or(Duration::ZERO, |target| {
                target
                    .saturating_duration_since(finish_at)
                    .min(min_interval)
            });
        self.paced_until = (!wait.is_zero()).then(|| finish_at + wait);
        wait
    }

    pub fn on_idle(&mut self) {
        self.fast_streak = 0;
        self.paced_until = None;
    }
}

/// One frame as the swap chain delivered it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frame {
    pub present_qpc: u64,
    pub acquire_qpc: u64,
    pub frame_number: u64,
}

/// What a ring publication did with a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pushed {
    Published,
    /// No slot could be published without waiting for the host.
    Dropped,
    /// The surface is not the ring's size or format; the host rebuilds the ring.
    Mismatch,
    /// The device failed under the copy; the worker exits for a reassignment.
    DeviceLost,
}

/// Metadata for the owned retained texture. Retrying never creates another acquisition or
/// changes its original timing. The worker retries an existing ring only after IddCx reports
/// E_PENDING, so a fresh acquired image always takes precedence. A new ring may also be
/// seeded from the owned image without waiting for a desktop update.
#[derive(Default)]
pub struct PendingFrame {
    current: Option<Frame>,
    pending: bool,
    misses: u32,
}

impl PendingFrame {
    pub fn current(&self) -> Option<Frame> {
        self.current
    }

    pub fn set(&mut self, frame: Frame) {
        self.current = Some(frame);
        self.pending = true;
        self.misses = 0;
    }

    /// Record a frame that has just been published into the active ring while keeping its
    /// retained texture copy and metadata ready to seed a later ring after clear or replace.
    pub fn mark_published(&mut self, frame: Frame) {
        self.current = Some(frame);
        self.pending = false;
        self.misses = 0;
    }

    pub fn clear(&mut self) {
        self.current = None;
        self.pending = false;
        self.misses = 0;
    }

    pub fn is_pending(&self) -> bool {
        self.pending
    }

    /// One nonblocking publication attempt; a successful image is never repeated.
    pub fn retry(&mut self, publish: impl FnOnce(Frame) -> Pushed) -> Option<Pushed> {
        if !self.pending {
            return None;
        }
        let result = publish(self.current?);
        if result == Pushed::Published {
            // The owned texture still holds the latest desktop image. Keep its metadata
            // for a later ring replacement, but never publish it twice into this ring.
            self.pending = false;
            self.misses = 0;
        } else {
            self.misses = (self.misses + 1).min(4);
        }
        Some(result)
    }

    /// Only used while a pending texture fits the current ring. With no pending image (or a
    /// size/format mismatch) the worker retains its ordinary idle wait instead.
    pub fn wait_ms(&self) -> u32 {
        (1 << self.misses).max(2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    const FINAL: Frame = Frame {
        present_qpc: 100,
        acquire_qpc: 110,
        frame_number: 7,
    };

    #[test]
    fn final_static_image_is_published_once_when_a_slot_becomes_free() {
        let mut pending = PendingFrame::default();
        pending.set(FINAL);
        let mut published = Vec::new();
        // No new acquisition or ring generation is needed between these idle passes.
        for available in [false, false, false, true, true] {
            pending.retry(|frame| {
                if available {
                    published.push(frame);
                    Pushed::Published
                } else {
                    Pushed::Dropped
                }
            });
        }
        assert_eq!(published, [FINAL]);
        assert_eq!(pending.current(), Some(FINAL));
        assert!(!pending.is_pending());
    }

    #[test]
    fn newer_acquisition_supersedes_pending_image_and_resets_backoff() {
        let mut pending = PendingFrame::default();
        pending.set(FINAL);
        for expected_wait in [2, 4, 8, 16, 16, 16] {
            assert_eq!(pending.retry(|_| Pushed::Dropped), Some(Pushed::Dropped));
            assert_eq!(pending.wait_ms(), expected_wait);
            assert_eq!(pending.current(), Some(FINAL));
        }
        let newer = Frame {
            present_qpc: 200,
            acquire_qpc: 210,
            frame_number: 8,
        };
        pending.set(newer);
        assert_eq!(pending.wait_ms(), 2);
        assert_eq!(
            pending.retry(|frame| {
                assert_eq!(frame, newer);
                Pushed::Published
            }),
            Some(Pushed::Published)
        );
    }

    #[test]
    fn direct_publication_or_failed_retention_cancels_old_image() {
        let mut pending = PendingFrame::default();
        pending.set(FINAL);
        pending.clear();
        assert_eq!(pending.retry(|_| panic!("old frame was retried")), None);
    }

    #[test]
    fn failure_preserves_original_metadata_for_recovery() {
        let mut pending = PendingFrame::default();
        pending.set(FINAL);
        for failure in [Pushed::Mismatch, Pushed::DeviceLost] {
            assert_eq!(pending.retry(|_| failure), Some(failure));
            assert_eq!(pending.current(), Some(FINAL));
        }
    }

    #[test]
    fn published_owned_image_can_seed_a_replacement_ring() {
        let mut pending = PendingFrame::default();
        pending.set(FINAL);
        assert_eq!(
            pending.retry(|_| Pushed::Published),
            Some(Pushed::Published)
        );
        assert_eq!(
            pending.retry(|_| panic!("same ring was seeded twice")),
            None
        );
        let seed = Frame {
            present_qpc: 500,
            acquire_qpc: 500,
            ..pending.current().expect("owned image survives publication")
        };
        pending.set(seed);
        assert_eq!(
            pending.retry(|frame| {
                assert_eq!(frame, seed);
                Pushed::Published
            }),
            Some(Pushed::Published)
        );
    }

    #[test]
    fn hw_i1_close_idle_and_reopen_preserves_newest_published_frame() {
        let mut pending = PendingFrame::default();
        let frame1 = FINAL;
        let frame2 = Frame {
            present_qpc: 250,
            acquire_qpc: 260,
            frame_number: 8,
        };
        pending.mark_published(frame1);
        pending.mark_published(frame2);
        // Active ring already received frame2; idle retry must NOT duplicate it.
        assert!(!pending.is_pending());
        assert_eq!(
            pending.retry(|_| panic!("idle ring must not re-publish")),
            None
        );

        // Ring closes on disconnect (or fence ring replaced) while desktop stays idle.
        // Metadata for the latest frame survives until a new ring opens and seeds.
        assert_eq!(pending.current(), Some(frame2));

        // Reconnect / replacement ring opens and seeds with fresh timestamps.
        let seed_frame = Frame {
            present_qpc: 900,
            acquire_qpc: 900,
            ..pending
                .current()
                .expect("newest published frame survives close")
        };
        pending.set(seed_frame);
        let mut seeded = Vec::new();
        assert_eq!(
            pending.retry(|frame| {
                seeded.push(frame);
                Pushed::Published
            }),
            Some(Pushed::Published)
        );
        assert_eq!(seeded, [seed_frame]);
        assert!(!pending.is_pending());
        assert_eq!(pending.current(), Some(seed_frame));
    }

    #[test]
    fn retained_snapshot_policy_throttles_continuous_bursts_and_keeps_sparse_updates_fresh() {
        let t0 = Instant::now();
        // First published frame always snapshots (no retained texture yet).
        assert!(RetainedSnapshotPolicy::should_snapshot(
            true, false, t0, None, None
        ));

        // Continuous frames 8 ms apart skip extra GPU copies until RETAINED_REFRESH_INTERVAL.
        let mut last_pub = t0;
        let mut last_ret = t0;
        let mut snapshots = 1u32;
        for step in 1..=125 {
            let now = t0 + Duration::from_millis(step * 8);
            let take = RetainedSnapshotPolicy::should_snapshot(
                true,
                false,
                now,
                Some(last_pub),
                Some(last_ret),
            );
            last_pub = now;
            if take {
                last_ret = now;
                snapshots += 1;
            }
        }
        // Over 1000 ms (t=0..=1000ms): snapshots at t=0 and t=504ms (at t=1000ms only 496ms
        // elapsed since t=504ms), then t=1008ms triggers the next refresh -> <= 2/s steady.
        assert_eq!(snapshots, 2);
        let at_1008 = t0 + Duration::from_millis(126 * 8);
        assert!(RetainedSnapshotPolicy::should_snapshot(
            true,
            false,
            at_1008,
            Some(last_pub),
            Some(last_ret),
        ));
        last_pub = at_1008;
        last_ret = at_1008;

        // Sparse desktop update after >= 50 ms idle gap snapshots immediately.
        let after_gap = last_pub + RETAINED_IDLE_GAP;
        assert!(RetainedSnapshotPolicy::should_snapshot(
            true,
            false,
            after_gap,
            Some(last_pub),
            Some(last_ret),
        ));
        // Just under the idle gap does not snapshot if recently retained.
        let before_gap = last_pub + RETAINED_IDLE_GAP - Duration::from_millis(1);
        assert!(!RetainedSnapshotPolicy::should_snapshot(
            true,
            false,
            before_gap,
            Some(last_pub),
            Some(last_pub),
        ));
    }

    #[test]
    fn retained_snapshot_policy_always_snapshots_on_shape_mismatch_or_pending_dropped_frame() {
        let t0 = Instant::now();
        let t1 = t0 + Duration::from_millis(2);
        // Shape change must snapshot immediately even 2 ms after the previous snapshot.
        assert!(RetainedSnapshotPolicy::should_snapshot(
            false,
            false,
            t1,
            Some(t0),
            Some(t0),
        ));
        // An earlier Dropped frame queued in `pending` MUST be overwritten/cleared by the
        // next Published frame so the stale dropped frame can never retry on E_PENDING.
        assert!(RetainedSnapshotPolicy::should_snapshot(
            true,
            true,
            t1,
            Some(t0),
            Some(t0),
        ));
    }

    #[test]
    fn burst_min_interval_scales_with_stream_rate_and_caps_uncaptured_displays() {
        assert_eq!(burst_min_interval(false, 0), Duration::from_millis(16));
        assert_eq!(
            burst_min_interval(false, 240_000),
            Duration::from_millis(16)
        );
        assert_eq!(burst_min_interval(true, 0), Duration::from_millis(4));
        assert_eq!(burst_min_interval(true, 999), Duration::from_millis(4));
        assert_eq!(burst_min_interval(true, 30_000), Duration::from_millis(8));
        assert_eq!(burst_min_interval(true, 60_000), Duration::from_millis(8));
        assert_eq!(
            burst_min_interval(true, 90_000),
            Duration::from_micros(5_555)
        );
        assert_eq!(
            burst_min_interval(true, 120_000),
            Duration::from_micros(4_166)
        );
        assert_eq!(
            burst_min_interval(true, 144_000),
            Duration::from_micros(3_472)
        );
        assert_eq!(
            burst_min_interval(true, 240_000),
            Duration::from_micros(2_083)
        );
        assert_eq!(burst_min_interval(true, 360_000), Duration::from_millis(2));
        assert_eq!(
            burst_min_interval(true, 1_000_000),
            Duration::from_millis(2)
        );
    }

    #[test]
    fn burst_pacer_allows_paired_compositions_and_games_at_or_below_2x_with_zero_delay() {
        let mut pacer = BurstPacer::default();
        let min_interval = burst_min_interval(true, 60_000); // 8 ms (125 Hz)
        let t0 = Instant::now();

        // Active 120 fps game (8.33 ms spacing) never trips burst pacing.
        for i in 0..20u64 {
            let acq = t0 + Duration::from_micros(i * 8_333);
            let fin = acq + Duration::from_micros(300);
            assert_eq!(pacer.on_frame(acq, fin, min_interval), Duration::ZERO);
        }

        // Paired DWM compositions (< 2 ms apart) followed by idle pass with zero delay.
        pacer.on_idle();
        let pair_start = t0 + Duration::from_secs(1);
        assert_eq!(
            pacer.on_frame(
                pair_start,
                pair_start + Duration::from_micros(300),
                min_interval
            ),
            Duration::ZERO
        );
        assert_eq!(
            pacer.on_frame(
                pair_start + Duration::from_millis(1),
                pair_start + Duration::from_micros(1_300),
                min_interval
            ),
            Duration::ZERO
        );
        pacer.on_idle();
        assert_eq!(
            pacer.on_frame(
                pair_start + Duration::from_millis(2),
                pair_start + Duration::from_micros(2_300),
                min_interval
            ),
            Duration::ZERO
        );
    }

    #[test]
    fn burst_pacer_sustains_pacing_through_continuous_burst_and_resets_on_idle() {
        let mut pacer = BurstPacer::default();
        let min_interval = burst_min_interval(true, 60_000); // 8 ms
        let t0 = Instant::now();

        // First two fast frames use BURST_GRACE (0 ms delay).
        assert_eq!(
            pacer.on_frame(t0, t0 + Duration::from_micros(400), min_interval),
            Duration::ZERO
        );
        assert_eq!(
            pacer.on_frame(
                t0 + Duration::from_millis(1),
                t0 + Duration::from_micros(1_400),
                min_interval
            ),
            Duration::ZERO
        );
        // Third fast frame triggers pacing for the remainder of min_interval.
        let acq3 = t0 + Duration::from_millis(2);
        let fin3 = acq3 + Duration::from_micros(400);
        let wait3 = pacer.on_frame(acq3, fin3, min_interval);
        assert_eq!(wait3, Duration::from_micros(7_600));

        // Immediately after waking from the paced wait without hitting E_PENDING,
        // the burst is still active so frame 4 stays paced instead of resetting streak.
        let acq4 = fin3 + wait3 + Duration::from_micros(200);
        let fin4 = acq4 + Duration::from_micros(400);
        let wait4 = pacer.on_frame(acq4, fin4, min_interval);
        assert_eq!(wait4, Duration::from_micros(7_600));

        // Slow frame processing (>= min_interval) yields zero extra wait.
        let acq5 = fin4 + wait4 + Duration::from_micros(100);
        let fin5 = acq5 + min_interval + Duration::from_millis(1);
        assert_eq!(pacer.on_frame(acq5, fin5, min_interval), Duration::ZERO);

        // Idle resets the streak so the next burst gets fresh grace.
        pacer.on_idle();
        let acq6 = fin5 + Duration::from_millis(1);
        assert_eq!(
            pacer.on_frame(acq6, acq6 + Duration::from_micros(300), min_interval),
            Duration::ZERO
        );
    }

    #[test]
    fn burst_pacer_caps_480hz_bursts_without_epending_reset_and_exits_for_90fps_games() {
        let mut pacer = BurstPacer::default();
        let min_interval = burst_min_interval(true, 60_000); // 8 ms (125 Hz cap)
        let t0 = Instant::now();

        // 480 Hz VRR VSyncs arrive 2.08 ms apart while GPU copy takes 0.3 ms (so the swap-chain
        // loop hits E_PENDING between every frame and does NOT call on_idle).
        let acq1 = t0;
        assert_eq!(
            pacer.on_frame(acq1, acq1 + Duration::from_micros(300), min_interval),
            Duration::ZERO
        );
        let acq2 = t0 + Duration::from_micros(2_083);
        assert_eq!(
            pacer.on_frame(acq2, acq2 + Duration::from_micros(300), min_interval),
            Duration::ZERO
        );
        let acq3 = t0 + Duration::from_micros(4_166);
        let fin3 = acq3 + Duration::from_micros(300);
        let wait3 = pacer.on_frame(acq3, fin3, min_interval);
        assert_eq!(wait3, Duration::from_micros(7_700));

        // Next 480 Hz VSync arrives ~2.08 ms after the paced wait completes: still in burst.
        let acq4 = fin3 + wait3 + Duration::from_micros(2_083);
        let fin4 = acq4 + Duration::from_micros(300);
        let wait4 = pacer.on_frame(acq4, fin4, min_interval);
        assert_eq!(wait4, Duration::from_micros(7_700));

        // Burst ends and a 90 fps game (11.1 ms frame spacing) takes over without on_idle():
        // arrival is 3.1 ms past paced_until (>= PACE_CONTINUE_SLACK), so pacing exits cleanly.
        let acq5 = acq4 + Duration::from_micros(11_111);
        let fin5 = acq5 + Duration::from_micros(300);
        assert_eq!(pacer.on_frame(acq5, fin5, min_interval), Duration::ZERO);
    }
}
