//! Why a frame was late: what the presenting thread did since the frame before.
//!
//! [`super::frame_pacing`] decides what a hitch is. Each one gets a line under the
//! log target `hitch`, at most [`LINES`] a minute, and is counted by cause in the
//! health line. Every frame costs two small system calls, and each timed Vulkan
//! call two clock reads.
//!
//! The cause is the largest part of the frame, so it says where the time went and
//! not why. `waiting` is what is left over: the thread slept outside the timed
//! calls, for another of Roblox's threads, its frame limit or, in VR, the headset.

use std::cell::Cell;
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

/// Lines a minute. The health line counts the rest.
const LINES: u32 = 10;
/// Hitches this soon after a start, join or leave are counted as `loading`.
const LOADING_NS: u64 = 10_000_000_000;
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
    Waiting,
    /// Another thread presented the frame before.
    Unknown,
    /// Only for the health line, see [`LOADING_NS`].
    Loading,
}

/// As the log has them: the calls, then the causes after [`Cause::Call`].
const NAMES: [&str; CALLS + 7] = [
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
            Cause::Waiting => CALLS + 4,
            Cause::Unknown => CALLS + 5,
            Cause::Loading => CALLS + 6,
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
    static SCHEDSTAT: Option<std::fs::File> = std::fs::File::open("/proc/thread-self/schedstat").ok();
}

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
}

fn used() -> Used {
    // SAFETY: a `rusage` is integers, for which zero is a value.
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `usage` is live and writable for the call.
    unsafe { libc::getrusage(libc::RUSAGE_THREAD, &mut usage) };
    let us = |t: libc::timeval| t.tv_sec as u64 * 1_000_000 + t.tv_usec as u64;
    // The second number of three. Zero on a kernel that does not count it.
    let no_core = SCHEDSTAT.with(|file| {
        let mut text = [0u8; 80];
        let n = file.as_ref()?.read_at(&mut text, 0).ok()?;
        std::str::from_utf8(&text[..n]).ok()?.split_whitespace().nth(1)?.parse::<u64>().ok()
    });
    Used {
        cpu: us(usage.ru_utime) + us(usage.ru_stime),
        no_core: no_core.unwrap_or(0) / 1000,
        faults: usage.ru_minflt as u64,
        disk_faults: usage.ru_majflt as u64,
        calls: IN_CALLS.get(),
    }
}

/// End a frame that began at `last`, on the thread that presents it. `None` if
/// that one was presented by another thread.
pub fn end_frame(now: u64, last: u64) -> Option<Frame> {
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
            },
            elsewhere: std::array::from_fn(|i| worked[i].saturating_sub(calls[WORK + i])),
        }
    }

    /// The largest part of a frame that took `us`.
    fn cause(&self, us: u64) -> Cause {
        let Used { cpu, no_core, faults, disk_faults, calls } = self.used;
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
            // That this thread waited for that work is INFERRED from the times.
            Some((_, Cause::Waiting)) => std::iter::zip(self.elsewhere, work)
                .max_by_key(|&(us, _)| us)
                .filter(|&(worked, _)| worked * 2 >= us)
                .map_or(Cause::Waiting, |(_, call)| Cause::Call(call)),
            largest => largest.map_or(Cause::Unknown, |(_, cause)| cause),
        }
    }

    /// Every number behind the cause, in milliseconds.
    fn describe(&self) -> String {
        let ms = |us: u64| us as f64 / 1000.0;
        let list = |names: &[&str], us: &[u64]| {
            std::iter::zip(names, us).map(|(name, &us)| format!("{name}={:.1}", ms(us))).collect::<Vec<_>>().join(" ")
        };
        format!(
            "cpu={:.1} no_free_core={:.1} {}; other threads {}; faults={} disk_faults={}",
            ms(self.used.cpu),
            ms(self.used.no_core),
            list(&NAMES[..CALLS], &self.used.calls),
            list(&NAMES[WORK..CALLS], &self.elsewhere),
            self.used.faults,
            self.used.disk_faults,
        )
    }
}

/// Count and log a hitch of `us` that ended at `now`.
pub fn report(now: u64, us: u32, frame: Option<Frame>) {
    static LINE: Mutex<(u64, u32)> = Mutex::new((0, 0));
    let cause = frame.map_or(Cause::Unknown, |frame| frame.cause(us.into()));
    let since = now.saturating_sub(LOADING_FROM_NS.load(Ordering::Relaxed));
    let loading = since < LOADING_NS;
    TOTALS[if loading { Cause::Loading } else { cause }.index()].fetch_add(1, Ordering::Relaxed);
    let minute = now / 60_000_000_000;
    let mut line = LINE.lock().unwrap_or_else(|e| e.into_inner());
    if line.0 != minute {
        *line = (minute, 0);
    }
    line.1 += 1;
    if line.1 > LINES {
        return;
    }
    tracing::info!(
        target: "hitch",
        "{:.1} ms, mostly {}: {}{}{}",
        f64::from(us) / 1000.0,
        NAMES[cause.index()],
        frame.map(|frame| frame.describe()).unwrap_or_default(),
        if loading { format!("; {} s after a start, join or leave", since / 1_000_000_000) } else { String::new() },
        if line.1 == LINES { "; no more of these lines this minute" } else { "" },
    );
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
    }

    #[test]
    fn every_cause_has_its_name() {
        for (cause, name) in [
            (Cause::Call(Call::Textures), "textures"),
            (Cause::Cpu, "cpu"),
            (Cause::NoFreeCore, "no_free_core"),
            (Cause::PageFaults, "page_faults"),
            (Cause::Disk, "disk"),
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
