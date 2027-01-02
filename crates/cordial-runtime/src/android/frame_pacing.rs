//! How evenly the engine presents, as opposed to how often: 120 frames evenly
//! spaced and 120 frames in pairs 16 ms apart have the same frame rate, so this
//! reports the distribution of intervals between presents.
//!
//! It runs on the engine's render thread inside `vkQueuePresentKHR`, so a frame
//! costs one clock read, a few relaxed atomics and what [`super::hitch`] reads, with
//! no allocation or lock.

use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// A few seconds at any plausible frame rate. Power of two so the index wraps
/// with a mask rather than a division.
const RING: usize = 1024;

static INTERVALS_US: [AtomicU32; RING] = [const { AtomicU32::new(0) }; RING];
static HEAD: AtomicUsize = AtomicUsize::new(0);
/// Nanoseconds, from the same monotonic base as every other reading here.
static LAST_NS: AtomicU64 = AtomicU64::new(0);

/// Frames in a row that each came [`IDLE_FRAME_US`] or more after the one before.
static IDLE_FRAMES: AtomicU32 = AtomicU32::new(0);

/// The engine presents once a second when nobody touches anything or the window
/// is hidden. Half of that, so an ordinary slow frame is not taken for it.
const IDLE_FRAME_US: u32 = 500_000;

/// Whether the engine has slowed itself to about a frame a second. Three frames in
/// a row, because one long gap is also what a freeze or a loading game looks like.
pub(super) fn engine_idle() -> bool {
    IDLE_FRAMES.load(Ordering::Relaxed) >= 3
}

fn note_idle(frames: &AtomicU32, us: u32) {
    // Only the presenting thread writes this.
    let run = if us >= IDLE_FRAME_US { frames.load(Ordering::Relaxed).saturating_add(1) } else { 0 };
    frames.store(run, Ordering::Relaxed);
}

/// Slow frames since the last [`take_hitches`]. The ring above holds 1024 frames
/// (17 s at 60 fps) and the health line is written every 30 s, so a hitch in the
/// rest of that window would reach no log.
static HITCHES: Hitches = Hitches::new();

struct Hitches {
    over_50ms: AtomicU32,
    over_100ms: AtomicU32,
    worst_us: AtomicU32,
    idle_gaps: AtomicU32,
    /// The interval before this one.
    previous_us: AtomicU32,
}

/// The engine's idle throttle presents once a second, which is not a stutter.
const IDLE_GAP_US: u32 = 500_000;
/// The throttle's own period, give or take a millisecond. Input just before
/// such a frame does not make it a stutter.
const THROTTLE_US: std::ops::RangeInclusive<u32> = 999_000..=1_001_000;

impl Hitches {
    const fn new() -> Self {
        Hitches {
            over_50ms: AtomicU32::new(0),
            over_100ms: AtomicU32::new(0),
            worst_us: AtomicU32::new(0),
            idle_gaps: AtomicU32::new(0),
            previous_us: AtomicU32::new(0),
        }
    }

    /// A hitch is a slow frame at least twice as long as the one before, so that
    /// a steady low rate (an idle page presents once per mouse move) is not one
    /// hitch per frame; p50 shows a steady rate.
    ///
    /// `active` is asked only about a gap long enough to be the throttle. A real
    /// freeze with no input looks the same from here and is counted as idle, so
    /// the line reports that count too, as it does for a frame of exactly
    /// [`THROTTLE_US`] with input. Whether this one was a hitch.
    fn note(&self, us: u32, active: impl FnOnce() -> bool) -> bool {
        let previous = self.previous_us.swap(us, Ordering::Relaxed);
        if us < 50_000 {
            return false;
        }
        if THROTTLE_US.contains(&us) || (us >= IDLE_GAP_US && !active()) {
            self.idle_gaps.fetch_add(1, Ordering::Relaxed);
            return false;
        }
        if us / 2 < previous {
            return false;
        }
        self.over_50ms.fetch_add(1, Ordering::Relaxed);
        if us >= 100_000 {
            self.over_100ms.fetch_add(1, Ordering::Relaxed);
        }
        self.worst_us.fetch_max(us, Ordering::Relaxed);
        true
    }

    fn take(&self) -> String {
        format!(
            "hitches over50ms={} over100ms={} worst={:.1}ms idle_gaps={}",
            self.over_50ms.swap(0, Ordering::Relaxed),
            self.over_100ms.swap(0, Ordering::Relaxed),
            self.worst_us.swap(0, Ordering::Relaxed) as f64 / 1000.0,
            self.idle_gaps.swap(0, Ordering::Relaxed),
        )
    }
}

/// Every slow frame since the last call and its cause, and start counting again. For the
/// health line only: a second caller would take its counts. `None` before the
/// first interval.
pub fn take_hitches() -> Option<String> {
    (HEAD.load(Ordering::Relaxed) > 0).then(|| {
        let (hitches, causes) = (HITCHES.take(), super::hitch::take_causes());
        if causes.is_empty() {
            hitches
        } else {
            format!("{hitches} causes{causes}")
        }
    })
}

/// How a whole game ran, for the play history. [`INTERVALS_US`] is its last few
/// seconds.
static SESSION: Session = Session::new();

/// Long enough for the hitches of a game loading to be over.
const SETTLE_NS: u64 = 10_000_000_000;

/// A hidden window presents nothing, and the first frame after it is a gap as
/// long as it was hidden. Input does not tell that from a freeze: Alt+Tab
/// leaves Alt held until the window has the keyboard again.
const HIDDEN_GAP_US: u32 = 5_000_000;

struct Session {
    /// Frames before this are not counted. After a game they still are, until
    /// the next one starts the count again.
    from_ns: AtomicU64,
    total_us: AtomicU64,
    /// How many frames took this many tenths of a millisecond. The last one also
    /// has every slower frame.
    frames: [AtomicU32; 2500],
}

impl Session {
    const fn new() -> Self {
        Session {
            from_ns: AtomicU64::new(u64::MAX),
            total_us: AtomicU64::new(0),
            frames: [const { AtomicU32::new(0) }; 2500],
        }
    }

    fn restart(&self, from_ns: u64) {
        self.from_ns.store(u64::MAX, Ordering::Relaxed);
        self.total_us.store(0, Ordering::Relaxed);
        self.frames.iter().for_each(|n| n.store(0, Ordering::Relaxed));
        self.from_ns.store(from_ns, Ordering::Relaxed);
    }

    fn note(&self, now_ns: u64, us: u32, active: impl FnOnce() -> bool) {
        let away = us >= HIDDEN_GAP_US || (us >= IDLE_GAP_US && !active());
        if away || now_ns < self.from_ns.load(Ordering::Relaxed) {
            return;
        }
        self.total_us.fetch_add(u64::from(us), Ordering::Relaxed);
        self.frames[(us as usize / 100).min(self.frames.len() - 1)].fetch_add(1, Ordering::Relaxed);
    }

    fn fps(&self) -> Option<(u32, u32)> {
        let frames: Vec<u64> = self.frames.iter().map(|n| n.load(Ordering::Relaxed).into()).collect();
        let (n, total_us) = (frames.iter().sum::<u64>(), self.total_us.load(Ordering::Relaxed));
        if n < 300 || total_us == 0 {
            return None;
        }
        let mut slower = 0;
        let low = frames.iter().rposition(|count| {
            slower += count;
            slower * 100 >= n
        })?;
        Some(((n as f64 * 1e6 / total_us as f64).round() as u32, (1e4 / (low as f64 + 0.5)).round() as u32))
    }
}

/// A game was joined: count its frames from here.
pub fn count_session() {
    SESSION.restart(now_ns() + SETTLE_NS);
}

/// The average rate of the game being played and its 1% low, the rate that 99 of
/// 100 frames kept up with. Frames the engine held back because nobody touched
/// anything, and gaps of five seconds or more, are in neither. `None` for a few
/// seconds of play.
pub fn session_fps() -> Option<(u32, u32)> {
    SESSION.fps()
}

pub(super) fn now_ns() -> u64 {
    static BASE: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();
    let base = BASE.get_or_init(std::time::Instant::now);
    base.elapsed().as_nanos() as u64
}

/// When the last frame went out, zero before the first.
pub(super) fn last_ns() -> u64 {
    LAST_NS.load(Ordering::Relaxed)
}

/// The last finished frame interval.
pub(super) fn previous_us() -> u32 {
    HITCHES.previous_us.load(Ordering::Relaxed)
}

/// Called once per `vkQueuePresentKHR` or `eglSwapBuffers`, before it is forwarded.
pub fn record_present() {
    let now = now_ns();
    let last = LAST_NS.swap(now, Ordering::Relaxed);
    let frame = super::hitch::end_frame(now, last);
    if last == 0 || now <= last {
        return;
    }
    // Saturating rather than wrapping: a gap of more than about an hour is a
    // suspended session, and recording it as a small number would be a lie in
    // the direction that hides a stall.
    let us = ((now - last) / 1_000).min(u32::MAX as u64) as u32;
    let slot = HEAD.fetch_add(1, Ordering::Relaxed) & (RING - 1);
    INTERVALS_US[slot].store(us, Ordering::Relaxed);
    note_idle(&IDLE_FRAMES, us);
    // Input just before the gap or during it. The throttle engages some time
    // after the last mouse move, so its first gap starts later than this.
    let active = || super::input::recently_active(std::time::Duration::from_micros(u64::from(us) + 250_000));
    super::hitch::report_long(us, frame);
    if HITCHES.note(us, active) {
        super::hitch::report(now, last, us, frame);
    }
    SESSION.note(now, us, active);
}

/// The distribution of the last few seconds of frame intervals, or `None` until
/// enough frames have gone out for a percentile to mean anything.
pub fn summary() -> Option<String> {
    let seen = HEAD.load(Ordering::Relaxed);
    if seen < 32 {
        return None;
    }
    let n = seen.min(RING);
    let mut v: Vec<u32> = (0..n).map(|i| INTERVALS_US[i].load(Ordering::Relaxed)).collect();
    v.retain(|&x| x > 0);
    if v.len() < 32 {
        return None;
    }
    v.sort_unstable();
    let at = |q: f64| -> f64 {
        let i = ((v.len() - 1) as f64 * q).round() as usize;
        v[i] as f64 / 1000.0
    };
    let p50 = at(0.50);
    // The rate everyone quotes, derived from the median interval rather than
    // from a count over a window, so a stall cannot average itself away.
    let fps = if p50 > 0.0 { 1000.0 / p50 } else { 0.0 };
    Some(format!(
        "frames n={} p50={:.1}ms p95={:.1}ms p99={:.1}ms max={:.1}ms median_fps={:.0}",
        v.len(),
        p50,
        at(0.95),
        at(0.99),
        v[v.len() - 1] as f64 / 1000.0,
        fps
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_session_is_averaged_without_its_loading_or_idle_frames() {
        let s = Session::new();
        s.note(5, 16_667, || true);
        s.restart(100);
        s.note(99, 400_000, || true);
        for _ in 0..299 {
            s.note(100, 10_000, || true);
        }
        assert_eq!(s.fps(), None, "too few to say anything");
        for _ in 0..690 {
            s.note(100, 10_000, || true);
        }
        s.note(100, 1_000_000, || false);
        s.note(100, 600_000_000, || true);
        assert_eq!(s.fps(), Some((100, 100)));
        // Eleven of a thousand, so the 1% low is theirs and the average hardly moves.
        for _ in 0..11 {
            s.note(100, 40_000, || true);
        }
        assert_eq!(s.fps(), Some((97, 25)));
        s.restart(100);
        assert_eq!(s.fps(), None);
    }

    #[test]
    fn the_engine_is_idle_after_three_slow_frames_and_busy_after_one_quick_one() {
        let frames = AtomicU32::new(0);
        let run = |gaps: &[u32]| {
            gaps.iter().for_each(|&us| note_idle(&frames, us));
            frames.load(Ordering::Relaxed)
        };
        assert_eq!(run(&[16_667, 1_000_000, 1_000_000]), 2, "a stall or two while loading");
        assert_eq!(run(&[1_000_000]), 3);
        assert_eq!(run(&[16_667]), 0, "the first quick frame ends it");
        assert_eq!(run(&[400_000; 9]), 0, "a very slow game is not idle");
    }

    #[test]
    fn the_throttles_second_is_not_a_hitch_but_a_freeze_near_it_is() {
        let h = Hitches::new();
        for us in [999_000, 1_000_000, 1_001_000] {
            h.note(16_667, || true);
            assert!(!h.note(us, || true), "{us}");
        }
        for us in [998_999, 1_001_001, 5_000_000] {
            h.note(16_667, || true);
            assert!(h.note(us, || true), "{us}");
        }
        assert_eq!(h.take(), "hitches over50ms=3 over100ms=3 worst=5000.0ms idle_gaps=3");
    }

    #[test]
    fn hitches_are_counted_once_and_idle_frames_are_not_hitches() {
        let h = Hitches::new();
        h.note(16_667, || panic!("asked about an ordinary frame"));
        h.note(60_000, || panic!("asked about a gap too short to be the throttle"));
        h.note(212_000, || false);
        h.note(16_667, || panic!("asked about an ordinary frame"));
        // The same long gap, once while playing and once while idle.
        h.note(900_000, || true);
        h.note(900_000, || false);
        assert_eq!(h.take(), "hitches over50ms=3 over100ms=2 worst=900.0ms idle_gaps=1");
        // A steady ten frames a second is one change of pace, not a hitch each.
        h.note(16_667, || true);
        for _ in 0..100 {
            h.note(100_000, || true);
        }
        assert_eq!(h.take(), "hitches over50ms=1 over100ms=1 worst=100.0ms idle_gaps=0");
        // The next window starts empty.
        assert_eq!(h.take(), "hitches over50ms=0 over100ms=0 worst=0.0ms idle_gaps=0");
    }
}
