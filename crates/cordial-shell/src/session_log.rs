//! What the launcher remembers about this session, for the log export.
//!
//! **The launcher used to keep no log.** Everything it says goes to its own
//! stdout and stderr, which on a desktop launch is the journal and under
//! Flatpak is nowhere a user knows to look, and a session's output lived only
//! in memory -- so a client that crashed, followed by the user restarting
//! Cordial to report it, had already lost the run being reported.
//!
//! So the launcher now writes one file per session under
//! `$XDG_STATE_HOME/cordial/logs/` ([`logs_dir`]), and keeps two small rings in
//! memory for the Report a Problem screen (see [`crate::log_export`]):
//!
//! - the session file holds everything the launcher printed, by teeing its
//!   stdout and stderr; the client's output is echoed to the launcher's
//!   stdout, so it holds every client run too;
//! - the most recent client run's output tail, the very buffer the crash page
//!   reads;
//! - the last few `[cordial] health:` lines, which the client prints every
//!   thirty seconds and which scroll out of everything else in a long game.
//!
//! **Every line is stamped and redacted before it reaches the disk.** The stamp
//! is RFC 3339 local time with milliseconds and the UTC offset, the shape
//! `native/liblog.cpp` writes and `tracing` would, so one sort orders the lot
//! and a log read in another timezone is not an hour off. The redaction is
//! [`crate::log_export::Redactor::redact_line`] without the learning pass: the
//! client can print typed text and cookie values, and a file that sits in a
//! user's home is one they will attach to an issue without reading. The rings
//! stay raw and are redacted at export as before.
//!
//! ## The tee, and what it changes
//!
//! Capturing `eprintln!` means standing between the process and its stderr,
//! because there is no logging layer in the shell to hook. [`install`] points
//! fd 1 and fd 2 at pipes and forwards every byte to the original descriptors
//! from a thread. The cost is that the two streams are no longer terminals as
//! far as `isatty` can tell, so GLib stops colouring its warnings. Everything
//! still arrives where it did, unstamped and unredacted, exactly as printed.
//! `CORDIAL_NO_LOG_CAPTURE=1` skips the whole thing, file included, which is
//! the control for "did the tee change this".

use std::collections::VecDeque;
use std::io::{Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};

/// Session files kept on disk. Older ones are deleted when a new one opens.
const KEPT_SESSIONS: usize = 10;
/// A session file past this is renamed to `.log.1` (replacing any earlier one)
/// and started again, so a runaway print keeps the end of the session, which
/// is where a crash is, and the directory stays under
/// `KEPT_SESSIONS * 2 * ROLL_BYTES` however long Cordial runs. A normal
/// session is a few hundred kilobytes.
const ROLL_BYTES: u64 = 16 * 1024 * 1024;
/// Health lines kept, newest last.
const HEALTH_LINES: usize = 40;
/// A line longer than this is cut. A runaway line must not be what fills the
/// memory of the process whose job is to still be alive to report it.
const MAX_LINE: usize = 4096;

/// The shared type of the client-output tail `launch.rs` keeps per instance.
pub type Tail = Arc<Mutex<VecDeque<String>>>;

struct State {
    /// `None` until the first line, and again for good after a write fails.
    file: Mutex<Option<SessionFile>>,
    /// Whether the file has been tried, so a failure is not retried per line.
    opened: OnceLock<()>,
    health: Mutex<VecDeque<String>>,
    last_client: Mutex<Option<(Tail, String)>>,
}

struct SessionFile {
    path: PathBuf,
    file: std::fs::File,
    written: u64,
}

fn state() -> &'static State {
    static STATE: OnceLock<State> = OnceLock::new();
    STATE.get_or_init(|| State {
        file: Mutex::new(None),
        opened: OnceLock::new(),
        health: Mutex::new(VecDeque::new()),
        last_client: Mutex::new(None),
    })
}

/// `$XDG_STATE_HOME/cordial/logs`, or `~/.local/state/cordial/logs`. Under
/// Flatpak `XDG_STATE_HOME` is the app's own `~/.var/app/<id>/.local/state`.
pub fn logs_dir() -> Option<PathBuf> {
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(state.join("cordial/logs"))
}

/// The session files in `dir`, newest first. Names carry a basic-format ISO
/// 8601 stamp, so name order is time order.
pub fn session_files(dir: &std::path::Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut files: Vec<PathBuf> = read
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("cordial-") && n.ends_with(".log"))
        })
        .collect();
    files.sort_by(|a, b| b.cmp(a));
    files
}

/// Delete all but the newest `keep` sessions, with their `.1` rollovers.
fn prune(dir: &std::path::Path, keep: usize) {
    for old in session_files(dir).into_iter().skip(keep) {
        let _ = std::fs::remove_file(old.with_extension("log.1"));
        let _ = std::fs::remove_file(old);
    }
}

fn open_session_file() -> std::io::Result<SessionFile> {
    let dir = logs_dir().ok_or_else(|| std::io::Error::other("neither XDG_STATE_HOME nor HOME is set"))?;
    std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;
    prune(&dir, KEPT_SESSIONS - 1);
    let name = gtk4::glib::DateTime::now_local()
        .and_then(|d| d.format("cordial-%Y%m%dT%H%M%S.log"))
        .map_err(|e| std::io::Error::other(e.to_string()))?;
    let path = dir.join(name.as_str());
    let file = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(&path)?;
    let written = file.metadata().map(|m| m.len()).unwrap_or(0);
    Ok(SessionFile { path, file, written })
}

/// Local wall-clock as RFC 3339 with milliseconds and the UTC offset,
/// `2026-12-21T14:03:22.123-05:00`: the shape `native/liblog.cpp` writes.
pub fn stamp() -> String {
    let Ok(now) = gtk4::glib::DateTime::now_local() else { return "????-??-??T??:??:??.???".into() };
    format!(
        "{}.{:03}{}",
        now.format("%Y-%m-%dT%H:%M:%S").unwrap_or_default(),
        now.microsecond() / 1000,
        now.format("%:z").unwrap_or_default()
    )
}

/// Whether a line already begins with an RFC 3339 stamp, as `liblog` writes.
/// Doubling it would be worse than not stamping at all -- a reader who sees
/// two clocks stops trusting either.
pub fn already_stamped(line: &str) -> bool {
    let b = line.as_bytes();
    b.len() >= 19
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && b[13] == b':'
        && b[16] == b':'
        && [0, 1, 2, 3, 5, 6, 8, 9, 11, 12, 14, 15, 17, 18].iter().all(|&i| b[i].is_ascii_digit())
}

fn redactor() -> &'static crate::log_export::Redactor {
    static REDACTOR: OnceLock<crate::log_export::Redactor> = OnceLock::new();
    REDACTOR.get_or_init(|| crate::log_export::Redactor::new(crate::log_export::Identity::here()))
}

/// One line as the session file holds it: cut, stamped, redacted, with its
/// newline. The stamp is split off before redacting, because a session line
/// is replaced whole by a marker and would otherwise lose its time.
fn file_line(line: &str, redactor: &crate::log_export::Redactor) -> String {
    let line = cut_line(line);
    let (when, what) = match line.split_once(' ') {
        Some((when, what)) if already_stamped(&line) => (when.to_string(), what),
        _ => (stamp(), line.as_str()),
    };
    format!("{when} {}\n", redactor.redact_line(what))
}

/// Append one line to the session file, stamped and redacted. Silent on
/// failure: this runs on the thread that forwards stderr, so a complaint
/// printed from here would come straight back through it.
fn write_line(line: &str) {
    let st = state();
    let mut guard = st.file.lock().unwrap_or_else(|e| e.into_inner());
    st.opened.get_or_init(|| *guard = open_session_file().ok());
    let Some(session) = guard.as_mut() else { return };
    let text = file_line(line, redactor());
    if session.written + text.len() as u64 > ROLL_BYTES {
        let rolled = session.path.with_extension("log.1");
        let reopened = std::fs::rename(&session.path, &rolled).and_then(|_| {
            std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(&session.path)
        });
        match reopened {
            Ok(file) => {
                session.file = file;
                session.written = 0;
            }
            Err(_) => {
                *guard = None;
                return;
            }
        }
    }
    if session.file.write_all(text.as_bytes()).is_err() {
        *guard = None;
        return;
    }
    session.written += text.len() as u64;
}

/// `line`, cut to [`MAX_LINE`] with a marker if it is longer.
fn cut_line(line: &str) -> String {
    let mut line = line.to_string();
    if line.len() > MAX_LINE {
        let mut cut = MAX_LINE;
        while !line.is_char_boundary(cut) {
            cut -= 1;
        }
        line.truncate(cut);
        line.push_str(" ...(line cut)");
    }
    line
}

fn push(ring: &Mutex<VecDeque<String>>, cap: usize, line: &str) {
    let line = cut_line(line);
    let mut ring = ring.lock().unwrap_or_else(|e| e.into_inner());
    if ring.len() == cap {
        ring.pop_front();
    }
    ring.push_back(line);
}

/// Record one line the launcher printed.
pub fn launcher_line(line: &str) {
    write_line(line);
}

/// Record one `[cordial] health:` line from a client, if it is one.
pub fn health_line(line: &str) {
    if line.contains("[cordial] health:") {
        push(&state().health, HEALTH_LINES, line);
    }
}

/// Note that `tail` is now the newest client's output, and what it was started
/// with. Older clients keep writing into their own buffers, which are no longer
/// reachable from here: the export is about the most recent run.
pub fn set_last_client(tail: Tail, command_line: &str) {
    *state().last_client.lock().unwrap_or_else(|e| e.into_inner()) = Some((tail, command_line.to_string()));
}

/// The last health lines, oldest first.
pub fn health_lines() -> Vec<String> {
    state().health.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect()
}

/// The newest client's output tail and the command it was started with, or
/// `None` if no client has been started this session.
pub fn last_client() -> Option<(Vec<String>, String)> {
    let guard = state().last_client.lock().unwrap_or_else(|e| e.into_inner());
    let (tail, command) = guard.as_ref()?;
    let lines = tail.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect();
    Some((lines, command.clone()))
}

/// Start keeping the launcher's own output. Call once, early, in the process
/// that shows the window. Idempotent, and a failure to set up leaves the
/// process exactly as it was.
pub fn install() {
    static ONCE: OnceLock<()> = OnceLock::new();
    if std::env::var_os("CORDIAL_NO_LOG_CAPTURE").is_some() {
        return;
    }
    ONCE.get_or_init(|| {
        for fd in [libc::STDOUT_FILENO, libc::STDERR_FILENO] {
            if let Err(e) = tee(fd) {
                // Nothing has changed for this descriptor if it failed before
                // the dup2, which is the only step that can; say so on the
                // stream that still works.
                eprintln!("[cordial] not keeping a copy of fd {fd} for the log export: {e}");
            }
        }
    });
}

/// Replace `fd` with a pipe whose reader forwards to the old descriptor and
/// records each line.
fn tee(fd: i32) -> std::io::Result<()> {
    // SAFETY: plain descriptor plumbing. Every fd opened here is either closed
    // below or owned by the reader thread for the life of the process.
    unsafe {
        let saved = libc::dup(fd);
        if saved < 0 {
            return Err(std::io::Error::last_os_error());
        }
        let mut ends = [0i32; 2];
        if libc::pipe2(ends.as_mut_ptr(), libc::O_CLOEXEC) != 0 {
            let e = std::io::Error::last_os_error();
            libc::close(saved);
            return Err(e);
        }
        if libc::dup2(ends[1], fd) < 0 {
            let e = std::io::Error::last_os_error();
            libc::close(saved);
            libc::close(ends[0]);
            libc::close(ends[1]);
            return Err(e);
        }
        libc::close(ends[1]);
        let reader = ends[0];
        std::thread::Builder::new().name("log-tee".into()).spawn(move || forward(reader, saved)).map(|_| ())
    }
}

/// Read `reader` to EOF, writing each chunk to `out` and recording complete
/// lines. **Keeps draining if `out` has gone**: a reader that stopped on a
/// write error would fill the pipe and block the launcher's next `println!`,
/// which is a much worse failure than losing the terminal.
fn forward(reader: i32, out: i32) {
    use std::os::fd::FromRawFd;
    // SAFETY: both descriptors were created by `tee` and are owned here.
    let mut input = unsafe { std::fs::File::from_raw_fd(reader) };
    let mut output = unsafe { std::fs::File::from_raw_fd(out) };
    let mut buf = [0u8; 8192];
    let mut pending: Vec<u8> = Vec::new();
    let mut out_ok = true;
    loop {
        let n = match input.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        if out_ok {
            use std::io::Write;
            if output.write_all(&buf[..n]).is_err() {
                out_ok = false;
            }
        }
        pending.extend_from_slice(&buf[..n]);
        while let Some(at) = pending.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = pending.drain(..=at).collect();
            let text = String::from_utf8_lossy(&line[..line.len() - 1]);
            launcher_line(text.trim_end_matches('\r'));
        }
        if pending.len() > MAX_LINE * 4 {
            launcher_line(&String::from_utf8_lossy(&pending));
            pending.clear();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_ring_drops_its_oldest_line_and_cuts_a_runaway_one() {
        let ring = Mutex::new(VecDeque::new());
        for i in 0..5 {
            push(&ring, 3, &format!("line {i}"));
        }
        let kept: Vec<_> = ring.lock().unwrap().iter().cloned().collect();
        assert_eq!(kept, ["line 2", "line 3", "line 4"]);

        push(&ring, 3, &"x".repeat(MAX_LINE * 2));
        let last = ring.lock().unwrap().back().cloned().unwrap();
        assert!(last.len() < MAX_LINE + 32 && last.ends_with("(line cut)"), "{}", last.len());
    }

    #[test]
    fn a_stamp_is_rfc3339_and_is_recognised_as_one() {
        let now = stamp();
        // 2026-12-21T14:03:22.123-05:00
        assert_eq!(now.len(), 29, "{now}");
        assert!(already_stamped(&format!("{now} [cordial] app ready: Startup")), "{now}");
        assert!(already_stamped("2026-12-21T14:03:22.123+00:00 I/Roblox hi"));
        // The old liblog shape, an engine line with no clock, and a date alone.
        assert!(!already_stamped("14:03:22.123 I/Roblox hi"));
        assert!(!already_stamped("[cordial] health: 1 presents"));
        assert!(!already_stamped("2026-12-21 something"));
    }

    #[test]
    fn a_redacted_line_keeps_its_stamp_and_an_unstamped_one_gets_one() {
        let r = crate::log_export::Redactor::default();
        let session = file_line("2026-12-21T13:38:53.801-05:00   [cookies] periodic: saved 4 domain(s)", &r);
        assert!(session.starts_with("2026-12-21T13:38:53.801-05:00 ") && !session.contains("periodic"), "{session}");
        let bare = file_line("  shell: starting", &r);
        assert!(already_stamped(&bare) && bare.ends_with("   shell: starting\n"), "{bare:?}");
    }

    #[test]
    fn pruning_keeps_the_newest_sessions_and_their_rollovers() {
        let dir = std::env::temp_dir().join(format!("cordial-session-log-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        for stamp in ["20261201T000000", "20261202T000000", "20261203T000000"] {
            std::fs::write(dir.join(format!("cordial-{stamp}.log")), "x").unwrap();
            std::fs::write(dir.join(format!("cordial-{stamp}.log.1")), "x").unwrap();
        }
        std::fs::write(dir.join("unrelated.log"), "x").unwrap();
        prune(&dir, 2);
        let mut left: Vec<String> =
            std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
        left.sort();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            left,
            [
                "cordial-20261202T000000.log",
                "cordial-20261202T000000.log.1",
                "cordial-20261203T000000.log",
                "cordial-20261203T000000.log.1",
                "unrelated.log"
            ]
        );
    }

    #[test]
    fn only_health_lines_reach_the_health_ring() {
        let before = health_lines().len();
        health_line("12:00:00.000 [cordial] health: 1061 presents in 31s (34.2/s), 1061 total");
        health_line("12:00:01.000 [cordial] app ready: Startup");
        assert_eq!(health_lines().len(), before + 1);
    }

    #[test]
    fn the_newest_client_is_the_one_reported() {
        let first: Tail = Arc::new(Mutex::new(VecDeque::from(["old".to_string()])));
        let second: Tail = Arc::new(Mutex::new(VecDeque::from(["new".to_string()])));
        set_last_client(first, "run one");
        set_last_client(second, "run two");
        let (lines, command) = last_client().unwrap();
        assert_eq!((lines, command.as_str()), (vec!["new".to_string()], "run two"));
    }
}
