//! What a virtual monitor advertises and which id names it: mode lists, the timing numbers
//! behind one `(width, height, refresh)`, monitor ids and container GUIDs.
//!
//! Adapted from punktfunk's `pf_driver_proto::vdisplay` (Enrico Bühler (unom), MIT OR
//! Apache-2.0). Refresh rates are millihertz here, as the Rubylight host keeps them, so a
//! 59.94 Hz client gets a 59.94 Hz mode instead of a rounded one.

use alloc::vec;
use alloc::vec::Vec;

/// Largest width or height the driver accepts.
pub const MAX_DIMENSION: u32 = 16384;
/// Slowest and fastest refresh, in millihertz: 1 Hz to 1000 Hz, so 120, 240 and 480 Hz fit.
pub const MIN_REFRESH_MHZ: u32 = 1_000;
pub const MAX_REFRESH_MHZ: u32 = 1_000_000;
/// Monitor ids are `1..=MAX_MONITOR_ID`: the IddCx connector index must stay below the
/// adapter's `MaxMonitorsSupported` of 16.
pub const MAX_MONITOR_ID: u32 = 15;
/// The adapter's `MaxMonitorsSupported`.
pub const MAX_MONITORS: u32 = 16;

/// One resolution and the refresh rates (millihertz) it offers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mode {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: Vec<u32>,
}

/// One `(width, height, refresh)`: a mode list flattened over its refresh rates.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ModeItem {
    pub width: u32,
    pub height: u32,
    pub refresh_mhz: u32,
}

/// Flatten a mode list in the order the mode DDIs report it.
pub fn flatten(modes: &[Mode]) -> impl Iterator<Item = ModeItem> + '_ {
    modes.iter().flat_map(|m| {
        m.refresh_mhz.iter().map(|&refresh_mhz| ModeItem {
            width: m.width,
            height: m.height,
            refresh_mhz,
        })
    })
}

/// How many resolutions a monitor's list may accumulate across resizes.
pub const MODE_LIST_CAP: usize = 12;
/// How many distinct refresh rates any one resolution may retain across resizes and history,
/// preventing fractional rates from accumulating without bound.
pub const RATE_LIST_CAP: usize = 8;

/// Append missing resolutions up to [`MODE_LIST_CAP`] and merge missing refresh rates up to
/// [`RATE_LIST_CAP`] per resolution. Windows pins a monitor's settable set when it arrives,
/// so retain historical rates when a resolution becomes a fallback. Existing order, including
/// the preferred mode, stays.
pub fn union_modes(into: &mut Vec<Mode>, from: &[Mode]) {
    for m in from {
        if let Some(existing) = into
            .iter_mut()
            .find(|e| (e.width, e.height) == (m.width, m.height))
        {
            for &rate in &m.refresh_mhz {
                if existing.refresh_mhz.len() >= RATE_LIST_CAP {
                    break;
                }
                if !existing.refresh_mhz.contains(&rate) {
                    existing.refresh_mhz.push(rate);
                }
            }
        } else if into.len() < MODE_LIST_CAP {
            let mut mode = Mode {
                width: m.width,
                height: m.height,
                refresh_mhz: Vec::new(),
            };
            for &rate in &m.refresh_mhz {
                if mode.refresh_mhz.len() >= RATE_LIST_CAP {
                    break;
                }
                if !mode.refresh_mhz.contains(&rate) {
                    mode.refresh_mhz.push(rate);
                }
            }
            if !mode.refresh_mhz.is_empty() || m.refresh_mhz.is_empty() {
                into.push(mode);
            }
        }
    }
}

/// Slower rates the requested resolution also offers. Windows can drop a rate from the mode
/// list (4K at 1000 Hz for VRR on a Windows 11 23H2 PC, issue #40, with this driver and with
/// libvirtualdisplay, whose EDIDs declared 495 and 255 Hz at most); with these the resolution stays settable
/// and only the refresh falls back. Only rates below the requested one are added, so a
/// game picking a display's fastest mode cannot run faster than the stream asked for.
pub const REQUESTED_RESOLUTION_RATES: [u32; 4] = [60_000, 120_000, 240_000, 480_000];

/// Union `history` into `modes`, keeping only rates at or below `fastest_mhz` and dropping a
/// history mode left with no rate. Windows pins a monitor's settable set when it arrives, so
/// a rate an earlier stream advertised stays available unless it is filtered here: a game in
/// exclusive fullscreen put a virtual display at 1000 Hz even when the stream asked for 2x,
/// 4x or Off (issue #119), so a history rate must not outlive the rate this stream asks for.
pub fn union_history(into: &mut Vec<Mode>, history: &[Mode], fastest_mhz: u32) {
    let capped: Vec<Mode> = history
        .iter()
        .filter_map(|m| {
            let refresh_mhz: Vec<u32> = m
                .refresh_mhz
                .iter()
                .copied()
                .filter(|&rate| rate <= fastest_mhz)
                .collect();
            if refresh_mhz.is_empty() {
                None
            } else {
                Some(Mode {
                    width: m.width,
                    height: m.height,
                    refresh_mhz,
                })
            }
        })
        .collect();
    union_modes(into, &capped);
}

/// The list a monitor advertises: the requested mode first, then the requested resolution
/// at the slower [`REQUESTED_RESOLUTION_RATES`], then the fallbacks capped at the faster of
/// the requested rate and 60 Hz (never above the requested rate on the requested resolution),
/// then whatever it advertised before (`history`, empty when it is created) at no rate above
/// the requested one.
#[must_use]
pub fn advertised_modes(requested: Mode, history: &[Mode]) -> Vec<Mode> {
    let fastest = requested.refresh_mhz.iter().copied().max().unwrap_or(0);
    let fallback_cap = fastest.max(60_000);
    let same_resolution = Mode {
        width: requested.width,
        height: requested.height,
        refresh_mhz: REQUESTED_RESOLUTION_RATES
            .into_iter()
            .filter(|&rate| rate < fastest)
            .collect(),
    };
    let mut fallbacks = default_modes();
    for mode in &mut fallbacks {
        let cap = if (mode.width, mode.height) == (requested.width, requested.height) {
            fastest
        } else {
            fallback_cap
        };
        mode.refresh_mhz.retain(|&rate| rate <= cap);
    }
    fallbacks.retain(|mode| !mode.refresh_mhz.is_empty());
    let mut modes = vec![requested];
    union_modes(&mut modes, &[same_resolution]);
    union_modes(&mut modes, &fallbacks);
    union_history(&mut modes, history, fastest);
    modes
}

/// Fallbacks after the requested mode, so a topology change still finds a mode.
/// Include 1440p even when a client requests 4K, allowing games to render at a
/// lower desktop resolution while the negotiated stream stays at 4K.
#[must_use]
pub fn default_modes() -> Vec<Mode> {
    vec![
        Mode {
            width: 2560,
            height: 1440,
            refresh_mhz: vec![60_000, 120_000, 240_000],
        },
        Mode {
            width: 1920,
            height: 1080,
            refresh_mhz: vec![60_000, 120_000],
        },
        Mode {
            width: 1280,
            height: 720,
            refresh_mhz: vec![60_000],
        },
    ]
}

/// The numbers of a `DISPLAYCONFIG_VIDEO_SIGNAL_INFO` without the OS struct. Total size
/// equals active size (no invented blanking), so the driver stamps one region into both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SignalInfo {
    /// Pixels per second. u64 because 8K at 240 Hz alone is 7.96e9.
    pub pixel_rate: u64,
    /// `hSyncFreq` as `(numerator, denominator)`, saturated into u32.
    pub h_sync: (u32, u32),
    /// `vSyncFreq`: the refresh rate as a reduced fraction of hertz.
    pub v_sync: (u32, u32),
    /// `AdditionalSignalInfo` read as `videoStandard`: 255 (other), with the vSync
    /// frequency divider in bits 16..21.
    pub video_standard: u32,
}

const fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let t = a % b;
        a = b;
        b = t;
    }
    a
}

/// `refresh_mhz` as a reduced fraction of hertz: 60000 is `60/1`, 59940 is `2997/50`.
#[must_use]
pub const fn refresh_rational(refresh_mhz: u32) -> (u32, u32) {
    let g = gcd(refresh_mhz, 1000);
    if g == 0 {
        return (0, 1);
    }
    (refresh_mhz / g, 1000 / g)
}

/// The signal description both mode DDI families report (IddSampleDriver's shape): pixel
/// rate = refresh · width · height and total == active. Monitor modes pass divider 0 and
/// target modes 1, the only difference between the two.
#[must_use]
pub fn signal_info(
    width: u32,
    height: u32,
    refresh_mhz: u32,
    v_sync_freq_divider: u32,
) -> SignalInfo {
    let (num, den) = refresh_rational(refresh_mhz);
    SignalInfo {
        pixel_rate: u64::from(refresh_mhz) * u64::from(width) * u64::from(height) / 1000,
        h_sync: (
            u32::try_from(u64::from(num) * u64::from(height)).unwrap_or(u32::MAX),
            den,
        ),
        v_sync: (num, den),
        video_standard: 255 | (v_sync_freq_divider << 16),
    }
}

/// Bounds for a mode the host asks for: generous, but no zero or absurd value reaches the
/// EDID and [`signal_info`] arithmetic.
#[must_use]
pub fn valid_mode(width: u32, height: u32, refresh_mhz: u32) -> bool {
    (1..=MAX_DIMENSION).contains(&width)
        && (1..=MAX_DIMENSION).contains(&height)
        && (MIN_REFRESH_MHZ..=MAX_REFRESH_MHZ).contains(&refresh_mhz)
}

/// Why no monitor id was chosen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IdError {
    /// The exact id asked for is held by another process; retry once it departs.
    Busy,
    /// Every id is taken.
    Full,
}

/// Pick the id for a new monitor. `live` lists the ids on the device and whether the caller
/// owns each. A free `preferred` id in `1..=MAX_MONITOR_ID` wins, so a client keeps a stable
/// identity and Windows reapplies its saved per-monitor settings. A live holder is never
/// displaced: with `exact` and another process holding the id the answer is
/// [`IdError::Busy`], otherwise the lowest free id. Reusing freed ids keeps the connector
/// index bounded, so a new monitor reuses a departed one's OS target slot instead of
/// leaving a ghost behind.
pub fn choose_id(live: &[(u32, bool)], preferred: u32, exact: bool) -> Result<u32, IdError> {
    let taken = |id: u32| live.iter().find(|(l, _)| *l == id);
    if (1..=MAX_MONITOR_ID).contains(&preferred) {
        match taken(preferred) {
            None => return Ok(preferred),
            Some((_, false)) if exact => return Err(IdError::Busy),
            Some(_) => {}
        }
    }
    (1..=MAX_MONITOR_ID)
        .find(|&id| taken(id).is_none())
        .ok_or(IdError::Full)
}

/// The id `stable` (the host's per-client 64-bit display id) prefers: stable for a client,
/// spread over `1..=MAX_MONITOR_ID`.
#[must_use]
pub const fn preferred_id(stable: u64) -> u32 {
    1 + (stable % MAX_MONITOR_ID as u64) as u32
}

/// Base of the container GUIDs, `{d8031c89-ba11-4ec5-8104-9b390fa0xxxx}`.
const CONTAINER_BASE: u128 = 0xd803_1c89_ba11_4ec5_8104_9b39_0fa0_0000;

/// A deterministic container GUID per monitor id (it groups a monitor's targets into one
/// device), as `(Data1, Data2, Data3, Data4)`.
#[must_use]
pub const fn container_guid(id: u32) -> (u32, u16, u16, [u8; 8]) {
    let (d1, d2, d3, mut d4) = crate::guid_fields(CONTAINER_BASE);
    d4[6] = (id >> 8) as u8;
    d4[7] = id as u8;
    (d1.wrapping_add(id), d2, d3, d4)
}

/// The container GUID of the monitor a host keys with `session_id`: the base's
/// `Data2`/`Data3`/first two `Data4` bytes, the high 32 bits of the key in `Data1` and the
/// low 48 in the rest of `Data4`, so every key has its own GUID and a device keeps it across
/// connections and reboots (Windows ties a monitor's device instance to it).
#[must_use]
pub const fn session_container_guid(session_id: u64) -> (u32, u16, u16, [u8; 8]) {
    let (d1, d2, d3, mut d4) = crate::guid_fields(CONTAINER_BASE);
    let b = session_id.to_be_bytes();
    d4[2] = b[2];
    d4[3] = b[3];
    d4[4] = b[4];
    d4[5] = b[5];
    d4[6] = b[6];
    d4[7] = b[7];
    (d1 ^ (session_id >> 32) as u32, d2, d3, d4)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: u32, height: u32, refresh_mhz: &[u32]) -> Mode {
        Mode {
            width,
            height,
            refresh_mhz: refresh_mhz.to_vec(),
        }
    }

    #[test]
    fn the_requested_mode_leads_then_fallbacks_then_history() {
        let asked = mode(2560, 1440, &[240_000]);
        let history = [mode(3840, 2160, &[60_000]), mode(1920, 1080, &[144_000])];
        let list = advertised_modes(asked.clone(), &history);
        assert_eq!(list[0], mode(2560, 1440, &[240_000, 60_000, 120_000]));
        assert_eq!(list[1], mode(1920, 1080, &[60_000, 120_000, 144_000]));
        assert_eq!(list[2], mode(1280, 720, &[60_000]));
        // History adds 4K and its 1080p rate without duplicating the resolution.
        assert_eq!(list[3], mode(3840, 2160, &[60_000]));
        assert_eq!(list.len(), 4);
        let flat: Vec<_> = flatten(&list[..2])
            .map(|i| (i.width, i.height, i.refresh_mhz))
            .collect();
        assert_eq!(
            flat,
            [
                (2560, 1440, 240_000),
                (2560, 1440, 60_000),
                (2560, 1440, 120_000),
                (1920, 1080, 60_000),
                (1920, 1080, 120_000),
                (1920, 1080, 144_000)
            ]
        );
    }

    #[test]
    fn a_4k_stream_offers_1440p_without_prior_mode_history() {
        for (rate, expected_1440p) in [
            (119_880, &[60_000][..]),
            (120_000, &[60_000, 120_000][..]),
            (240_000, &[60_000, 120_000, 240_000][..]),
        ] {
            let requested = mode(3840, 2160, &[rate]);
            let list = advertised_modes(requested.clone(), &[]);
            assert_eq!((list[0].width, list[0].height), (3840, 2160));
            assert_eq!(list[0].refresh_mhz[0], rate, "the requested rate leads");
            let available: Vec<_> = flatten(&list)
                .map(|m| (m.width, m.height, m.refresh_mhz))
                .collect();
            for &fallback_rate in expected_1440p {
                assert!(available.contains(&(2560, 1440, fallback_rate)));
            }
            for &rate_1440p in &[60_000, 120_000, 240_000] {
                if !expected_1440p.contains(&rate_1440p) {
                    assert!(
                        !available.contains(&(2560, 1440, rate_1440p)),
                        "4K@{rate} must not advertise 1440p@{rate_1440p}"
                    );
                }
            }
            assert!(available.contains(&(1920, 1080, 60_000)));
            assert!(available.contains(&(1280, 720, 60_000)));
        }
    }

    #[test]
    fn a_20by9_resolution_is_offered_at_the_streams_rate() {
        // A 2400x1080 client at 120 fps: the host creates the display at the
        // stream's rate even when its fixed refresh is slower, so the table
        // offers the client's own mode at 120 and Windows can list it (#197).
        let list = advertised_modes(mode(2400, 1080, &[120_000]), &[]);
        assert_eq!(list[0], mode(2400, 1080, &[120_000, 60_000]));
        let flat: Vec<_> = flatten(&list)
            .map(|m| (m.width, m.height, m.refresh_mhz))
            .collect();
        assert!(flat.contains(&(2400, 1080, 120_000)));
        assert!(flat.contains(&(2400, 1080, 60_000)));
        // The 16:9 fallbacks keep the rates a 120 request has always offered.
        assert!(flat.contains(&(2560, 1440, 120_000)));
        assert!(flat.contains(&(1920, 1080, 120_000)));
        assert!(flat.contains(&(1280, 720, 60_000)));
        assert!(
            !flat
                .iter()
                .any(|&(w, h, r)| (w, h) == (1280, 720) && r > 60_000)
        );
        // Without the stream's rate (a 60 Hz display), nothing is offered above it.
        let quiet = advertised_modes(mode(2400, 1080, &[60_000]), &[]);
        assert!(
            flatten(&quiet).all(|m| m.refresh_mhz <= 60_000),
            "{quiet:?}"
        );
    }

    #[test]
    fn a_4k_60hz_stream_caps_1440p_and_1080p_fallbacks_to_60hz() {
        let list = advertised_modes(mode(3840, 2160, &[60_000]), &[]);
        assert_eq!(list[0], mode(3840, 2160, &[60_000]));
        assert_eq!(list[1], mode(2560, 1440, &[60_000]));
        assert_eq!(list[2], mode(1920, 1080, &[60_000]));
        assert_eq!(list[3], mode(1280, 720, &[60_000]));
        assert!(flatten(&list).all(|m| m.refresh_mhz <= 60_000), "{list:?}");
    }

    #[test]
    fn adding_1440p_fallbacks_preserves_a_remembered_custom_refresh() {
        // A remembered rate above the request is dropped (issue #119); one below it stays.
        let history = [mode(2560, 1440, &[165_000, 119_880])];
        let list = advertised_modes(mode(3840, 2160, &[120_000]), &history);
        assert_eq!(list[1], mode(2560, 1440, &[60_000, 120_000, 119_880]));
        assert_eq!(list.iter().filter(|m| m.width == 2560).count(), 1);
    }

    #[test]
    fn a_rate_above_the_request_is_not_advertised_from_history() {
        // Issue #119: an earlier stream left the display at 1000 Hz; a 288 Hz request must
        // not offer it again, at any resolution.
        let history = [
            mode(2560, 1440, &[1_000_000, 144_000]),
            mode(1920, 1080, &[1_000_000, 120_000]),
        ];
        let list = advertised_modes(mode(2560, 1440, &[288_000]), &history);
        assert!(flatten(&list).all(|m| m.refresh_mhz <= 288_000), "{list:?}");
        let available: Vec<_> = flatten(&list)
            .map(|m| (m.width, m.height, m.refresh_mhz))
            .collect();
        assert!(available.contains(&(2560, 1440, 144_000)));
        assert!(available.contains(&(1920, 1080, 120_000)));
        assert!(!available.contains(&(2560, 1440, 1_000_000)));
    }

    #[test]
    fn a_history_mode_with_only_faster_rates_disappears() {
        let list = advertised_modes(
            mode(2560, 1440, &[144_000]),
            &[mode(3840, 2160, &[1_000_000, 480_000])],
        );
        assert!(!list.iter().any(|m| (m.width, m.height) == (3840, 2160)));
    }

    #[test]
    fn a_vrr_request_keeps_every_remembered_rate() {
        let history = [
            mode(3840, 2160, &[1_000_000, 480_000]),
            mode(2560, 1440, &[1_000_000]),
        ];
        let list = advertised_modes(mode(2560, 1440, &[1_000_000]), &history);
        let available: Vec<_> = flatten(&list)
            .map(|m| (m.width, m.height, m.refresh_mhz))
            .collect();
        assert!(available.contains(&(3840, 2160, 1_000_000)));
        assert!(available.contains(&(3840, 2160, 480_000)));
        assert!(available.contains(&(2560, 1440, 480_000)));
        assert!(available.contains(&(2560, 1440, 1_000_000)));
    }

    #[test]
    fn a_requested_fallback_resolution_is_not_listed_twice() {
        let list = advertised_modes(mode(1920, 1080, &[480_000]), &[]);
        assert_eq!(
            list[0],
            mode(1920, 1080, &[480_000, 60_000, 120_000, 240_000])
        );
        assert_eq!(list.iter().filter(|m| m.width == 1920).count(), 1);
    }

    #[test]
    fn a_requested_fallback_resolution_offers_no_faster_default_rate() {
        // Issue #119: 1440p at 144 Hz (Off) or 120 Hz and 1080p at 60 Hz must not inherit 240 Hz
        // or 120 Hz from default_modes() onto the requested resolution.
        assert_eq!(
            advertised_modes(mode(2560, 1440, &[144_000]), &[])[0],
            mode(2560, 1440, &[144_000, 60_000, 120_000])
        );
        assert_eq!(
            advertised_modes(mode(2560, 1440, &[120_000]), &[])[0],
            mode(2560, 1440, &[120_000, 60_000])
        );
        assert_eq!(
            advertised_modes(mode(1920, 1080, &[60_000]), &[])[0],
            mode(1920, 1080, &[60_000])
        );
    }

    #[test]
    fn a_refused_vrr_rate_still_leaves_the_requested_resolution_settable() {
        // Issue #40: Windows 11 23H2 refused 4K at 1000 Hz, and with no other 4K rate the
        // display fell back to 1440p.
        let list = advertised_modes(mode(3840, 2160, &[1_000_000]), &[]);
        assert_eq!(
            list[0],
            mode(3840, 2160, &[1_000_000, 60_000, 120_000, 240_000, 480_000])
        );
        // A slower request offers nothing faster than itself.
        let list = advertised_modes(mode(3840, 2160, &[60_000]), &[]);
        assert_eq!(list[0], mode(3840, 2160, &[60_000]));
        let list = advertised_modes(mode(3840, 2160, &[144_000]), &[]);
        assert_eq!(list[0], mode(3840, 2160, &[144_000, 60_000, 120_000]));
    }

    #[test]
    fn the_union_stops_at_the_cap() {
        let mut full: Vec<_> = (0..MODE_LIST_CAP as u32)
            .map(|i| mode(640 + i, 480, &[60_000]))
            .collect();
        union_modes(&mut full, &[mode(3840, 2160, &[60_000])]);
        assert_eq!(full.len(), MODE_LIST_CAP);
        assert!(!full.contains(&mode(3840, 2160, &[60_000])));
        // Reaching the resolution cap must not discard a rate for an existing mode.
        union_modes(
            &mut full,
            &[mode(3840, 2160, &[60_000]), mode(640, 480, &[120_000])],
        );
        assert_eq!(full.len(), MODE_LIST_CAP);
        assert_eq!(full[0], mode(640, 480, &[60_000, 120_000]));

        // Per-resolution refresh rates also stop at RATE_LIST_CAP so fractional rates do not pile up.
        let history: Vec<u32> = (0..(RATE_LIST_CAP as u32 + 6))
            .map(|i| 59_000 + i * 10)
            .collect();
        let combined = advertised_modes(mode(1920, 1080, &[60_000]), &[mode(1920, 1080, &history)]);
        assert!(combined[0].refresh_mhz.len() <= RATE_LIST_CAP);
        assert_eq!(combined[0].refresh_mhz[0], 60_000);
    }

    #[test]
    fn refresh_rates_become_reduced_fractions() {
        assert_eq!(refresh_rational(60_000), (60, 1));
        assert_eq!(refresh_rational(480_000), (480, 1));
        assert_eq!(refresh_rational(59_940), (2997, 50));
        assert_eq!(refresh_rational(119_880), (2997, 25));
        assert_eq!(refresh_rational(0), (0, 1));
    }

    #[test]
    fn signal_info_matches_the_ddi_formula() {
        let m = signal_info(1920, 1080, 60_000, 0);
        assert_eq!(m.pixel_rate, 60 * 1920 * 1080);
        assert_eq!(m.h_sync, (60 * 1080, 1));
        assert_eq!(m.v_sync, (60, 1));
        assert_eq!(m.video_standard, 255);
        assert_eq!(
            signal_info(1920, 1080, 60_000, 1).video_standard,
            255 | (1 << 16)
        );
        let ntsc = signal_info(3840, 2160, 59_940, 1);
        assert_eq!(ntsc.v_sync, (2997, 50));
        assert_eq!(ntsc.h_sync, (2997 * 2160, 50));
        assert_eq!(ntsc.pixel_rate, 3840 * 2160 * 59_940 / 1000);
        let fast = signal_info(7680, 4320, 480_000, 1);
        assert_eq!(fast.pixel_rate, 7680 * 4320 * 480);
        assert!(fast.pixel_rate > u64::from(u32::MAX));
        // Saturates instead of overflowing inside an extern "C" mode DDI.
        assert_eq!(signal_info(1, u32::MAX, 1_000_000, 0).h_sync.0, u32::MAX);
    }

    #[test]
    fn valid_mode_takes_the_edges_and_rejects_the_rest() {
        assert!(valid_mode(1, 1, 1_000));
        assert!(valid_mode(16384, 16384, 1_000_000));
        assert!(valid_mode(1920, 1080, 480_000));
        for (w, h, r) in [
            (0, 1080, 60_000),
            (1920, 0, 60_000),
            (16385, 1080, 60_000),
            (1920, 1080, 999),
            (1920, 1080, 1_000_001),
        ] {
            assert!(!valid_mode(w, h, r), "{w}x{h}@{r}");
        }
    }

    #[test]
    fn ids_honour_the_preference_without_displacing_anyone() {
        // Free preferred id wins.
        assert_eq!(choose_id(&[(1, true), (2, false)], 7, false), Ok(7));
        // Held by the caller: next free, never the holder's id.
        assert_eq!(choose_id(&[(1, true), (2, true)], 2, true), Ok(3));
        // Held by another process: auto without `exact`, busy with it.
        assert_eq!(choose_id(&[(1, true), (2, false)], 2, false), Ok(3));
        assert_eq!(
            choose_id(&[(1, true), (2, false)], 2, true),
            Err(IdError::Busy)
        );
        // 0 and out-of-range preferences take the lowest free id, refilling gaps.
        assert_eq!(choose_id(&[(1, true), (3, true)], 0, true), Ok(2));
        assert_eq!(choose_id(&[], 16, false), Ok(1));
        let all: Vec<(u32, bool)> = (1..=15).map(|i| (i, true)).collect();
        assert_eq!(choose_id(&all, 0, false), Err(IdError::Full));
    }

    #[test]
    fn preferred_ids_stay_in_the_connector_range() {
        for stable in [0, 1, 14, 15, 0x6000_0000_0000_0000, u64::MAX] {
            let id = preferred_id(stable);
            assert!((1..=MAX_MONITOR_ID).contains(&id), "{stable:#x} -> {id}");
        }
        assert_eq!(preferred_id(15), 1);
    }

    #[test]
    fn session_container_guids_are_per_key_and_ours() {
        let tab = session_container_guid(0x1234_5678_9abc_def0);
        assert_eq!(tab, session_container_guid(0x1234_5678_9abc_def0));
        assert_ne!(tab, session_container_guid(0x1234_5678_9abc_def1));
        assert_ne!(tab, session_container_guid(0x1234_5679_9abc_def0));
        let (d1, d2, d3, d4) = tab;
        assert_eq!(d1, 0xd803_1c89 ^ 0x1234_5678);
        assert_eq!((d2, d3), (0xba11, 0x4ec5));
        assert_eq!(d4, [0x81, 0x04, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0]);
    }

    #[test]
    fn container_guids_are_unique_and_ours() {
        let all: Vec<_> = (1u32..=16).map(container_guid).collect();
        for (i, a) in all.iter().enumerate() {
            for b in &all[i + 1..] {
                assert_ne!(a, b);
            }
        }
        assert_eq!(
            container_guid(1),
            (
                0xd803_1c8a,
                0xba11,
                0x4ec5,
                [0x81, 0x04, 0x9b, 0x39, 0x0f, 0xa0, 0x00, 0x01]
            )
        );
    }
}
