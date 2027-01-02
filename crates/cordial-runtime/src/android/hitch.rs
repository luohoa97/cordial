//! Why a frame was late: what the presenting thread did since the frame before.
//!
//! [`super::frame_pacing`] decides what a hitch is. Each one gets a line under the
//! log target `hitch`, at most ten a minute ([`LINES`]), and is counted by cause in the
//! health line. Every frame costs three small system calls, and each timed Vulkan
//! call two clock reads.
//!
//! The cause is the largest part of the frame, so it says where the time went and
//! not why. The presenting thread waits for Roblox's others, so the busiest of those
//! is read as well ([`watch`]), and `other_thread` means that it was working.
//! `waiting` is what is left over: the thread slept, and nothing here says for what.
//! In VR that includes the wait for the headset.
//!
//! One of [`LONG_US`] or more is also said under `looper`, which log reports keep.
//!
//! A frame late enough to have been sampled while it was awaited
//! ([`super::freeze_watch`]) has a second line, naming what every thread was doing.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

/// Lines a minute while loading, and as many outside it, so that a join does not
/// use up those of the play after it. Gaps of the idle throttle have as many of
/// their own. The health line counts the rest.
const LINES: u32 = 5;
/// An engine left alone, as on the Home page, presents once a second, and input
/// that ends such a gap makes it a hitch. A gap this long spent waiting is taken
/// for one, so that it does not use up the lines of the freeze on Play.
const IDLE_US: u32 = 900_000;
/// Hitches this soon after a start, join or leave are counted as `loading`.
const LOADING_NS: u64 = 10_000_000_000;
/// A frame this late is a freeze, and far past what the idle throttle leaves.
const LONG_US: u32 = 5_000_000;
/// What a page fault is taken to cost, in microseconds: from memory, and from
/// disk or swap. ponytail: guesses, since the kernel reports counts and not
/// times; the line has the counts, so correct these if it names faults wrongly.
const FAULT_US: u64 = 1;
const DISK_FAULT_US: u64 = 500;

/// A Vulkan call or a conversion that can hold a frame up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Call {
    Acquire,
    Fence,
    Present,
    Pipelines,
    Allocation,
    Textures,
}
const CALLS: usize = 6;
/// The calls from here on are work, which another thread can be doing while the
/// presenting one waits for it.
const WORK: usize = Call::Pipelines as usize;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Cause {
    Call(Call),
    Cpu,
    NoFreeCore,
    PageFaults,
    Disk,
    /// The busiest other thread was working.
    OtherThread,
    Waiting,
    /// Another thread presented the frame before.
    Unknown,
    /// Only for the health line, see [`LOADING_NS`].
    Loading,
}

/// As the log has them: the calls, then the causes after [`Cause::Call`].
const NAMES: [&str; CALLS + 8] = [
    "acquire",
    "fence",
    "present",
    "pipelines",
    "allocation",
    "textures",
    "cpu",
    "no_free_core",
    "page_faults",
    "disk",
    "other_thread",
    "waiting",
    "unknown",
    "loading",
];

impl Cause {
    fn index(self) -> usize {
        match self {
            Cause::Call(call) => call as usize,
            Cause::Cpu => CALLS,
            Cause::NoFreeCore => CALLS + 1,
            Cause::PageFaults => CALLS + 2,
            Cause::Disk => CALLS + 3,
            Cause::OtherThread => CALLS + 4,
            Cause::Waiting => CALLS + 5,
            Cause::Unknown => CALLS + 6,
            Cause::Loading => CALLS + 7,
        }
    }
}

/// What a thread has used since it started, or between two frames. Times are in
/// microseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Used {
    cpu: u64,
    /// Ready to run, with every processor busy.
    no_core: u64,
    faults: u64,
    disk_faults: u64,
    calls: [u64; CALLS],
    /// The busiest other thread, and its `cpu` and `no_core`.
    other_id: u32,
    other: [u64; 2],
}

/// One frame of the presenting thread.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Frame {
    used: Used,
    /// [`WORK`] by all other threads together, within this frame.
    elsewhere: [u64; CALLS - WORK],
}

thread_local! {
    static IN_CALLS: Cell<[u64; CALLS]> = const { Cell::new([0; CALLS]) };
    /// When this thread last presented, and what it had used by then.
    static BEFORE: Cell<(u64, Used)> = Cell::new((0, Used::default()));
    static SCHEDSTAT: Option<File> = File::open("/proc/thread-self/schedstat").ok();
    /// [`BUSIEST`] when it was opened, and its `schedstat`.
    static OTHER: RefCell<(u32, Option<File>)> = const { RefCell::new((0, None)) };
}

/// The thread that presents, and the busiest of the others. Zero until known.
static PRESENTER: AtomicU32 = AtomicU32::new(0);
static BUSIEST: AtomicU32 = AtomicU32::new(0);

/// [`WORK`] by every thread since the last present, in microseconds.
static WORKED: [AtomicU64; CALLS - WORK] = [const { AtomicU64::new(0) }; CALLS - WORK];
static TOTALS: [AtomicU32; NAMES.len()] = [const { AtomicU32::new(0) }; NAMES.len()];
/// Zero is the first frame, so a start counts as loading too.
static LOADING_FROM_NS: AtomicU64 = AtomicU64::new(0);

/// Run something that can hold a frame up, and count how long it took.
pub fn timed<T>(call: Call, run: impl FnOnce() -> T) -> T {
    let start = super::frame_pacing::now_ns();
    let result = run();
    let end = super::frame_pacing::now_ns();
    let mut calls = IN_CALLS.get();
    calls[call as usize] += (end - start) / 1000;
    IN_CALLS.set(calls);
    if let Some(worked) = (call as usize).checked_sub(WORK).map(|i| &WORKED[i]) {
        // A pipeline can take another thread many frames. Only this one's part of
        // it can have held this one up.
        let start = start.max(super::frame_pacing::last_ns());
        worked.fetch_add(end.saturating_sub(start) / 1000, Ordering::Relaxed);
    }
    result
}

/// Milliseconds this thread has spent in calls that wait for the graphics card or
/// the screen.
pub fn blocked_ms() -> f64 {
    IN_CALLS.get()[..WORK].iter().sum::<u64>() as f64 / 1000.0
}

/// A join began or finished, or a game was left.
pub fn loading() {
    LOADING_FROM_NS.store(super::frame_pacing::now_ns(), Ordering::Relaxed);
    watch();
}

fn used() -> Used {
    // SAFETY: a `rusage` is integers, for which zero is a value.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `usage` is live and writable for the call.
    unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut usage) };
    let us = |t: libc::timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
    let (other_id, other) = OTHER.with_borrow_mut(|(id, file)| {
        let busiest = BUSIEST.load(Ordering::Relaxed);
        if *id != busiest {
            (*id, *file) = (busiest, File::open(format!("/proc/self/task/{busiest}/schedstat")).ok());
        }
        (busiest, file.as_ref().and_then(schedstat).unwrap_or_default())
    });
    Used {
        cpu: us(usage.ru_utime) + us(usage.ru_stime),
        // Zero on a kernel that does not count it.
        no_core: SCHEDSTAT.with(|file| schedstat(file.as_ref()?)).map_or(0, |[_, no_core]| no_core),
        faults: usage.ru_minflt as u64,
        disk_faults: usage.ru_majflt as u64,
        calls: IN_CALLS.get(),
        other_id,
        other,
    }
}

/// Microseconds a thread has run and has been ready to.
fn schedstat(file: &File) -> Option<[u64; 2]> {
    let mut text = [0u8; 80];
    let n = file.read_at(&mut text, 0).ok()?;
    let mut us =
        std::str::from_utf8(&text[..n]).ok()?.split_whitespace().map(|ns| Some(ns.parse::<u64>().ok()? / 1000));
    Some([us.next()??, us.next()??])
}

/// The thread that presents, zero until it has.
pub fn presenter() -> u32 {
    PRESENTER.load(Ordering::Relaxed)
}

/// Find the thread to read beside the presenting one: the busiest since the last
/// call. Not for the presenting thread, as there are a hundred files to read.
pub fn watch() {
    static BEFORE: Mutex<Option<HashMap<u32, u64>>> = Mutex::new(None);
    let mut before = BEFORE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(id) = busiest(before.get_or_insert_default()) {
        BUSIEST.store(id, Ordering::Relaxed);
    }
}

fn busiest(before: &mut HashMap<u32, u64>) -> Option<u32> {
    let now: HashMap<u32, u64> = std::fs::read_dir("/proc/self/task")
        .into_iter()
        .flatten()
        .filter_map(|task| {
            let task = task.ok()?;
            let [cpu, _] = schedstat(&File::open(task.path().join("schedstat")).ok()?)?;
            Some((task.file_name().to_str()?.parse().ok()?, cpu))
        })
        .collect();
    let presenter = PRESENTER.load(Ordering::Relaxed);
    let ran = |(id, cpu): (&u32, &u64)| (cpu.saturating_sub(before.get(id).copied().unwrap_or(0)), *id);
    let most = now.iter().map(ran).filter(|&(_, id)| id != presenter).max();
    *before = now;
    most.map(|(_, id)| id)
}

/// End a frame that began at `last`, on the thread that presents it. `None` if
/// that one was presented by another thread.
pub fn end_frame(now: u64, last: u64) -> Option<Frame> {
    // SAFETY: takes nothing and cannot fail.
    PRESENTER.store(unsafe { libc::gettid() } as u32, Ordering::Relaxed);
    let used = used();
    let (at, before) = BEFORE.replace((now, used));
    let worked = WORKED.each_ref().map(|worked| worked.swap(0, Ordering::Relaxed));
    (at == last).then(|| Frame::between(before, used, worked))
}

impl Frame {
    fn between(before: Used, after: Used, worked: [u64; CALLS - WORK]) -> Frame {
        let calls = std::array::from_fn(|i| after.calls[i].saturating_sub(before.calls[i]));
        Frame {
            used: Used {
                cpu: after.cpu.saturating_sub(before.cpu),
                no_core: after.no_core.saturating_sub(before.no_core),
                faults: after.faults.saturating_sub(before.faults),
                disk_faults: after.disk_faults.saturating_sub(before.disk_faults),
                calls,
                other_id: after.other_id,
                other: std::array::from_fn(|i| match before.other_id == after.other_id {
                    true => after.other[i].saturating_sub(before.other[i]),
                    false => 0,
                }),
            },
            elsewhere: std::array::from_fn(|i| worked[i].saturating_sub(calls[WORK + i])),
        }
    }

    /// The largest part of a frame that took `us`.
    fn cause(&self, us: u64) -> Cause {
        let Used { cpu, no_core, faults, disk_faults, calls, other, .. } = self.used;
        // First, because a call that waited for a processor looks slow itself.
        if no_core * 2 >= us {
            return Cause::NoFreeCore;
        }
        let in_calls: u64 = calls.iter().sum();
        // Those calls work on the processor, so their time is in both.
        let cpu = cpu.saturating_sub(calls[WORK..].iter().sum());
        let asleep = us.saturating_sub(in_calls + cpu + no_core);
        let work = [Call::Pipelines, Call::Allocation, Call::Textures];
        let largest = [Call::Acquire, Call::Fence, Call::Present]
            .into_iter()
            .chain(work)
            .map(|call| (calls[call as usize], Cause::Call(call)))
            .chain([(no_core, Cause::NoFreeCore), (cpu, Cause::Cpu), (asleep, Cause::Waiting)])
            .max_by_key(|&(us, _)| us);
        match largest {
            Some((_, Cause::Cpu)) if faults * FAULT_US * 2 >= cpu => Cause::PageFaults,
            Some((_, Cause::Waiting)) if disk_faults * DISK_FAULT_US * 2 >= asleep => Cause::Disk,
            // That this thread waited for the other one is INFERRED from the times.
            // Its calls first, as they are part of its work.
            Some((_, Cause::Waiting)) => std::iter::zip(self.elsewhere, work.map(Cause::Call))
                .max_by_key(|&(us, _)| us)
                .into_iter()
                .chain([(other[1], Cause::NoFreeCore), (other[0], Cause::OtherThread)])
                .find(|&(worked, _)| worked * 2 >= us)
                .map_or(Cause::Waiting, |(_, cause)| cause),
            largest => largest.map_or(Cause::Unknown, |(_, cause)| cause),
        }
    }

    /// Every number behind the cause, in milliseconds.
    fn describe(&self) -> String {
        let ms = |us: u64| us as f64 / 1000.0;
        let list = |names: &[&str], us: &[u64]| {
            std::iter::zip(names, us).map(|(name, &us)| format!("{name}={:.1}", ms(us))).collect::<Vec<_>>().join(" ")
        };
        let name = std::fs::read_to_string(format!("/proc/self/task/{}/comm", self.used.other_id)).ok();
        format!(
            "cpu={:.1} no_free_core={:.1} {}; other threads {}; busiest ({}) cpu={:.1} no_free_core={:.1}; \
             faults={} disk_faults={}",
            ms(self.used.cpu),
            ms(self.used.no_core),
            list(&NAMES[..CALLS], &self.used.calls),
            list(&NAMES[WORK..CALLS], &self.elsewhere),
            name.as_deref().map_or("not known yet", str::trim),
            ms(self.used.other[0]),
            ms(self.used.other[1]),
            self.used.faults,
            self.used.disk_faults,
        )
    }
}

/// Which [`LINES`] a hitch is written from.
fn allowance(us: u32, cause: Cause, loading: bool) -> usize {
    if cause == Cause::Waiting && us >= IDLE_US {
        2
    } else {
        usize::from(loading)
    }
}

/// The number of this line among those of its minute, unless they are used up.
fn next_line((at, n): &mut (u64, u32), minute: u64) -> Option<u32> {
    if *at != minute {
        (*at, *n) = (minute, 0);
    }
    *n += 1;
    (*n <= LINES).then_some(*n)
}

/// What `looper` is told about a frame of `us`, if it was a freeze.
fn long_line(us: u32, frame: Option<&Frame>) -> Option<String> {
    (us >= LONG_US).then(|| {
        let cause = frame.map_or(Cause::Unknown, |frame| frame.cause(us.into()));
        format!(
            "that frame took {:.1} s, mostly {}: {}",
            f64::from(us) / 1_000_000.0,
            NAMES[cause.index()],
            frame.map(|frame| frame.describe()).unwrap_or_default(),
        )
    })
}

/// Log a freeze that ended. Apart from [`report`], as one with no input is not counted
/// as a hitch, and neither the allowance of a minute nor loading may drop it. The
/// return of a window that was hidden that long says this too.
pub fn report_long(us: u32, frame: Option<Frame>) {
    if let Some(line) = long_line(us, frame.as_ref()) {
        tracing::info!(target: "looper", "{line}");
    }
}

/// Count and log a hitch of `us`, from the present at `last` to `now`.
pub fn report(now: u64, last: u64, us: u32, frame: Option<Frame>) {
    static WRITTEN: Mutex<[(u64, u32); 3]> = Mutex::new([(0, 0); 3]);
    let cause = frame.map_or(Cause::Unknown, |frame| frame.cause(us.into()));
    let since = now.saturating_sub(LOADING_FROM_NS.load(Ordering::Relaxed));
    let loading = since < LOADING_NS;
    TOTALS[if loading { Cause::Loading } else { cause }.index()].fetch_add(1, Ordering::Relaxed);
    let minute = now / 60_000_000_000;
    let mut written = WRITTEN.lock().unwrap_or_else(|e| e.into_inner());
    let Some(line) = next_line(&mut written[allowance(us, cause, loading)], minute) else {
        return;
    };
    tracing::info!(
        target: "hitch",
        "{:.1} ms, mostly {}: {}{}{}",
        f64::from(us) / 1000.0,
        NAMES[cause.index()],
        frame.map(|frame| frame.describe()).unwrap_or_default(),
        if loading { format!("; {} s after a start, join or leave", since / 1_000_000_000) } else { String::new() },
        if line == LINES { "; the rest of this minute's are only counted" } else { "" },
    );
    if let Some(threads) = super::freeze_watch::take_sample(last, cause == Cause::Waiting) {
        tracing::info!(target: "hitch", "{threads}");
    }
}

/// How many hitches each cause had since the last call, for the health line. Empty
/// if there were none.
pub fn take_causes() -> String {
    let counts = std::iter::zip(NAMES, &TOTALS).map(|(name, n)| (name, n.swap(0, Ordering::Relaxed)));
    counts.filter(|&(_, n)| n > 0).map(|(name, n)| format!(" {name}={n}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(cpu: u64, no_core: u64, call: Option<(Call, u64)>) -> Frame {
        let mut calls = [0; CALLS];
        if let Some((call, us)) = call {
            calls[call as usize] = us;
        }
        Frame { used: Used { cpu, no_core, calls, ..Used::default() }, ..Frame::default() }
    }

    #[test]
    fn the_largest_part_of_a_late_frame_is_its_cause() {
        for call in [Call::Acquire, Call::Fence, Call::Present, Call::Pipelines, Call::Allocation, Call::Textures] {
            // Work counts towards the processor time as well.
            let cpu = if call as usize >= WORK { 72_000 } else { 5_000 };
            assert_eq!(frame(cpu, 0, Some((call, 70_000))).cause(80_000), Cause::Call(call));
        }
        assert_eq!(frame(70_000, 1_000, None).cause(80_000), Cause::Cpu);
        assert_eq!(frame(5_000, 0, None).cause(80_000), Cause::Waiting);
        // A pipeline that took long because it had no processor to run on.
        assert_eq!(frame(20_000, 55_000, Some((Call::Pipelines, 75_000))).cause(80_000), Cause::NoFreeCore);
    }

    #[test]
    fn only_a_freeze_is_told_to_looper() {
        let frame = frame(5_000, 0, None);
        assert_eq!(long_line(LONG_US - 1, Some(&frame)), None);
        let line = long_line(29_100_000, Some(&frame)).unwrap();
        assert!(line.starts_with("that frame took 29.1 s, mostly waiting: cpu=5.0 no_free_core=0.0 "), "{line}");
        assert_eq!(long_line(LONG_US, None).unwrap(), "that frame took 5.0 s, mostly unknown: ");
    }

    #[test]
    fn page_faults_are_blamed_only_when_there_are_enough_of_them() {
        let with = |cpu, faults, disk_faults| {
            let mut frame = frame(cpu, 0, None);
            (frame.used.faults, frame.used.disk_faults) = (faults, disk_faults);
            frame.cause(80_000)
        };
        assert_eq!(with(70_000, 50_000, 0), Cause::PageFaults);
        assert_eq!(with(70_000, 500, 0), Cause::Cpu);
        assert_eq!(with(5_000, 0, 200), Cause::Disk);
        assert_eq!(with(5_000, 0, 2), Cause::Waiting);
    }

    #[test]
    fn work_on_another_thread_is_blamed_only_if_this_one_waited() {
        let with = |cpu, textures| Frame { elsewhere: [0, 0, textures], ..frame(cpu, 0, None) }.cause(80_000);
        assert_eq!(with(5_000, 60_000), Cause::Call(Call::Textures));
        assert_eq!(with(5_000, 10_000), Cause::Waiting);
        assert_eq!(with(70_000, 60_000), Cause::Cpu);
        let busiest = |other| {
            let mut frame = frame(5_000, 0, None);
            frame.used.other = other;
            frame.cause(80_000)
        };
        assert_eq!(busiest([75_000, 0]), Cause::OtherThread);
        assert_eq!(busiest([10_000, 60_000]), Cause::NoFreeCore);
        assert_eq!(busiest([10_000, 1_000]), Cause::Waiting);
    }

    #[test]
    fn the_busiest_other_thread_is_found() {
        static FOUND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let (tell, told) = std::sync::mpsc::channel();
        let spinning = std::thread::spawn(move || {
            // SAFETY: takes nothing and cannot fail.
            tell.send(unsafe { libc::gettid() } as u32).unwrap();
            let start = std::time::Instant::now();
            while !FOUND.load(Ordering::Relaxed) && start.elapsed().as_secs() < 5 {
                std::hint::spin_loop();
            }
        });
        let id = told.recv().unwrap();
        // It has done nothing yet, and other tests' threads have.
        let mut before = HashMap::from([(id, 0)]);
        std::thread::sleep(std::time::Duration::from_millis(200));
        for task in std::fs::read_dir("/proc/self/task").unwrap().flatten() {
            before.entry(task.file_name().to_str().unwrap().parse().unwrap()).or_insert(u64::MAX);
        }
        assert_eq!(busiest(&mut before), Some(id));
        FOUND.store(true, Ordering::Relaxed);
        assert!(before[&id] > 0);
        spinning.join().unwrap();
    }

    #[test]
    fn idle_gaps_leave_the_other_hitches_their_lines() {
        let mut written = [(0, 0); 3];
        let mut write = |us, cause| next_line(&mut written[allowance(us, cause, false)], 1).is_some();
        for n in 0..20 {
            assert_eq!(write(999_800, Cause::Waiting), n < LINES);
        }
        // The freeze on Play, and a long frame that was not spent waiting.
        assert!(write(345_000, Cause::Waiting));
        assert!(write(999_800, Cause::Cpu));
    }

    #[test]
    fn every_cause_has_its_name() {
        for (cause, name) in [
            (Cause::Call(Call::Textures), "textures"),
            (Cause::Cpu, "cpu"),
            (Cause::NoFreeCore, "no_free_core"),
            (Cause::PageFaults, "page_faults"),
            (Cause::Disk, "disk"),
            (Cause::OtherThread, "other_thread"),
            (Cause::Waiting, "waiting"),
            (Cause::Unknown, "unknown"),
            (Cause::Loading, "loading"),
        ] {
            assert_eq!(NAMES[cause.index()], name);
        }
    }

    /// The kernel's numbers, on this thread.
    #[test]
    fn a_thread_sees_what_it_did() {
        let measure = |run: fn()| {
            let (start, before) = (std::time::Instant::now(), used());
            run();
            (Frame::between(before, used(), [0; CALLS - WORK]), start.elapsed().as_micros() as u64)
        };
        let nap = || std::thread::sleep(std::time::Duration::from_millis(60));
        let (frame, us) = measure(nap);
        assert_eq!(frame.cause(us), Cause::Waiting, "{frame:?}");
        let (frame, us) = measure(|| timed(Call::Fence, || std::thread::sleep(std::time::Duration::from_millis(60))));
        assert_eq!(frame.cause(us), Cause::Call(Call::Fence), "{frame:?}");
        // The machine may be too busy to give this one a processor.
        let (frame, us) = measure(|| {
            let start = std::time::Instant::now();
            while start.elapsed().as_millis() < 60 {
                std::hint::spin_loop();
            }
        });
        assert!(matches!(frame.cause(us), Cause::Cpu | Cause::NoFreeCore), "{frame:?}");
    }
}
