//! Hold a frame that is ready early until its slot. The engine finishes frames a
//! millisecond or so either side of an even beat, and this sends them on the
//! beat. An even frame is a later one, by about half the longest hold. ADR-086
//! has the measurements.
//!
//! The wait is on the thread that presents: another thread would need every queue
//! submit, acquire and wait-idle locked against it. So an engine with no time to
//! spare would lose up to a sixth of its frame rate, and by default frames are
//! held only while [`Spare`] finds some. `CORDIAL_FRAME_SPACING` overrides that.

use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const ENV: &str = "CORDIAL_FRAME_SPACING";
const MAX_MS: f64 = 8.0;
/// The longest hold when nothing is set.
const AUTO_MS: f64 = 4.0;

/// Frames the beat is measured over, about two seconds at 60 fps.
const WINDOW: usize = 128;
/// How far the beat moves towards each frame. Higher follows the jitter.
const FOLLOW: f64 = 0.02;
/// Longer than this is a freeze or the idle throttle, not a frame.
const GAP_MS: f64 = 100.0;
/// How long the engine is watched before each decision to hold or not.
const JUDGE_MS: f64 = 1000.0;
/// Holding starts at this many times the time to spare that it needs to go on,
/// so that an engine near the edge does not switch back and forth.
const START: f64 = 1.5;
/// Holding stops for [`REST`] decisions when the beat is this many times as long
/// as when it began: the time looked spare and was not, as when this thread waits
/// for Roblox's other threads.
const SLOWER: f64 = 1.02;
const REST: u32 = 10;

/// `switch framespacing off` on the development control socket sends frames as
/// they come again, to compare both inside one game (ADR-019).
pub static HOLD: AtomicBool = AtomicBool::new(true);

/// Why [`HOLD`] would change nothing in this run.
pub fn inert() -> Option<&'static str> {
    let mode = configured(std::env::var(ENV).ok().as_deref()).0;
    (mode == Mode::Off).then_some("CORDIAL_FRAME_SPACING=0 is set")
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    Off,
    /// Hold for up to [`AUTO_MS`] while there is time to spare.
    Auto,
    /// Hold for up to this long, whatever it costs.
    Always(f64),
}

thread_local! {
    static BLOCKED: Cell<Duration> = const { Cell::new(Duration::ZERO) };
}

/// Run a Vulkan call that can wait for the graphics card or the screen. That
/// time is not to spare: the card or the screen is the limit then.
pub fn blocking<T>(call: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let result = call();
    BLOCKED.set(BLOCKED.get() + start.elapsed());
    result
}

/// Milliseconds this thread has worked, waited for a processor or been blocked in
/// Vulkan since it started. What is left is waiting for the frame limit, for other
/// threads, or our own hold.
fn used_ms() -> Option<f64> {
    let stat = std::fs::read_to_string("/proc/thread-self/schedstat").ok()?;
    let mut ns = stat.split_whitespace().map(|n| n.parse::<f64>().ok());
    Some((ns.next()?? + ns.next()??) / 1e6 + BLOCKED.get().as_secs_f64() * 1000.0)
}

/// Whether the engine has the time that holding its frames takes.
#[derive(Default)]
struct Spare {
    /// When this stretch began, and [`used_ms`] then.
    start: Option<(f64, f64)>,
    last: f64,
    /// The beat when frames were last not held.
    unheld: f64,
    rest: u32,
    holding: bool,
}

impl Spare {
    /// Whether to hold this frame. Called for every one.
    fn check(&mut self, now: f64, spacer: &Spacer, used: impl FnOnce() -> Option<f64>) -> bool {
        // Nothing before a freeze says how the frames after it will go.
        let froze = now - std::mem::replace(&mut self.last, now) >= GAP_MS;
        if froze {
            self.holding = false;
        }
        let Some((start, before)) = self.start.filter(|_| !froze) else {
            self.start = used().map(|used| (now, used));
            return false;
        };
        if now - start < JUDGE_MS || spacer.period == 0.0 {
            return self.holding;
        }
        let used = used();
        self.start = used.map(|used| (now, used));
        let spare = used.map_or(0.0, |used| 1.0 - (used - before) / (now - start));
        // The longest hold as a share of a frame. A frame with more than that to
        // spare is not lengthened, and our own hold alone never looks like enough.
        let longest = (spacer.max_hold / spacer.period).min(0.25);
        self.rest = self.rest.saturating_sub(1);
        if !self.holding {
            self.unheld = spacer.period;
        } else if spacer.period > self.unheld * SLOWER {
            self.rest = REST;
        }
        let hold = self.rest == 0 && spare > longest * if self.holding { 1.0 } else { START };
        tracing::trace!(target: "vulkan", "frame spacing: {:.0}% to spare, {:.0}% needed, holding {hold}", spare * 100.0, longest * 100.0);
        self.holding = hold;
        hold
    }
}

/// Times are milliseconds from any fixed point.
struct Spacer {
    max_hold: f64,
    /// Zero until the first window is full; nothing is held before that.
    period: f64,
    expected: f64,
    last: Option<f64>,
    window: [f64; WINDOW],
    filled: usize,
}

impl Spacer {
    fn new(max_hold: f64) -> Self {
        Spacer { max_hold, period: 0.0, expected: 0.0, last: None, window: [0.0; WINDOW], filled: 0 }
    }

    fn measure(&mut self, interval: f64) {
        if interval >= GAP_MS {
            return;
        }
        self.window[self.filled] = interval;
        self.filled += 1;
        if self.filled < WINDOW {
            return;
        }
        self.filled = 0;
        self.window.sort_unstable_by(f64::total_cmp);
        let median = self.window[WINDOW / 2];
        // The mean, because the median of jittery frames is off by enough to
        // walk the beat away from them; without the outliers, which are hitches.
        let near = self.window.iter().filter(|&&x| x > 0.75 * median && x < 1.25 * median);
        let (sum, n) = near.fold((0.0, 0u32), |(sum, n), x| (sum + x, n + 1));
        // Taken every time, however small the change: a beat 0.2% short makes
        // every frame look late, and then none is held.
        self.period = if n > 0 { sum / f64::from(n) } else { median };
    }

    /// When a frame that is ready at `now` should go. Never before `now`, and
    /// never more than `max_hold` or a quarter of a frame after it.
    fn release(&mut self, now: f64) -> f64 {
        if let Some(last) = self.last.replace(now) {
            self.measure(now - last);
        }
        if self.period == 0.0 {
            self.expected = now;
            return now;
        }
        let half = self.max_hold.min(self.period / 4.0) / 2.0;
        // Clamped, so a freeze moves the beat instead of being caught up with,
        // and a frame that is late by more than `half` is sent at once.
        let error = (now - (self.expected + self.period)).clamp(-half, half);
        self.expected = now - error * (1.0 - FOLLOW);
        if error >= half {
            return now;
        }
        (self.expected + half).clamp(now, now + 2.0 * half)
    }
}

fn configured(value: Option<&str>) -> (Mode, Option<String>) {
    let Some(text) = value.map(str::trim).filter(|t| !t.is_empty() && *t != "auto") else { return (Mode::Auto, None) };
    match text.parse::<f64>() {
        Ok(0.0) => (Mode::Off, None),
        Ok(ms) if (0.0..=MAX_MS).contains(&ms) => (Mode::Always(ms), None),
        _ => {
            let complaint =
                format!("{ENV}={text:?} is not auto or a number of milliseconds from 0 to {MAX_MS}; ignored");
            (Mode::Auto, Some(complaint))
        }
    }
}

/// Wait until this frame's slot. Called on the presenting thread, before the
/// present is counted, so the health line reports the spacing that went out.
pub fn wait() {
    /// Times count from the instant. Without a [`Spare`], frames are always held.
    type State = (Instant, Mutex<(Spacer, Option<Spare>)>);
    static SPACER: OnceLock<Option<State>> = OnceLock::new();
    let spacer = SPACER.get_or_init(|| {
        let (mode, complaint) = configured(std::env::var(ENV).ok().as_deref());
        if let Some(complaint) = complaint {
            tracing::warn!(target: "vulkan", "{complaint}");
        }
        let (ms, spare) = match mode {
            Mode::Off => return None,
            Mode::Auto => (AUTO_MS, Some(Spare::default())),
            Mode::Always(ms) => {
                tracing::info!(target: "vulkan", "{ENV}={ms}: early frames are held for up to {ms} ms");
                (ms, None)
            }
        };
        Some((Instant::now(), Mutex::new((Spacer::new(ms), spare))))
    });
    let Some((base, spacer)) = spacer else { return };
    if !HOLD.load(Ordering::Relaxed) {
        return;
    }
    let now = base.elapsed().as_secs_f64() * 1000.0;
    let at = {
        let mut state = spacer.lock().unwrap_or_else(|e| e.into_inner());
        let (spacer, spare) = &mut *state;
        let at = spacer.release(now);
        let hold = spare.as_mut().is_none_or(|spare| spare.check(now, spacer, used_ms));
        if hold {
            at
        } else {
            now
        }
    };
    if at > now {
        std::thread::sleep(Duration::from_secs_f64((at - now) / 1000.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Present times of an engine with a frame limit of `cap(i)` ms and `work`
    /// ms of work a frame, which cannot start a frame while one is held.
    fn run(max_hold: f64, cap: impl Fn(u32) -> f64, work: f64, frames: u32) -> Vec<f64> {
        let mut spacer = Spacer::new(max_hold);
        let (mut start, mut seed) = (0.0f64, 1u32);
        (0..frames)
            .map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let ready = start + work + 2.0 * f64::from(seed >> 16) / 65536.0;
                let sent = if max_hold > 0.0 { spacer.release(ready) } else { ready };
                assert!(sent >= ready && sent <= ready + max_hold + 1e-9, "held {} ms", sent - ready);
                start = (start + cap(i)).max(sent);
                sent
            })
            .collect()
    }

    /// Mean frame time, and mean change from one frame time to the next.
    fn score(sent: &[f64]) -> (f64, f64) {
        let gaps: Vec<f64> = sent.windows(2).map(|w| w[1] - w[0]).collect();
        let change = gaps.windows(2).map(|w| (w[1] - w[0]).abs()).sum::<f64>() / (gaps.len() - 1) as f64;
        (gaps.iter().sum::<f64>() / gaps.len() as f64, change)
    }

    #[test]
    fn frames_get_more_even_and_the_rate_stays() {
        let cap = |_| 1000.0 / 60.0;
        let (off, on) = (score(&run(0.0, cap, 5.0, 6000)[3000..]), score(&run(4.0, cap, 5.0, 6000)[3000..]));
        assert!(on.1 < off.1 / 4.0, "change {} to {}", off.1, on.1);
        assert!((on.0 / off.0 - 1.0).abs() < 0.001, "frame time {} to {}", off.0, on.0);
    }

    #[test]
    fn an_engine_with_no_time_to_spare_loses_at_most_half_the_hold_a_frame() {
        // Our delay is in what the beat is measured from, so this would grow
        // with every window if the two fed each other.
        let mean = |sent: &[f64]| score(&sent[sent.len() - 3000..]).0;
        let (off, on) = (mean(&run(0.0, |_| 0.0, 16.0, 6000)), mean(&run(4.0, |_| 0.0, 16.0, 60_000)));
        assert!(on < off + 2.1, "frame time {off} to {on}");
    }

    #[test]
    fn a_beat_measured_while_loading_is_corrected() {
        for wrong in [0.99, 1.01] {
            let cap = |i| if i < 400 { wrong * 1000.0 / 60.0 } else { 1000.0 / 60.0 };
            let (off, on) = (score(&run(0.0, cap, 5.0, 6000)[3000..]), score(&run(4.0, cap, 5.0, 6000)[3000..]));
            assert!(on.1 < off.1 / 4.0, "change {} to {}", off.1, on.1);
        }
    }

    #[test]
    fn a_raised_frame_limit_is_reached() {
        let cap = |i| if i < 2000 { 1000.0 / 60.0 } else { 1000.0 / 240.0 };
        let (off, on) = (score(&run(0.0, cap, 2.0, 6000)[3000..]), score(&run(4.0, cap, 2.0, 6000)[3000..]));
        assert!(on.0 < off.0 * 1.02, "frame time {} to {}", off.0, on.0);
    }

    #[test]
    fn a_late_frame_goes_at_once() {
        let mut spacer = Spacer::new(4.0);
        (0..300).for_each(|i| {
            spacer.release(f64::from(i) * 16.0);
        });
        assert!((spacer.release(300.0 * 16.0) - 300.0 * 16.0 - 2.0).abs() < 0.01);
        assert_eq!(spacer.release(301.0 * 16.0 + 90.0), 301.0 * 16.0 + 90.0);
    }

    /// What one frame costs the engine: time to work, to wait for the graphics
    /// card, and to wait for its other threads, which looks spare.
    type Cost = (f64, f64, f64);

    /// Present times with the hold decided by [`Spare`], or never held if not
    /// `on`, how many frames were held, and how often that changed. Work varies by
    /// a tenth either way.
    fn automatic(on: bool, cap: f64, cost: impl Fn(u32) -> Cost, frames: u32) -> (Vec<f64>, usize, usize) {
        let (mut spacer, mut spare) = (Spacer::new(AUTO_MS), Spare::default());
        let (mut start, mut used, mut seed) = (0.0f64, 0.0, 1u32);
        let (mut held, mut changes, mut was) = (0, 0, false);
        let sent = (0..frames)
            .map(|i| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let (work, card, threads) = cost(i);
                let busy = work * (0.9 + 0.2 * f64::from(seed >> 16) / 65536.0) + card;
                used += busy;
                let ready = start + busy + threads;
                let slot = spacer.release(ready);
                let hold = on && spare.check(ready, &spacer, || Some(used));
                held += usize::from(hold);
                changes += usize::from(hold != std::mem::replace(&mut was, hold));
                let sent = if hold { slot } else { ready };
                start = (start + cap).max(sent);
                sent
            })
            .collect();
        (sent, held, changes)
    }

    #[test]
    fn automatic_holds_at_a_limit_with_time_to_spare() {
        for (cap, work) in [(1000.0 / 60.0, 8.0), (1000.0 / 144.0, 3.5), (1000.0 / 240.0, 2.0)] {
            let (off, _, _) = automatic(false, cap, |_| (work, 0.0, 0.0), 6000);
            let (on, held, changes) = automatic(true, cap, |_| (work, 0.0, 0.0), 6000);
            let (off, on) = (score(&off[3000..]), score(&on[3000..]));
            assert!(on.1 < off.1 / 2.0, "change {} to {} at {cap}", off.1, on.1);
            assert!((on.0 / off.0 - 1.0).abs() < 0.001, "frame time {} to {}", off.0, on.0);
            assert!(held > 5000 && changes == 1, "{held} held, {changes} changes");
        }
    }

    #[test]
    fn automatic_never_holds_without_time_to_spare() {
        // Limited by the processor, by the graphics card, and only just at the limit.
        for (cap, cost) in [
            (0.0, (16.0, 0.0, 0.0)),
            (0.0, (1.1, 0.0, 0.0)),
            (0.0, (6.0, 10.0, 0.0)),
            (5.78, (5.4, 0.0, 0.0)),
            (16.7, (4.0, 12.0, 0.0)),
        ] {
            let (off, _, _) = automatic(false, cap, |_| cost, 6000);
            let (on, held, _) = automatic(true, cap, |_| cost, 6000);
            assert!(held == 0 && on == off, "{held} held at {cap} with {cost:?}");
        }
    }

    #[test]
    fn automatic_follows_a_scene_that_gets_heavier() {
        let cost = |i| if i < 3000 { (6.0, 0.0, 0.0) } else { (18.0, 0.0, 0.0) };
        let (sent, held, changes) = automatic(true, 1000.0 / 60.0, cost, 6000);
        // Off again within two decisions, about a hundred frames.
        assert!((2800..3130).contains(&held) && changes == 2, "{held} held, {changes} changes");
        let (off, _, _) = automatic(false, 1000.0 / 60.0, cost, 6000);
        assert!((score(&sent[3200..]).0 / score(&off[3200..]).0 - 1.0).abs() < 0.001);
    }

    #[test]
    fn automatic_does_not_flicker_near_the_edge() {
        // Between 25 and 35% to spare, where 24% is needed to go on and 36% to start.
        let cost = |i: u32| if i < 1000 { (6.0, 0.0, 0.0) } else { ([12.4, 10.9][(i / 200 % 2) as usize], 0.0, 0.0) };
        let (_, _, changes) = automatic(true, 1000.0 / 60.0, cost, 20_000);
        assert_eq!(changes, 1);
    }

    #[test]
    fn automatic_gives_up_when_other_threads_are_the_limit() {
        for cost in [(6.0, 0.0, 10.0), (2.0, 0.0, 3.0)] {
            let (off, _, _) = automatic(false, 0.0, |_| cost, 20_000);
            let (on, held, _) = automatic(true, 0.0, |_| cost, 20_000);
            let (off, on) = (score(&off).0, score(&on).0);
            assert!(held > 0 && on < off * 1.02, "frame time {off} to {on}, {held} held");
        }
    }

    #[test]
    fn a_freeze_or_unknown_time_stops_the_hold() {
        let spacer = Spacer { period: 16.0, ..Spacer::new(4.0) };
        let mut spare = Spare::default();
        let mut hold = false;
        (0..300).for_each(|i| hold = spare.check(f64::from(i) * 16.0, &spacer, || Some(f64::from(i) * 4.0)));
        assert!(hold);
        assert!(!spare.check(300.0 * 16.0 + 500.0, &spacer, || Some(1200.0)));
        let mut blind = Spare::default();
        assert!((0..300).all(|i| !blind.check(f64::from(i) * 16.0, &spacer, || None)));
    }

    #[test]
    fn this_thread_can_see_what_it_used() {
        let before = used_ms().unwrap();
        blocking(|| std::thread::sleep(Duration::from_millis(20)));
        let after = used_ms().unwrap();
        assert!((20.0..200.0).contains(&(after - before)), "{before} to {after}");
    }

    #[test]
    fn the_variable_overrides_automatic() {
        for auto in [None, Some(""), Some("auto")] {
            assert_eq!(configured(auto), (Mode::Auto, None));
        }
        assert_eq!(configured(Some("0")), (Mode::Off, None));
        assert_eq!(configured(Some(" 2.5 ")), (Mode::Always(2.5), None));
        for bad in ["on", "-1", "9", "NaN", "inf"] {
            let (mode, complaint) = configured(Some(bad));
            assert!(mode == Mode::Auto && complaint.is_some(), "{bad}");
        }
    }
}
