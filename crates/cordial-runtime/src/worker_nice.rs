//! Lower Roblox's worker threads, for machines with few CPU threads.
//!
//! Every engine thread inherits the client's nice value, so with two cores
//! `Main`, the thread that presents, queues for one behind the `RBX Worker`
//! threads.
//!
//! **Off unless asked for, because it is a trade.** Measured in Phantom Forces'
//! menu and free camera on two cores (four CPU threads), workers lowered by 5,
//! six runs each way: frames over 100 ms fell from 4-8 a run to 0-3, but
//! hitches of 12 to 25 ms at the return to the menu rose from 5-12 to 19-43.
//! A few long freezes become more short ones, and hitches while the camera
//! flies did not change.
//!
//! Scheduling is Cordial's to decide under ADR-001: nothing inside
//! `libroblox.so` is touched, only the kernel's per-thread nice of threads in
//! this process, through `setpriority`.
//!
//! Only a thread still at the nice of the process's first thread is lowered.
//! **Lowering is one-way for a normal user**: raising a nice back needs
//! `CAP_SYS_NICE`, so the setting is read at launch and restarting the client
//! is what undoes it.
//!
//! `CORDIAL_WORKER_NICE` is 0 to 10; unset or 0 is off. A bad value is reported
//! and counts as unset.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// The first sweep runs this long after [`start`], by which point the engine
/// has begun creating workers. Workers also appear later (a new place, a new
/// client script), so the sweep repeats every [`SWEEP_INTERVAL`] for the life
/// of the process.
const FIRST_SWEEP: Duration = Duration::from_secs(5);
const SWEEP_INTERVAL: Duration = Duration::from_secs(30);

/// The kernel's niceness ceiling (`setpriority(2)`), and the range
/// `CORDIAL_WORKER_NICE` accepts.
const NICE_MAX: i32 = 19;
const N_MAX: i32 = 10;

static STARTED: AtomicBool = AtomicBool::new(false);

/// Start the sweeper if the setting says to. Called once from the loader
/// before the engine loads; the first sweep's own delay is what places it
/// after the engine starts. N = 0 starts nothing and says nothing.
pub fn start() {
    if STARTED.swap(true, Ordering::Relaxed) {
        return;
    }
    let (n, complaint) = configured(std::env::var("CORDIAL_WORKER_NICE").ok().as_deref());
    if let Some(c) = complaint {
        tracing::warn!(target: "startup", "worker-nice: {c}");
    }
    if n == 0 {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("cordial-worker-nice".into())
        .spawn(move || {
            std::thread::sleep(FIRST_SWEEP);
            // Only this thread touches `reported`, so no lock is needed — and
            // no lock is ever held across a /proc read, which the pump thread
            // would feel.
            let mut reported = false;
            loop {
                match sweep(n, &mut reported) {
                    Sweep::Stopped => return,
                    Sweep::Continued => std::thread::sleep(SWEEP_INTERVAL),
                }
            }
        });
    if spawned.is_err() {
        tracing::warn!(target: "startup", "worker-nice: no thread to sweep with; worker priority is unchanged");
    }
}

/// The decision, separate from where it is read so it can be tested. A
/// thread is lowered when its trimmed name starts with `RBX Worker`, it is
/// still at the nice the process started with, and N is on.
fn decide(name: &str, thread_nice: i32, process_nice: i32, n: i32) -> Option<i32> {
    let target = process_nice.saturating_add(n).min(NICE_MAX);
    let eligible = name.trim().starts_with("RBX Worker") && thread_nice == process_nice;
    (eligible && target > thread_nice).then_some(target)
}

/// The value of N from the environment, and a complaint when it was bad.
fn configured(raw: Option<&str>) -> (i32, Option<String>) {
    match raw.map(str::trim) {
        None | Some("") => (0, None),
        Some(v) => match v.parse::<i32>() {
            Ok(n) if (0..=N_MAX).contains(&n) => (n, None),
            _ => (
                0,
                Some(format!("CORDIAL_WORKER_NICE={v:?} is not a whole number from 0 to {N_MAX}; left off")),
            ),
        },
    }
}

enum Sweep {
    Continued,
    Stopped,
}

/// One pass over this process's threads. Lower every eligible one, report
/// the first pass that changed anything once, and give up quietly after a
/// `setpriority` failure has been said once.
fn sweep(n: i32, reported: &mut bool) -> Sweep {
    let Some(process_nice) = own_nice() else {
        return Sweep::Continued;
    };
    let Ok(entries) = std::fs::read_dir("/proc/self/task") else {
        return Sweep::Continued;
    };
    let mut changed = 0;
    for entry in entries.flatten() {
        let dir = entry.path();
        // A thread that exits between the readdir and these reads simply is
        // not seen this pass; the next one is 30 s away.
        let Ok(comm) = std::fs::read_to_string(dir.join("comm")) else { continue };
        let Ok(stat) = std::fs::read_to_string(dir.join("stat")) else { continue };
        let Some(thread_nice) = stat_nice(&stat) else { continue };
        let Some(target) = decide(&comm, thread_nice, process_nice, n) else { continue };
        let Ok(tid) = entry.file_name().to_string_lossy().parse::<libc::id_t>() else { continue };
        // SAFETY: a scheduling syscall against this process's own thread ids;
        // no engine code is touched, which is what ADR-001 reserves to Cordial.
        let rc = unsafe { libc::setpriority(libc::PRIO_PROCESS, tid, target) };
        if rc != 0 {
            let e = std::io::Error::last_os_error();
            if e.raw_os_error() == Some(libc::ESRCH) {
                continue; // the thread ended since its name was read
            }
            tracing::warn!(target: "startup", "worker-nice: setpriority failed for a worker thread ({e}); giving up");
            return Sweep::Stopped;
        }
        changed += 1;
    }
    if changed > 0 && !*reported {
        *reported = true;
        tracing::debug!(
            target: "startup",
            "worker-nice: lowered {changed} RBX Worker threads by {n} (nice {process_nice} -> {})",
            process_nice.saturating_add(n).min(NICE_MAX)
        );
    }
    Sweep::Continued
}

/// The process's own nice, from `/proc/self/stat` rather than `getpriority`:
/// the kernel answers -1 both for "the nice is -1" and for failure, and those
/// cannot be told apart without touching errno across the call.
fn own_nice() -> Option<i32> {
    stat_nice(&std::fs::read_to_string("/proc/self/stat").ok()?)
}

/// The nice value of a `/proc` stat line: field 19, reached by splitting what
/// follows the last `)`, because comm can hold spaces and parentheses itself.
fn stat_nice(stat: &str) -> Option<i32> {
    let after = stat.rfind(')')? + 1;
    let mut fields = stat[after..].split_whitespace();
    // After comm: state, ppid, pgrp, session, tty, tpgid, flags, minflt,
    // cminflt, majflt, cmajflt, utime, stime, cutime, cstime, priority, nice.
    fields.nth(16)?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_worker_left_at_the_process_nice_is_lowered() {
        assert_eq!(decide("RBX Worker Thread", 0, 0, 5), Some(5));
        assert_eq!(decide("RBX Worker", 3, 3, 5), Some(8));
    }

    #[test]
    fn everything_else_is_left_alone() {
        assert_eq!(decide("Main", 0, 0, 5), None);
        assert_eq!(decide("RBX Renderer", 0, 0, 5), None);
        // An RBX Worker someone already gave another nice.
        assert_eq!(decide("RBX Worker Thread", -2, 0, 5), None);
        // N off.
        assert_eq!(decide("RBX Worker Thread", 0, 0, 0), None);
    }

    #[test]
    fn the_target_is_capped_and_the_name_may_carry_trailing_newline() {
        assert_eq!(decide("RBX Worker Thread\n", 0, 0, 5), Some(5));
        assert_eq!(decide("RBX Worker Thread", 17, 17, 5), Some(19));
        assert_eq!(decide("RBX Worker Thread", 19, 19, 5), None, "nothing left to lower");
    }

    #[test]
    fn the_setting_is_off_unless_a_valid_number_says_otherwise() {
        for (raw, n) in [(None, 0), (Some(""), 0), (Some("0"), 0), (Some(" 5 "), 5), (Some("10"), 10)] {
            assert_eq!(configured(raw), (n, None), "{raw:?}");
        }
        for bad in ["11", "-1", "abc", "5.5"] {
            let (n, complaint) = configured(Some(bad));
            assert_eq!(n, 0, "{bad}");
            assert!(complaint.is_some(), "{bad} must be reported");
        }
    }

    #[test]
    fn the_nice_is_the_seventeenth_field_after_comm() {
        // pid (comm) state ppid pgrp session tty tpgid flags minflt cminflt
        // majflt cmajflt utime stime cutime cstime priority nice: field 19.
        let line = "4321 (RBX Worker Thre) S 1 4321 4321 0 -1 4194304 100 0 0 0 \
                    0 0 0 0 -5 7";
        assert_eq!(stat_nice(line), Some(7));
        // comm may hold a parenthesis: the last one ends it.
        let tricky = "4321 (a)b) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 0 -3";
        assert_eq!(stat_nice(tricky), Some(-3));
        assert_eq!(stat_nice("nonsense"), None);
        // And against the kernel itself.
        let real = unsafe { libc::getpriority(libc::PRIO_PROCESS, 0) };
        let stat = std::fs::read_to_string("/proc/thread-self/stat").unwrap();
        assert_eq!(stat_nice(&stat), Some(real));
    }
}
