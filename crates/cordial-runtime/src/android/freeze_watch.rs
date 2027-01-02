//! Says when the client stops, what it was doing, and when it starts again.
//!
//! It watches from a thread of its own, because anything run inside
//! `looper::pump` is silenced by the freeze it should describe. The main loop
//! (input and window events) and the engine's presented frames are reported
//! apart, because either can stop alone.
//!
//! The same thread also samples every thread while a single frame is late, too
//! briefly to be a stall here, for [`super::hitch`] to log with that frame. A
//! frame that ends before that has had one glance at what each thread waited on.
//!
//! It must never wait for the thread it describes: it reads atomics the pump
//! publishes and files under `/proc`, and asks GTK and the display backend
//! nothing.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use cordial_host_core::startup_watch::{cpu_ticks, thread_stack};

use super::frame_pacing;

const STEP: Duration = Duration::from_secs(1);

/// How long either may stand still before it is called a stall. The engine's
/// idle throttle presents once a second, so it never gets near this.
const STALL_SECS: u32 = 5;

/// Nothing is reported this soon after the pump starts, while loading keeps the
/// loop busy for tens of seconds. Unlike `input::trace::pump_gap_is_a_stall`,
/// also in a game. A stall still going afterwards is
/// reported then. The launcher handles the signed-in startup freeze (#92) well
/// inside this.
const STARTUP_SECS: u32 = 60;

/// The most one sample may add to a stall. A stopped process (SIGSTOP, a
/// debugger) stops this thread too, and must not wake to find an hour-long
/// stall it slept through. Three because taking a report costs about two.
const MAX_SAMPLE_SECS: u32 = 3;

/// How often the last present is looked at, and how old it is when the threads
/// are sampled. A sample takes [`SAMPLE_FOR`], so it is ready for a frame about
/// 450 ms late and may not be for a shorter one.
const POLL: Duration = Duration::from_millis(50);
const SAMPLE_AFTER_NS: u64 = 300_000_000;
const SAMPLE_FOR: Duration = Duration::from_millis(100);
/// How late a frame is at its one glance. With [`POLL`], that is between 50 and
/// 100 ms into it.
const GLANCE_AFTER_NS: u64 = 50_000_000;

/// How long drawing must have stood still, with the window in front, before the
/// spinning threads are asked for their stacks. Well past [`STALL_SECS`],
/// because asking interrupts a thread and a short stall often ends by itself.
const BUSY_STACK_SECS: u32 = 30;
const BUSY_PERCENT: u64 = 50;
const MAX_BUSY_STACKS: usize = 3;

/// The latest sample: the present it followed, whether it was only a glance, and
/// the line to log.
static SAMPLE: Mutex<Option<(u64, bool, String)>> = Mutex::new(None);

static PUMP_TICKS: AtomicU64 = AtomicU64::new(0);
static BACKGROUND: AtomicBool = AtomicBool::new(false);

/// Called on every turn of `looper::pump`.
pub fn pump_tick() {
    PUMP_TICKS.fetch_add(1, Ordering::Relaxed);
}

/// Whether the compositor says the window is hidden or unfocused. Published by
/// the pump because asking means asking GTK, from the thread that owns it.
pub fn set_background(background: bool) {
    BACKGROUND.store(background, Ordering::Relaxed);
}

#[derive(Debug, Clone, Copy)]
struct Sample {
    pump_ticks: u64,
    presents: u64,
    /// The engine has a Vulkan present function to call. Without one it is on
    /// OpenGL ES or has no surface yet, and zero presents means nothing.
    can_present: bool,
    background: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Change {
    Began(u32),
    Ended(u32),
}

/// One counter that ought to keep moving.
#[derive(Debug, Default)]
struct Track {
    last: u64,
    still_secs: u32,
    reported: bool,
}

impl Track {
    fn observe(&mut self, now: u64, secs: u32, may_report: bool) -> Option<Change> {
        if now != self.last {
            self.last = now;
            let still = std::mem::take(&mut self.still_secs);
            return std::mem::take(&mut self.reported).then_some(Change::Ended(still));
        }
        self.still_secs += secs;
        if may_report && !self.reported && self.still_secs >= STALL_SECS {
            self.reported = true;
            return Some(Change::Began(self.still_secs));
        }
        None
    }
}

/// The whole decision, with no clock and no `/proc` in it.
#[derive(Debug, Default)]
struct Watch {
    up_secs: u32,
    pump: Track,
    draw: Track,
    /// Drawing stopped behind another window, which is ordinary and was only
    /// noted. How long the window has since been back in front is what decides
    /// whether it is a freeze after all: a client that never starts drawing
    /// again after losing focus has happened (see `backend_focused`).
    noted_in_background: bool,
    front_secs: u32,
}

impl Watch {
    /// What changed for the main loop, and for drawing.
    fn observe(&mut self, s: Sample, secs: u32) -> (Option<Change>, Option<Change>) {
        let secs = secs.min(MAX_SAMPLE_SECS);
        self.up_secs = self.up_secs.saturating_add(secs);
        let started = self.up_secs >= STARTUP_SECS;
        let pump = self.pump.observe(s.pump_ticks, secs, started);
        let mut draw = self.draw.observe(s.presents, secs, started && (s.presents > 0 || s.can_present));
        if draw.is_some() {
            self.noted_in_background = s.background && matches!(draw, Some(Change::Began(_)));
            self.front_secs = 0;
        } else if self.noted_in_background {
            self.front_secs = if s.background { 0 } else { self.front_secs + secs };
            if self.front_secs >= STALL_SECS {
                self.noted_in_background = false;
                draw = Some(Change::Began(self.draw.still_secs));
            }
        }
        (pump, draw)
    }

    /// A drawing stall long and visible enough to be worth interrupting threads.
    fn stuck_in_front(&self, background: bool) -> bool {
        self.draw.reported && !self.noted_in_background && !background && self.draw.still_secs >= BUSY_STACK_SECS
    }
}

struct Thread {
    name: String,
    state: char,
    /// Where in the kernel it is waiting. Empty when the kernel will not say.
    wchan: String,
    ticks: u64,
}

fn state_of(stat: &str) -> Option<char> {
    stat.rsplit_once(')')?.1.trim_start().chars().next()
}

fn threads() -> BTreeMap<u32, Thread> {
    let mut out = BTreeMap::new();
    for entry in std::fs::read_dir("/proc/self/task").into_iter().flatten().flatten() {
        let Some(tid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else { continue };
        let read = |name: &str| std::fs::read_to_string(entry.path().join(name)).unwrap_or_default();
        let stat = read("stat");
        // A thread that exited since the listing has neither.
        let (Some(state), Some(ticks)) = (state_of(&stat), cpu_ticks(&stat)) else { continue };
        let wchan = read("wchan");
        let wchan = if wchan == "0" { String::new() } else { wchan };
        out.insert(tid, Thread { name: read("comm").trim().to_string(), state, wchan, ticks });
    }
    out
}

/// Threads doing something, one each, then the sleeping ones counted. A client
/// has around a hundred, and all but a few are asleep in a pool. They are told
/// apart by a number from 1 within the line, as log reports remove thread ids.
fn describe_threads(
    before: &BTreeMap<u32, Thread>,
    after: &BTreeMap<u32, Thread>,
    ticks_per_sample: u64,
) -> [String; 2] {
    let mut busy = Vec::new();
    let mut asleep: BTreeMap<String, u32> = BTreeMap::new();
    for (tid, t) in after {
        let used = t.ticks.saturating_sub(before.get(tid).map_or(t.ticks, |b| b.ticks));
        let percent = used * 100 / ticks_per_sample.max(1);
        let place = if t.wchan.is_empty() { t.state.to_string() } else { format!("{} in {}", t.state, t.wchan) };
        if percent >= 1 || t.state != 'S' {
            busy.push(format!("{} (thread {}) {percent}% {place}", t.name, busy.len() + 1));
        } else {
            *asleep.entry(format!("{} {place}", t.name)).or_default() += 1;
        }
    }
    let asleep: Vec<String> =
        asleep.into_iter().map(|(what, n)| if n == 1 { what } else { format!("{n}x {what}") }).collect();
    let or_none = |v: Vec<String>| if v.is_empty() { "none".to_string() } else { v.join(", ") };
    [format!("threads using CPU or not asleep: {}", or_none(busy)), format!("threads asleep: {}", or_none(asleep))]
}

/// The threads now, and what each used over `period`.
fn sample_threads(period: Duration) -> [String; 2] {
    // SAFETY: `sysconf` with a valid name has no preconditions.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
    let before = threads();
    let at = Instant::now();
    std::thread::sleep(period);
    let after = threads();
    describe_threads(&before, &after, hz * at.elapsed().as_millis() as u64 / 1000)
}

fn log_threads() {
    for line in sample_threads(Duration::from_secs(1)) {
        tracing::warn!(target: "looper", "{line}");
    }
}

/// The threads running for at least [`BUSY_PERCENT`] of the sample, busiest
/// first. Only running ones: a signal can make a wait return early.
fn spinning(
    before: &BTreeMap<u32, Thread>,
    after: &BTreeMap<u32, Thread>,
    ticks_per_sample: u64,
) -> Vec<(u32, u64, String)> {
    let mut busy: Vec<_> = after
        .iter()
        .filter_map(|(tid, t)| {
            let used = t.ticks.saturating_sub(before.get(tid)?.ticks);
            let percent = used * 100 / ticks_per_sample.max(1);
            (t.state == 'R' && percent >= BUSY_PERCENT).then(|| (*tid, percent, t.name.clone()))
        })
        .collect();
    busy.sort_by_key(|&(_, percent, _)| std::cmp::Reverse(percent));
    busy.truncate(MAX_BUSY_STACKS);
    busy
}

/// `thread_stack` borrows `SIGUSR2` for the length of one capture. The engine's
/// `sigaction` reaches glibc's, so a handler of its own would show here.
fn sigusr2_unused() -> bool {
    // SAFETY: a zeroed `sigaction` is a valid out-parameter.
    let mut current: libc::sigaction = unsafe { std::mem::zeroed() };
    // SAFETY: a null new action only queries.
    let rc = unsafe { libc::sigaction(libc::SIGUSR2, std::ptr::null(), &mut current) };
    rc == 0 && matches!(current.sa_sigaction, libc::SIG_DFL | libc::SIG_IGN)
}

/// Where each spinning thread is. Frames are a library's file name and offsets,
/// so the lines can go in a log report.
fn log_busy_stacks() {
    // SAFETY: `sysconf` with a valid name has no preconditions.
    let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
    let before = threads();
    let at = Instant::now();
    std::thread::sleep(Duration::from_secs(1));
    let busy = spinning(&before, &threads(), hz * at.elapsed().as_millis() as u64 / 1000);
    if busy.is_empty() {
        return;
    }
    if !sigusr2_unused() {
        tracing::warn!(target: "looper", "SIGUSR2 has a handler already, so no stacks of busy threads are taken");
        return;
    }
    for (tid, percent, name) in busy {
        match thread_stack(i64::from(tid)) {
            Some(frames) => {
                tracing::warn!(target: "looper", "stack of {name} at {percent}% CPU, innermost first:");
                for frame in frames {
                    tracing::warn!(target: "looper", "  {frame}");
                }
            }
            None => tracing::warn!(target: "looper", "{name} at {percent}% CPU did not answer a request for its stack"),
        }
    }
}

/// Where each thread is, grouped by what it waits on, naming up to three. One
/// read with no CPU use, so it is quick enough for a stall of a tenth of a second.
fn describe_waits(threads: &BTreeMap<u32, Thread>, presenter: u32) -> String {
    let place =
        |t: &Thread| if t.wchan.is_empty() { t.state.to_string() } else { format!("{} in {}", t.state, t.wchan) };
    let mut places: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for t in threads.values() {
        places.entry(place(t)).or_default().push(&t.name);
    }
    let places: Vec<String> = places
        .into_iter()
        .map(|(place, names)| match names.len() {
            n @ 4.. => format!("{n}x {place}"),
            _ => format!("{place} ({})", names.join(", ")),
        })
        .collect();
    let presenting = threads.get(&presenter).map_or("gone".to_string(), |t| format!("{} {}", t.name, place(t)));
    format!("the presenting thread: {presenting}; all threads: {}", places.join(", "))
}

/// Whether to sample: the present at `last` is old, and was not sampled already.
/// A frame is a hitch only from twice the interval before it, so there is nothing
/// to sample until then. That leaves out the idle throttle, whose gaps are alike,
/// but not a freeze that follows one.
fn sample_due(last: u64, sampled: u64, now: u64, previous_us: u32, after_ns: u64) -> bool {
    let late = after_ns.max(u64::from(previous_us) * 2_000);
    last != 0 && last != sampled && now.saturating_sub(last) >= late
}

/// Sample the threads if the frame being waited for is late. Whether the sample
/// is worth logging is not known until it arrives, so it is only kept.
fn sample_late_frame(sampled: &mut u64) {
    let last = frame_pacing::last_ns();
    let now = frame_pacing::now_ns();
    if !sample_due(last, *sampled, now, frame_pacing::previous_us(), SAMPLE_AFTER_NS) {
        return;
    }
    *sampled = last;
    let [busy, asleep] = sample_threads(SAMPLE_FOR);
    // One that ran on past the frame would describe the wrong time.
    if frame_pacing::last_ns() == last {
        let line = format!("{} ms into that frame, {busy}; {asleep}", (now - last) / 1_000_000);
        keep(last, false, line);
    }
}

/// The glance at a late frame. A sample of the same frame replaces it.
fn glance_at_late_frame(glanced: &mut u64) {
    let last = frame_pacing::last_ns();
    let now = frame_pacing::now_ns();
    if !sample_due(last, *glanced, now, frame_pacing::previous_us(), GLANCE_AFTER_NS) {
        return;
    }
    *glanced = last;
    let waits = describe_waits(&threads(), super::hitch::presenter());
    if frame_pacing::last_ns() == last {
        keep(last, true, format!("{} ms into that frame, {waits}", (now - last) / 1_000_000));
    }
}

fn keep(last: u64, glance: bool, line: String) {
    *SAMPLE.lock().unwrap_or_else(|e| e.into_inner()) = Some((last, glance, line));
}

/// The sample taken during the frame that followed the present at `last`. A
/// glance only for a frame spent `waiting`: other causes name themselves.
pub fn take_sample(last: u64, waiting: bool) -> Option<String> {
    let sample = SAMPLE.lock().unwrap_or_else(|e| e.into_inner()).take();
    sample.filter(|&(at, glance, _)| at == last && (waiting || !glance)).map(|(.., line)| line)
}

fn log_main_stack(main_tid: i64) {
    match thread_stack(main_tid) {
        Some(frames) => {
            // The engine is loaded by a linker glibc does not know, so the
            // unwinder stops at the first engine frame it meets.
            tracing::warn!(target: "looper", "main thread stack, innermost first, ending at the first engine frame:");
            for frame in frames {
                tracing::warn!(target: "looper", "  {frame}");
            }
        }
        None => tracing::warn!(target: "looper", "the main thread did not answer a request for its stack"),
    }
}

fn report(main_tid: i64, s: Sample, pump: Option<Change>, draw: Option<Change>, pump_stalled: bool) {
    match pump {
        Some(Change::Began(n)) => tracing::warn!(
            target: "looper",
            "the main loop has not run for {n}s, so input and window events are waiting"
        ),
        Some(Change::Ended(n)) => {
            tracing::warn!(target: "looper", "the main loop is running again after about {n}s")
        }
        None => {}
    }
    match draw {
        Some(Change::Began(n)) if s.background && !pump_stalled => tracing::info!(
            target: "looper",
            "the engine has presented nothing for {n}s after {} frames; the window is hidden or \
             unfocused, where that is usually not a fault",
            s.presents
        ),
        Some(Change::Began(n)) => tracing::warn!(
            target: "looper",
            "the engine has presented nothing for {n}s after {} frames, and {}. This is not the \
             idle throttle, which presents once a second",
            s.presents,
            if pump_stalled { "the main loop is stopped too" } else { "the main loop is still running" }
        ),
        Some(Change::Ended(n)) => {
            tracing::info!(target: "looper", "the engine is presenting again after about {n}s")
        }
        None => {}
    }
    let pump_began = matches!(pump, Some(Change::Began(_)));
    let draw_began = matches!(draw, Some(Change::Began(_)));
    // Threads first: asking for the stack interrupts whatever the main thread
    // is waiting in, and a wait that does not restart would no longer show.
    if pump_began || (draw_began && !s.background) {
        log_threads();
    }
    if pump_began {
        log_main_stack(main_tid);
    }
}

/// Stops the watch when dropped, which has to be before the engine's teardown:
/// that has a bound and a report of its own.
pub struct Guard(Arc<AtomicBool>);

impl Drop for Guard {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// Watch the calling thread, which must be the one about to run the pump.
/// `presents_expected` is false under `--app-bridge`, where frames go to a
/// headset and the window may never present.
pub fn start(presents_expected: bool) -> Guard {
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let main_tid = i64::from(crate::ffi_util::gettid());
    let spawned = std::thread::Builder::new().name("freeze-watch".into()).spawn(move || {
        let mut watch = Watch::default();
        let mut at = Instant::now();
        let mut sampled = 0;
        let mut glanced = 0;
        let mut stacked = false;
        loop {
            std::thread::sleep(POLL);
            if stopped.load(Ordering::Relaxed) {
                return;
            }
            glance_at_late_frame(&mut glanced);
            sample_late_frame(&mut sampled);
            if at.elapsed() < STEP {
                continue;
            }
            let secs = at.elapsed().as_secs_f64().round() as u32;
            at = Instant::now();
            let s = Sample {
                pump_ticks: PUMP_TICKS.load(Ordering::Relaxed),
                presents: super::glcount::QUEUE_PRESENT.load(Ordering::Relaxed),
                can_present: presents_expected && super::vulkan::can_present(),
                background: BACKGROUND.load(Ordering::Relaxed),
            };
            let (pump, draw) = watch.observe(s, secs);
            report(main_tid, s, pump, draw, watch.pump.reported);
            stacked &= watch.draw.reported;
            if !stacked && watch.stuck_in_front(s.background) {
                stacked = true;
                log_busy_stacks();
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(target: "looper", "freeze-watch could not start ({e}); a freeze will not be reported");
    }
    Guard(stop)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIVE: Sample = Sample { pump_ticks: 1, presents: 1, can_present: true, background: false };

    /// A watch past its startup allowance, both counters moving.
    fn running() -> (Watch, Sample) {
        let mut w = Watch::default();
        let mut s = LIVE;
        for _ in 0..STARTUP_SECS {
            s.pump_ticks += 20;
            s.presents += 60;
            assert_eq!(w.observe(s, 1), (None, None));
        }
        (w, s)
    }

    #[test]
    fn a_blocked_main_loop_is_reported_once_and_again_when_it_ends() {
        let (mut w, mut s) = running();
        let seen: Vec<_> = (0..20)
            .filter_map(|_| {
                s.presents += 1;
                w.observe(s, 1).0
            })
            .collect();
        assert_eq!(seen, [Change::Began(STALL_SECS)]);
        s.pump_ticks += 1;
        s.presents += 1;
        assert_eq!(w.observe(s, 1), (Some(Change::Ended(20)), None));
        // And a second stall is a second report.
        let again = (0..STALL_SECS).filter_map(|_| w.observe(s, 1).0).count();
        assert_eq!(again, 1);
    }

    #[test]
    fn drawing_can_stop_while_the_main_loop_runs() {
        let (mut w, mut s) = running();
        let seen: Vec<_> = (0..10)
            .map(|_| {
                s.pump_ticks += 20;
                w.observe(s, 1)
            })
            .filter(|c| *c != (None, None))
            .collect();
        assert_eq!(seen, [(None, Some(Change::Began(STALL_SECS)))]);
    }

    #[test]
    fn the_idle_throttle_is_not_a_stall() {
        let (mut w, mut s) = running();
        for i in 0..600 {
            s.pump_ticks += 20;
            // One a second, sampled so that it sometimes lands a sample late.
            s.presents += [1, 0, 2][i % 3];
            assert_eq!(w.observe(s, 1), (None, None));
        }
    }

    #[test]
    fn slow_startup_is_quiet_but_a_freeze_that_outlasts_it_is_not() {
        let mut w = Watch::default();
        for t in 1..STARTUP_SECS {
            assert_eq!(w.observe(LIVE, 1), (None, None), "at {t}s");
        }
        let still = STARTUP_SECS - 1;
        assert_eq!(w.observe(LIVE, 1), (Some(Change::Began(still)), Some(Change::Began(still))));
    }

    #[test]
    fn never_drawing_counts_only_when_the_engine_could_have() {
        for (can_present, reports) in [(true, 1), (false, 0)] {
            let mut w = Watch::default();
            let mut s = Sample { pump_ticks: 0, presents: 0, can_present, background: false };
            let n = (0..200)
                .filter(|_| {
                    s.pump_ticks += 20;
                    w.observe(s, 1).1.is_some()
                })
                .count();
            assert_eq!(n, reports, "can_present {can_present}");
        }
    }

    #[test]
    fn a_window_that_stays_dead_once_back_in_front_is_reported_again() {
        let (mut w, mut s) = running();
        let mut watch = |s: &mut Sample, background, secs| -> Vec<Change> {
            s.background = background;
            (0..secs)
                .filter_map(|_| {
                    s.pump_ticks += 20;
                    w.observe(*s, 1).1
                })
                .collect()
        };
        assert_eq!(watch(&mut s, true, 30), [Change::Began(STALL_SECS)]);
        // A glance at it is not long enough to say so.
        assert_eq!(watch(&mut s, false, STALL_SECS - 1), []);
        assert_eq!(watch(&mut s, true, 10), []);
        assert_eq!(watch(&mut s, false, 30), [Change::Began(30 + 4 + 10 + STALL_SECS)]);
        s.presents += 1;
        assert_eq!(watch(&mut s, false, 1), [Change::Ended(30 + 4 + 10 + 30)]);
    }

    #[test]
    fn waking_from_a_stopped_process_is_not_a_stall() {
        let (mut w, mut s) = running();
        // The idle throttle's off second, then an hour of SIGSTOP.
        s.pump_ticks += 1;
        assert_eq!(w.observe(s, 1), (None, None));
        assert_eq!(w.observe(s, 3600), (None, None));
        s.pump_ticks += 1;
        s.presents += 1;
        assert_eq!(w.observe(s, 1), (None, None));
    }

    #[test]
    fn busy_threads_are_named_and_sleeping_ones_counted() {
        let t = |name: &str, state, wchan: &str, ticks| Thread { name: name.into(), state, wchan: wchan.into(), ticks };
        let before = BTreeMap::from([
            (1_000_001, t("Main", 'R', "", 100)),
            (2, t("Worker", 'S', "futex_do_wait", 5)),
            (3, t("Worker", 'S', "futex_do_wait", 5)),
        ]);
        let after = BTreeMap::from([
            (1_000_001, t("Main", 'R', "", 197)),
            (2, t("Worker", 'S', "futex_do_wait", 5)),
            (3, t("Worker", 'S', "futex_do_wait", 5)),
            (1_000_004, t("Gpu", 'D', "dma_fence_wait", 9)),
        ]);
        let [busy, asleep] = describe_threads(&before, &after, 100);
        assert_eq!(
            busy,
            "threads using CPU or not asleep: Main (thread 1) 97% R, Gpu (thread 2) 0% D in dma_fence_wait"
        );
        assert_eq!(asleep, "threads asleep: 2x Worker S in futex_do_wait");
    }

    #[test]
    fn only_running_busy_threads_are_asked_for_a_stack() {
        let t = |state, ticks| Thread { name: "w".into(), state, wchan: String::new(), ticks };
        let before = BTreeMap::from([(1, t('R', 0)), (2, t('R', 0)), (3, t('S', 0)), (4, t('R', 0))]);
        let after =
            BTreeMap::from([(1, t('R', 60)), (2, t('R', 100)), (3, t('S', 90)), (4, t('R', 49)), (5, t('R', 90))]);
        let tids: Vec<u32> = spinning(&before, &after, 100).iter().map(|b| b.0).collect();
        assert_eq!(tids, [2, 1]);
    }

    #[test]
    fn stacks_wait_for_a_long_stall_in_front() {
        let (mut w, mut s) = running();
        for secs in 1..=BUSY_STACK_SECS {
            s.pump_ticks += 20;
            w.observe(s, 1);
            assert_eq!(w.stuck_in_front(false), secs >= BUSY_STACK_SECS, "at {secs}s");
        }
        assert!(!w.stuck_in_front(true));
    }

    #[test]
    fn a_late_frame_is_sampled_once_and_logged_only_with_that_frame() {
        let late = 1 + SAMPLE_AFTER_NS;
        assert!(sample_due(1, 0, late, 16_000, SAMPLE_AFTER_NS));
        assert!(!sample_due(1, 0, late - 1, 16_000, SAMPLE_AFTER_NS), "not late yet");
        assert!(!sample_due(1, 1, late, 16_000, SAMPLE_AFTER_NS), "sampled already");
        assert!(!sample_due(0, 0, late, 16_000, SAMPLE_AFTER_NS), "nothing presented yet");
        let second = 1_000_000_000;
        assert!(!sample_due(1, 0, 1 + second * 11 / 10, 1_000_000, SAMPLE_AFTER_NS), "the idle throttle");
        assert!(sample_due(1, 0, 1 + second * 2, 1_000_000, SAMPLE_AFTER_NS), "a freeze after it");

        keep(7, false, "threads".into());
        assert_eq!(take_sample(8, true), None);
        keep(7, false, "threads".into());
        assert_eq!(take_sample(7, false).as_deref(), Some("threads"));
        assert_eq!(take_sample(7, true), None);
        keep(7, true, "waits".into());
        assert_eq!(take_sample(7, false), None, "a glance is for a frame spent waiting");
        keep(7, true, "waits".into());
        assert_eq!(take_sample(7, true).as_deref(), Some("waits"));
    }

    #[test]
    fn a_glance_says_what_each_thread_waits_on() {
        let t = |name: &str, state, wchan: &str| Thread { name: name.into(), state, wchan: wchan.into(), ticks: 0 };
        let threads = BTreeMap::from([
            (1, t("Main", 'S', "dma_fence_wait")),
            (2, t("A", 'S', "futex_do_wait")),
            (3, t("B", 'S', "futex_do_wait")),
            (4, t("C", 'S', "futex_do_wait")),
            (5, t("D", 'S', "futex_do_wait")),
            (6, t("E", 'R', "")),
        ]);
        assert_eq!(
            describe_waits(&threads, 1),
            "the presenting thread: Main S in dma_fence_wait; all threads: R (E), S in dma_fence_wait (Main), \
             4x S in futex_do_wait"
        );
    }

    #[test]
    fn this_process_has_a_readable_thread() {
        assert!(threads().values().any(|t| !t.name.is_empty()));
        assert_eq!(state_of("42 (a) b)) D 1 2"), Some('D'));
    }
}
