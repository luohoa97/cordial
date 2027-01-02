//! `SIGTERM` and `SIGINT`, and a log line that says who sent one. From
//! [`hand_to_pump`] on they end the client the way closing its window does. Before
//! that nothing would look at a flag, so the signal ends the process as it does any
//! other program, and the launcher shows the crash page with that line in it.
//!
//! The names of the sender and its parent go on a line of their own, whose target
//! log reports leave out: they stay in the session's log and are never sent.
//!
//! The handler can run on any thread, holding any lock: no `tracing`, no allocation.

use std::ffi::{c_int, c_void};
use std::fmt::Write;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::crash_handler::Text;

static REQUESTED: AtomicBool = AtomicBool::new(false);
static PUMPED: AtomicBool = AtomicBool::new(false);

/// Take both signals. At the start of the process.
pub fn install() {
    for (signal, name) in [(libc::SIGTERM, "SIGTERM"), (libc::SIGINT, "SIGINT")] {
        // SAFETY: an all-zero sigaction is valid, and `on_stop` has the signature
        // SA_SIGINFO calls for.
        let rc = unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = on_stop as *const () as usize;
            action.sa_flags = libc::SA_SIGINFO | libc::SA_RESTART;
            libc::sigaction(signal, &action, std::ptr::null_mut())
        };
        if rc != 0 {
            tracing::warn!(target: "startup", "a {name} will not be handled: {}", std::io::Error::last_os_error());
        }
    }
}

/// The pump is about to run and will ask [`requested`]. Takes the signals again, in
/// case a library loaded since [`install`] took them.
pub fn hand_to_pump() {
    PUMPED.store(true, Ordering::Relaxed);
    install();
}

/// Whether one of the signals has asked the run to end.
pub fn requested() -> bool {
    REQUESTED.load(Ordering::Relaxed)
}

extern "C" fn on_stop(signal: c_int, info: *mut libc::siginfo_t, _context: *mut c_void) {
    // A second signal does not wait: the shutdown calls into the engine and may hang.
    if REQUESTED.swap(true, Ordering::Relaxed) {
        // SAFETY: `_exit` is async-signal-safe.
        unsafe { libc::_exit(1) };
    }
    let pumped = PUMPED.load(Ordering::Relaxed);
    // SAFETY: the kernel passes a valid `info`. The rest is async-signal-safe, and
    // the interrupted code gets its `errno` back.
    unsafe {
        let errno = *libc::__errno_location();
        report(signal, &*info, pumped);
        if !pumped {
            // Blocked in here, so it arrives as this returns.
            libc::signal(signal, libc::SIG_DFL);
            libc::raise(signal);
        }
        *libc::__errno_location() = errno;
    }
}

/// Written as log lines, which the launcher stamps. Log reports let through the
/// `startup` or `looper` one, with process ids, and not the `sender` one, with names.
fn report(signal: c_int, info: &libc::siginfo_t, pumped: bool) {
    let mut out = Text::<512>::new();
    let mut names = Text::<512>::new();
    let name = if signal == libc::SIGINT { "SIGINT" } else { "SIGTERM" };
    let _ = match pumped {
        true => write!(out, " INFO looper: {name} from "),
        false => write!(out, " WARN startup: {name} before Roblox was running, from "),
    };
    if info.si_code > 0 {
        let _ = write!(out, "the kernel, as for Ctrl-C in a terminal");
    } else {
        // SAFETY: any other code is a sent signal, which fills in the sender.
        match unsafe { info.si_pid() } {
            0 => {
                let _ = write!(out, "a process outside this container");
            }
            pid => {
                let _ = write!(names, " {} sender: ", if pumped { "INFO" } else { "WARN" });
                // The parent too, because `kill` and `pkill` say little by themselves.
                let parent = describe(pid, &mut out, &mut names);
                if parent > 0 {
                    let _ = write!(out, ", child of ");
                    let _ = write!(names, ", child of ");
                    describe(parent, &mut out, &mut names);
                }
                let _ = writeln!(names);
            }
        }
    }
    let _ = writeln!(out);
    out.flush();
    names.flush();
}

/// Write `process 12` to `out` and `process 12 "bash"` to `names`, and return its
/// parent, or 0 if that is not known.
fn describe(pid: c_int, out: &mut Text<512>, names: &mut Text<512>) -> c_int {
    let _ = write!(out, "process {pid}");
    let _ = write!(names, "process {pid}");
    let mut path = Text::<32>::new();
    let _ = write!(path, "/proc/{pid}/stat\0");
    let mut stat = [0u8; 512];
    // SAFETY: `path` ends in a NUL and `stat` is that long. A bad descriptor fails
    // the read and the close.
    let got = unsafe {
        let fd = libc::open(path.as_bytes().as_ptr().cast(), libc::O_RDONLY | libc::O_CLOEXEC);
        let got = libc::read(fd, stat.as_mut_ptr().cast(), stat.len());
        libc::close(fd);
        got
    };
    let Some((name, parent)) = name_and_parent(&stat[..got.max(0) as usize]) else {
        // It can have ended by now, as `kill` does at once.
        let _ = write!(names, ", whose name could not be read");
        return 0;
    };
    let _ = write!(names, " \"");
    names.printable(name);
    let _ = write!(names, "\"");
    parent
}

/// From a `/proc/<pid>/stat` line. The name can hold spaces and brackets.
fn name_and_parent(stat: &[u8]) -> Option<(&[u8], c_int)> {
    let open = stat.iter().position(|b| *b == b'(')?;
    let close = stat.iter().rposition(|b| *b == b')')?;
    let after = std::str::from_utf8(stat.get(close + 1..)?).ok()?;
    Some((stat.get(open + 1..close)?, after.split_ascii_whitespace().nth(1)?.parse().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stat_line_gives_the_name_and_the_parent() {
        assert_eq!(name_and_parent(b"12 (bash) S 10 12 12 0"), Some((&b"bash"[..], 10)));
        assert_eq!(name_and_parent(b"12 (a) (b c) R 7 12"), Some((&b"a) (b c"[..], 7)));
        assert_eq!(name_and_parent(b""), None);
        assert_eq!(name_and_parent(b"12 )( S 10"), None);
    }
}
