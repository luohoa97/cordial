//! What Cordial tells the engine about the display's refresh:
//!
//! ```text
//! nativePassSupportedRefreshRates([F)V     every rate it may be asked to run at
//! nativePassCurrentDisplayRefreshRate(F)V  the one in force now
//! ```
//!
//! `bin/cordial-run/`'s `wire_refresh_rate` calls both at startup, and again when the
//! window changes monitor, a monitor changes mode, or one is added or removed.
//! Telling the engine does not change its frame rate, which follows its scheduler
//! target (ADR-044). The two-monitor path has been run on sway alone.
//!
//! **Supported** is the union across every output, so it does not shrink as the
//! window crosses a boundary; **current** is the fastest output the engine's canvas
//! is on, since a target too low stutters on that one and one too high only draws
//! frames the slower one drops. On X11 there is no canvas, so no output is marked
//! and the first listed stands for it: a mode change there is followed, a move
//! between monitors is not.

/// The rate last told to the engine, in hundredths of a hertz; zero is never.
/// `flags.rs` reads it, because telling the engine the rate does not make it run
/// at it: the frame-rate layer has to ask.
static ANNOUNCED_CENTIHZ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Whether a rate above 60 has been announced in this run.
static RAISED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether the engine may be holding a target from a faster display.
pub fn target_raised() -> bool {
    RAISED.load(std::sync::atomic::Ordering::Relaxed)
}

/// Records the rate just announced to the engine.
pub fn note_announced(hz: f32) {
    if target_fps_for(Some(hz)).is_some() {
        RAISED.store(true, std::sync::atomic::Ordering::Relaxed);
    }
    let centi = (hz * 100.0).round().clamp(0.0, u32::MAX as f32) as u32;
    ANNOUNCED_CENTIHZ.store(centi, std::sync::atomic::Ordering::Relaxed);
}

/// The rate last announced, or `None` before the first announcement.
pub fn announced() -> Option<f32> {
    match ANNOUNCED_CENTIHZ.load(std::sync::atomic::Ordering::Relaxed) {
        0 => None,
        centi => Some(centi as f32 / 100.0),
    }
}

/// The scheduler target for "follow the display": the rounded rate when above the
/// engine's own 60, else nothing.
pub fn target_fps_for(hz: Option<f32>) -> Option<u32> {
    let hz = hz.filter(|hz| plausible(*hz))?;
    let fps = hz.round() as u32;
    (fps > 60).then_some(fps)
}

/// One output, as much of it as this decision needs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Output {
    /// Refresh in hertz. GDK reports millihertz; convert before constructing.
    pub hz: f32,
    /// Whether the window is on this one.
    pub current: bool,
}

/// Rates below this are a bug in the source: GDK says 0 for an unknown mode,
/// which to the engine means no frames.
const MIN_PLAUSIBLE_HZ: f32 = 20.0;

/// Rates above this are not a display mode.
const MAX_PLAUSIBLE_HZ: f32 = 1000.0;

fn plausible(hz: f32) -> bool {
    hz.is_finite() && (MIN_PLAUSIBLE_HZ..=MAX_PLAUSIBLE_HZ).contains(&hz)
}

/// Every rate worth offering, ascending and deduplicated at a hundredth of a
/// hertz, which keeps 59.94 and 60 apart.
pub fn supported_from(outputs: &[Output]) -> Vec<f32> {
    let mut rates: Vec<f32> = outputs.iter().map(|o| o.hz).filter(|hz| plausible(*hz)).collect();
    rates.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    rates.dedup_by(|a, b| (*a - *b).abs() < 0.01);
    rates
}

/// The rate to report as in force. `None` means say nothing, never 0.
pub fn current_for(outputs: &[Output]) -> Option<f32> {
    let plausible_hz = |o: &Output| Some(o.hz).filter(|hz| plausible(*hz));
    outputs
        .iter()
        .filter(|o| o.current)
        .filter_map(plausible_hz)
        .max_by(f32::total_cmp)
        .or_else(|| outputs.iter().find_map(plausible_hz))
}

/// GDK reports millihertz; its unknown, 0, is rejected by [`plausible`].
pub fn hz_from_millihertz(mhz: i32) -> f32 {
    mhz as f32 / 1000.0
}

/// Whether a change is worth telling the engine about, since monitor
/// notifications fire for much more than a rate change.
pub fn worth_announcing(previous: Option<f32>, now: Option<f32>) -> bool {
    match (previous, now) {
        (Some(a), Some(b)) => (a - b).abs() >= 0.01,
        (None, Some(_)) => true,
        // Losing the rate is not news: the engine keeps running at whatever it
        // last had, and there is no float that means "I no longer know".
        (_, None) => false,
    }
}

/// The rate to announce now that `previous` is in force, or `None` for no news.
///
/// `tracked`: the window's monitor is known, so being on no output means it is
/// hidden or between outputs, and the last rate stands rather than the first listed.
pub fn to_announce(previous: Option<f32>, outputs: &[Output], tracked: bool) -> Option<f32> {
    if tracked && previous.is_some() && !outputs.iter().any(|o| o.current && plausible(o.hz)) {
        return None;
    }
    let now = current_for(outputs);
    now.filter(|_| worth_announcing(previous, now))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn following_the_display_asks_for_its_rate_only_above_sixty() {
        assert_eq!(target_fps_for(Some(120.0)), Some(120));
        assert_eq!(target_fps_for(Some(119.88)), Some(120), "NTSC-style rates round to the mode's name");
        assert_eq!(target_fps_for(Some(143.98)), Some(144));
        assert_eq!(target_fps_for(Some(60.0)), None, "the engine already runs at 60");
        assert_eq!(target_fps_for(Some(59.94)), None);
        assert_eq!(target_fps_for(Some(50.0)), None);
        assert_eq!(target_fps_for(Some(0.0)), None, "GDK's unknown is not a display");
        assert_eq!(target_fps_for(None), None);
    }

    fn out(hz: f32, current: bool) -> Output {
        Output { hz, current }
    }

    #[test]
    fn supported_is_the_union_across_every_output() {
        let outs = [out(60.0, true), out(144.0, false), out(120.0, false)];
        assert_eq!(supported_from(&outs), vec![60.0, 120.0, 144.0]);
    }

    #[test]
    fn two_identical_monitors_offer_one_rate() {
        assert_eq!(supported_from(&[out(60.0, true), out(60.0, false)]), vec![60.0]);
    }

    /// 59.94 and 60.0 are different modes and must not be merged. This is why
    /// the comparison is a hundredth of a hertz rather than a whole one.
    #[test]
    fn a_ntsc_rate_is_not_merged_with_sixty() {
        let r = supported_from(&[out(59.94, true), out(60.0, false)]);
        assert_eq!(r.len(), 2, "{r:?}");
    }

    /// An output the window is not on never counts, however fast.
    #[test]
    fn only_an_output_the_window_is_on_is_reported() {
        let outs = [out(60.0, false), out(144.0, true)];
        assert_eq!(current_for(&outs), Some(144.0));
        // ...and both rates stay on offer, because the window can be dragged
        // wholly onto either.
        assert_eq!(supported_from(&outs), vec![60.0, 144.0]);
    }

    /// The engine takes one float, and a window can be on two outputs at once.
    #[test]
    fn a_window_on_two_outputs_reports_the_faster_whichever_is_listed_first() {
        assert_eq!(current_for(&[out(60.0, true), out(144.0, true)]), Some(144.0));
        assert_eq!(current_for(&[out(144.0, true), out(60.0, true)]), Some(144.0));
    }

    /// GDK says 0 for an output whose mode it cannot read. Zero is not a slow
    /// display, and passing it on would tell the engine to stop.
    #[test]
    fn an_unknown_mode_is_dropped_rather_than_reported_as_zero() {
        assert_eq!(supported_from(&[out(0.0, true), out(60.0, false)]), vec![60.0]);
        assert_eq!(current_for(&[out(0.0, true), out(60.0, false)]), Some(60.0));
        assert_eq!(current_for(&[out(0.0, true)]), None);
    }

    #[test]
    fn nonsense_rates_do_not_reach_the_engine() {
        assert!(supported_from(&[out(f32::NAN, true), out(-60.0, false), out(5000.0, false)]).is_empty());
    }

    #[test]
    fn millihertz_converts_and_an_unknown_mode_stays_unknown() {
        assert_eq!(hz_from_millihertz(60000), 60.0);
        assert_eq!(hz_from_millihertz(59940), 59.94);
        assert!(!plausible(hz_from_millihertz(0)));
    }

    #[test]
    fn a_tracked_window_on_no_output_keeps_the_last_rate() {
        let nowhere = [out(60.0, false), out(144.0, false)];
        assert_eq!(to_announce(Some(144.0), &nowhere, true), None, "hidden, not moved");
        assert_eq!(to_announce(None, &nowhere, true), Some(60.0), "at startup something has to be said");
        assert_eq!(to_announce(Some(144.0), &nowhere, false), Some(60.0), "X11 follows the first listed");
        let moved = [out(60.0, true), out(144.0, false)];
        assert_eq!(to_announce(Some(144.0), &moved, true), Some(60.0));
        assert_eq!(to_announce(Some(60.0), &moved, true), None);
    }

    #[test]
    fn only_a_real_change_is_announced() {
        assert!(worth_announcing(None, Some(60.0)));
        assert!(worth_announcing(Some(60.0), Some(144.0)));
        assert!(!worth_announcing(Some(60.0), Some(60.0)));
        // A scale-factor notification that leaves 59.94 alone must not fire.
        assert!(!worth_announcing(Some(59.94), Some(59.94)));
        // 59.94 against 60.0 is a real change and must fire.
        assert!(worth_announcing(Some(59.94), Some(60.0)));
        // Losing the rate tells the engine nothing it can use.
        assert!(!worth_announcing(Some(60.0), None));
    }
}
