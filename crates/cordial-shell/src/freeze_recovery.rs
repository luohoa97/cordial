//! Recognising the signed-in startup freeze (#92) from the engine's own log,
//! and deciding how often to restart.
//!
//! A frozen client logs `Forcing finalize` and then nothing: no output, no CPU,
//! no exit. A healthy run logs `[Graphics] RenderView destroyed[1]` before that
//! line, and `~UgcExperienceController` within about 0.1 s after it
//! (`docs/analysis/startup-freeze-capture.md`), so five seconds is a wide
//! margin. Nothing is hooked: the engine writes this file into a directory
//! Cordial made. The reader repeats `cordial_runtime::game_log`, whose crate
//! depends on this one.
//!
//! Restarting does not fix the race, whose cause is still INFERRED, and a
//! recovery says nothing about how often it is lost.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime};

/// The first line of the finalize the engine begins once settings and flags
/// have loaded. Matched on the prefix: the state number after it is the engine's
/// and has been `1` in every log, but nothing here depends on it.
const FINALIZE: &str = "[FLog::SingleSurfaceApp] Forcing finalize";

/// Logged on the finalize thread inside `~SurfaceController[_:1]` when the first
/// app's render view is released. Present before `Forcing finalize` in 22 of 22
/// healthy signed-in logs and absent from all 19 frozen ones.
const RENDER_VIEW_DESTROYED: &str = "[FLog::Graphics] RenderView destroyed[1]";

/// The controller's destructor, which only runs once the finalize has finished.
const CONTROLLER_DESTROYED: &str = "~UgcExperienceController";

/// How long a finalize may go without its destructor before it is called stuck.
pub const FROZEN_AFTER: Duration = Duration::from_secs(5);

/// Restarts per press of Play before giving up, so at most three attempts. How
/// often a start freezes varied from none to most of them by setup
/// (`docs/analysis/startup-freeze-capture.md`), so three can still all freeze.
pub const MAX_RESTARTS: u32 = 2;

/// How long the shell keeps reading a new client's log before it stops looking.
/// The engine reaches `Forcing finalize` within seconds of its log appearing,
/// so this is a bound on a client that never gets there, not a deadline.
pub const WATCH_FOR: Duration = Duration::from_secs(120);

/// What the log shows so far. Pure over the text, and the whole of the format
/// knowledge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scan {
    /// The first `Forcing finalize` has not been logged yet.
    Undecided,
    /// It has, nothing released the first app's render view before it, and the
    /// controller's destructor has not followed. Frozen if it stays this way.
    Finalizing,
    /// The finalize is the healthy one: either the render view was released
    /// first, or the destructor has run.
    Healthy,
}

/// Read the log so far. Only the first `Forcing finalize` decides: a played
/// session logs another at teardown, with the render view long released, and
/// must not turn frozen.
pub fn scan(log: &str) -> Scan {
    let mut render_view_released = false;
    let mut finalizing = false;
    for line in log.lines() {
        if !finalizing {
            if line.contains(RENDER_VIEW_DESTROYED) {
                render_view_released = true;
            } else if line.contains(FINALIZE) {
                if render_view_released {
                    return Scan::Healthy;
                }
                finalizing = true;
            }
        } else if line.contains(CONTROLLER_DESTROYED) {
            return Scan::Healthy;
        }
    }
    if finalizing {
        Scan::Finalizing
    } else {
        Scan::Undecided
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Undecided,
    Healthy,
    Frozen,
}

/// Turns successive [`Scan`]s into a verdict, since "no destructor yet" means
/// frozen only after [`FROZEN_AFTER`]. `now` is time since the watch began, so
/// tests need not wait. A decision stays made: a client being stopped must not
/// be un-declared by a destructor line printed as it dies.
#[derive(Debug, Default)]
pub struct Watch {
    finalizing_since: Option<Duration>,
    decided: Option<Verdict>,
}

impl Watch {
    pub fn observe(&mut self, scan: Scan, now: Duration) -> Verdict {
        if let Some(v) = self.decided {
            return v;
        }
        let verdict = match scan {
            Scan::Undecided => Verdict::Undecided,
            Scan::Healthy => Verdict::Healthy,
            Scan::Finalizing => {
                let since = *self.finalizing_since.get_or_insert(now);
                if now.saturating_sub(since) >= FROZEN_AFTER {
                    Verdict::Frozen
                } else {
                    Verdict::Undecided
                }
            }
        };
        if verdict != Verdict::Undecided {
            self.decided = Some(verdict);
        }
        verdict
    }
}

/// What to do about a client that froze, given how many restarts this press of
/// Play has already used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Start it again. `attempt` is the number of the launch about to happen,
    /// counting the first as 1, and `of` is how many there can be in all.
    Restart {
        attempt: u32,
        of: u32,
    },
    GiveUp,
}

pub fn after_freeze(restarts_so_far: u32) -> Next {
    if restarts_so_far >= MAX_RESTARTS {
        Next::GiveUp
    } else {
        Next::Restart { attempt: restarts_so_far + 2, of: MAX_RESTARTS + 1 }
    }
}

/// The one line the user is shown while the client is started again.
pub fn status_line(attempt: u32, of: u32) -> String {
    format!("Roblox got stuck starting. Restarting it ({attempt} of {of}).")
}

pub const GIVE_UP_HEADING: &str = "Roblox keeps getting stuck starting";

/// What the user is told when every attempt froze.
pub fn give_up_body() -> String {
    format!(
        "Roblox got stuck while starting {} times in a row, and Cordial stopped it each time. \
         This is a known problem on some starts (issue 92 on Cordial's GitHub) and Cordial \
         does not yet know how to prevent it. Pressing Play again usually works. To stop \
         Cordial restarting a stuck start on its own, set CORDIAL_NO_FREEZE_RESTART=1.",
        MAX_RESTARTS + 1
    )
}

/// `CORDIAL_NO_FREEZE_RESTART=1` turns the recovery off, so a freeze can be
/// measured as a freeze rather than recovered from.
pub fn enabled(no_restart: Option<&str>) -> bool {
    !matches!(no_restart, Some("1") | Some("true") | Some("yes"))
}

/// Where the engine writes its logs for this profile, matching
/// `cordial_runtime::profile::engine_data`, including `CORDIAL_FILES_DIR`,
/// which the client inherits.
pub fn logs_dir(profile_dir: &Path, build: crate::profile::Build) -> PathBuf {
    std::env::var_os("CORDIAL_FILES_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| crate::profile::engine_root(profile_dir, build).join("data"))
        .join("files/appData/logs")
}

/// The newest `*.log` in `dir` written at or after `since`. Without `since`, a
/// relaunch would read the frozen log of the client it just stopped and be
/// judged frozen at once.
fn newest_log_since(dir: &Path, since: SystemTime) -> Option<PathBuf> {
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "log") {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else { continue };
        if modified < since {
            continue;
        }
        if best.as_ref().is_none_or(|(t, _)| modified > *t) {
            best = Some((modified, path));
        }
    }
    best.map(|(_, p)| p)
}

/// Read at most this much of a log. A frozen start is a few hundred lines and a
/// healthy one a few thousand; the cap is for a log that is not either.
const READ_CAP: u64 = 8 * 1024 * 1024;

/// Debug builds only: read this file instead of the engine's log, so tests can
/// produce a freeze. Compiled out of release builds, so a shipped shell cannot
/// be told a client is frozen when it is not.
#[cfg(debug_assertions)]
fn test_log() -> Option<PathBuf> {
    std::env::var_os("CORDIAL_FREEZE_TEST_LOG").map(PathBuf::from)
}

#[cfg(not(debug_assertions))]
fn test_log() -> Option<PathBuf> {
    None
}

/// Reads one client's log and keeps its [`Watch`].
pub struct Supervisor {
    dir: PathBuf,
    since: SystemTime,
    began: Instant,
    watch: Watch,
}

impl Supervisor {
    /// Begin watching a client that is being started now. Take it *before* the
    /// spawn so a log the new client writes cannot predate `since`.
    pub fn new(dir: PathBuf) -> Self {
        Self { dir, since: SystemTime::now(), began: Instant::now(), watch: Watch::default() }
    }

    pub fn timed_out(&self) -> bool {
        self.began.elapsed() >= WATCH_FOR
    }

    /// Look at the log once. Never blocks for longer than one file read, and
    /// every failure to read is "nothing yet": the log does not exist for the
    /// first seconds of a start.
    pub fn poll(&mut self) -> Verdict {
        let path = match test_log() {
            Some(p) => Some(p),
            None => newest_log_since(&self.dir, self.since),
        };
        let Some(path) = path else { return Verdict::Undecided };
        let Ok(file) = std::fs::File::open(&path) else { return Verdict::Undecided };
        let mut bytes = Vec::new();
        if std::io::Read::read_to_end(&mut std::io::Read::take(file, READ_CAP), &mut bytes).is_err() {
            return Verdict::Undecided;
        }
        // Cut short, so the line that says it is healthy may be in the rest.
        if bytes.len() as u64 == READ_CAP {
            return Verdict::Undecided;
        }
        self.watch.observe(scan(&String::from_utf8_lossy(&bytes)), self.began.elapsed())
    }
}

/// Ask a client the shell started to exit, with `SIGTERM`. Refuses a pid that
/// is not `cordial-run`, next to the `kill` rather than at the call site, as
/// `profile::Holder::ask_to_stop` does.
pub fn terminate(pid: u32) -> Result<(), String> {
    signal(pid, libc::SIGTERM)
}

/// The escalation, for a frozen engine that ignores `SIGTERM`. A start that
/// froze before it loaded a game has nothing worth a graceful shutdown.
pub fn kill(pid: u32) -> Result<(), String> {
    signal(pid, libc::SIGKILL)
}

fn signal(pid: u32, sig: libc::c_int) -> Result<(), String> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let failed = |e: std::io::Error| format!("could not signal process {pid}: {e}");
    // Held from before the check, so the signal cannot reach a process that got the
    // same number after it.
    // SAFETY: takes no pointer, and the descriptor it returns is nobody else's.
    let process = unsafe {
        match libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) {
            -1 => return Err(failed(std::io::Error::last_os_error())),
            fd => OwnedFd::from_raw_fd(fd as libc::c_int),
        }
    };
    let exe = std::fs::read_link(format!("/proc/{pid}/exe")).map_err(|e| format!("process {pid}: {e}"))?;
    if exe.file_name().and_then(|n| n.to_str()) != Some("cordial-run") {
        return Err(format!("process {pid} is not cordial-run ({}), so it was left alone", exe.display()));
    }
    let info = std::ptr::null::<libc::siginfo_t>();
    // SAFETY: `process` is open and a null `info` is allowed. The worst case is ESRCH,
    // the process having exited already.
    if unsafe { libc::syscall(libc::SYS_pidfd_send_signal, process.as_raw_fd(), sig, info, 0) } != 0 {
        let e = std::io::Error::last_os_error();
        if e.raw_os_error() != Some(libc::ESRCH) {
            return Err(failed(e));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
