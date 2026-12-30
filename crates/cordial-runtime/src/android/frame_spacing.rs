//! `CORDIAL_FRAME_SPACING=<ms>`: hold a frame that is ready early until its slot.
//! The engine finishes frames a millisecond or so either side of an even beat,
//! and this sends them on the beat. Off by default, because an even frame is a
//! later one, by about half the value. ADR-086 has the measurements.
//!
//! The wait is on the thread that presents: another thread would need every queue
//! submit, acquire and wait-idle locked against it. When the engine is not
//! keeping up with its frame limit, the wait costs about a tenth of the frame
//! rate.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

const ENV: &str = "CORDIAL_FRAME_SPACING";
const MAX_MS: f64 = 8.0;

/// Frames the beat is measured over, about two seconds at 60 fps.
const WINDOW: usize = 128;
/// How far the beat moves towards each frame. Higher follows the jitter.
const FOLLOW: f64 = 0.02;
/// Longer than this is a freeze or the idle throttle, not a frame.
const GAP_MS: f64 = 100.0;

/// `switch framespacing off` on the development control socket sends frames as
/// they come again, to compare both inside one game (ADR-019).
pub static HOLD: AtomicBool = AtomicBool::new(true);

/// Why [`HOLD`] would change nothing in this run.
pub fn inert() -> Option<&'static str> {
    let ms = configured(std::env::var(ENV).ok().as_deref()).0;
    (ms == 0.0).then_some("start the client with CORDIAL_FRAME_SPACING=<ms>")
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

fn configured(value: Option<&str>) -> (f64, Option<String>) {
    let Some(text) = value.map(str::trim).filter(|t| !t.is_empty()) else { return (0.0, None) };
    match text.parse::<f64>() {
        Ok(ms) if (0.0..=MAX_MS).contains(&ms) => (ms, None),
        _ => (0.0, Some(format!("{ENV}={text:?} is not a number of milliseconds from 0 to {MAX_MS}; left off"))),
    }
}

/// Wait until this frame's slot. Called on the presenting thread, before the
/// present is counted, so the health line reports the spacing that went out.
pub fn wait() {
    static SPACER: OnceLock<Option<(Instant, Mutex<Spacer>)>> = OnceLock::new();
    let spacer = SPACER.get_or_init(|| {
        let (ms, complaint) = configured(std::env::var(ENV).ok().as_deref());
        if let Some(complaint) = complaint {
            tracing::warn!(target: "vulkan", "{complaint}");
        }
        (ms > 0.0).then(|| {
            tracing::info!(target: "vulkan", "{ENV}={ms}: early frames are held for up to {ms} ms");
            (Instant::now(), Mutex::new(Spacer::new(ms)))
        })
    });
    let Some((base, spacer)) = spacer else { return };
    if !HOLD.load(Ordering::Relaxed) {
        return;
    }
    let now = base.elapsed().as_secs_f64() * 1000.0;
    let at = spacer.lock().unwrap_or_else(|e| e.into_inner()).release(now);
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

    #[test]
    fn only_a_sane_value_turns_it_on() {
        for off in [None, Some(""), Some("0")] {
            assert_eq!(configured(off), (0.0, None));
        }
        assert_eq!(configured(Some(" 2.5 ")), (2.5, None));
        for bad in ["on", "-1", "9", "NaN", "inf"] {
            let (ms, complaint) = configured(Some(bad));
            assert!(ms == 0.0 && complaint.is_some(), "{bad}");
        }
    }
}
