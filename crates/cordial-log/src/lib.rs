//! The one log subscriber, and the one filter, `CORDIAL_LOG` (ADR-075).
//!
//! Every Cordial program (the launcher, both runtimes, `cordial-session`) calls [`init`]
//! first thing. A line is
//! `2026-12-21T13:37:52.580-05:00  INFO audio: message` on stderr: the stamp
//! `native/liblog.cpp` used to write and the launcher's session file writes,
//! so [`already_stamped`] lets it through the launcher's pump untouched.

// `localtime_r`, the one call here with no safe wrapper (ADR-036).
#![allow(unsafe_code)]

use std::io::Write;

use tracing_subscriber::filter::{filter_fn, LevelFilter};
use tracing_subscriber::fmt::{format::Writer, time::FormatTime};
use tracing_subscriber::{layer::SubscriberExt, util::SubscriberInitExt, EnvFilter};

/// The filter when `CORDIAL_LOG` is unset. `engine=debug` keeps the engine's
/// DEBUG lines, which `liblog`'s default printed: two of them are the proof
/// that the flag provider registered (see the comment on `level_of` in
/// `native/liblog.cpp`).
pub const DEFAULT_FILTER: &str = "info,engine=debug";

/// What "Record a detailed log" asks for: every step Cordial takes, and none
/// of the traces, which record input. The libraries stay at INFO.
pub const DETAILED_FILTER: &str = "debug,zbus=info,ureq=info,rustls=info";

/// Variables ADR-075 removed, and the filter that does their job now.
const REMOVED: &[(&str, &str)] = &[
    ("CORDIAL_TRACE_TEXT", "input::text=trace"),
    ("CORDIAL_TRACE_KEYS", "input::keys=trace"),
    ("CORDIAL_TRACE_MOUSE", "input::mouse=trace"),
    ("CORDIAL_TRACE_WHEEL", "input::wheel=trace"),
    ("CORDIAL_TRACE_TOUCH", "input::touch=trace"),
    ("CORDIAL_TRACE_GAMEPAD", "input::gamepad=trace"),
    ("CORDIAL_TRACE_PATHS", "linker::paths=trace"),
    ("CORDIAL_TRACE_THREADS", "linker::threads=trace"),
    ("CORDIAL_TRACE_DLSYM", "linker::dlsym=trace"),
    ("CORDIAL_TRACE_DLOPEN", "linker::dlopen=trace"),
    ("CORDIAL_TRACE_PROPS", "linker::props=trace"),
    ("CORDIAL_TRACE_AUDIO", "audio=trace"),
    ("CORDIAL_TRACE_ASSETS", "assets=trace"),
    ("CORDIAL_TRACE_BRIDGE", "bridge=trace"),
    ("CORDIAL_TRACE_LOCAL_STORAGE", "local_storage=trace"),
    ("CORDIAL_TRACE_IDENTITY", "identity=trace"),
    ("CORDIAL_TRACE_PARAM_READS", "param_reads=trace"),
    ("CORDIAL_TRACE_CLIPBOARD", "clipboard=trace"),
    ("CORDIAL_TRACE_PRESENCE", "presence=trace"),
    ("CORDIAL_LOG_LEVEL", "engine=<level>"),
];

/// Local wall-clock as RFC 3339 with milliseconds and the UTC offset,
/// `2026-12-21T14:03:22.123-05:00`.
///
/// `localtime_r` rather than `tracing-subscriber`'s `LocalTime`: that needs
/// the `time` crate's local offset, which it refuses to report in a
/// multi-threaded process.
pub fn stamp() -> String {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let t = now.as_secs() as libc::time_t;
    // SAFETY: `tm` is plain data, and `localtime_r` writes only into it.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    if unsafe { libc::localtime_r(&t, &mut tm) }.is_null() {
        return "????-??-??T??:??:??.???".into();
    }
    let off = tm.tm_gmtoff / 60;
    let sign = if off < 0 { '-' } else { '+' };
    let off = off.abs();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{:03}{sign}{:02}:{:02}",
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
        tm.tm_sec,
        now.subsec_millis(),
        off / 60,
        off % 60
    )
}

/// Whether a line already begins with an RFC 3339 stamp. Doubling it would be
/// worse than not stamping at all -- a reader who sees two clocks stops
/// trusting either.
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

struct LocalClock;

impl FormatTime for LocalClock {
    fn format_time(&self, w: &mut Writer<'_>) -> std::fmt::Result {
        w.write_str(&stamp())
    }
}

/// Stderr that never reports a failed write.
///
/// A client's stderr is a pipe the launcher reads, and a launcher that crashed
/// or was killed leaves it broken. `tracing-subscriber` answers a failed write
/// with `eprintln!`, which panics on the same pipe, and the game aborted at its
/// next log line. Closing the launcher's window is not this case: ADR-031 holds
/// the launcher open while a client runs.
struct Stderr;

impl Write for Stderr {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Err(e) = std::io::stderr().write_all(buf) {
            if e.kind() == std::io::ErrorKind::BrokenPipe {
                discard_stderr();
            }
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// Point stderr at `/dev/null`, for the prints that do not come through the
/// subscriber (`stubs.rs` and the like) and would panic on the broken pipe.
fn discard_stderr() {
    use std::os::fd::AsRawFd;
    if let Ok(null) = std::fs::OpenOptions::new().write(true).open("/dev/null") {
        // SAFETY: both descriptors are open, and nothing owns fd 2.
        unsafe { libc::dup2(null.as_raw_fd(), libc::STDERR_FILENO) };
    }
}

/// The filter `CORDIAL_LOG=wanted` means.
///
/// Directives that only name targets are added to [`DEFAULT_FILTER`], so
/// `input=trace` traces input and keeps everything else as it was. Bare
/// `EnvFilter` semantics would turn everything else off, warnings included,
/// which is not what anybody asking for more input detail means. A spec that
/// names a bare level (`warn`, `off`, `debug,audio=trace`) is in charge of the
/// default and replaces it whole, as `RUST_LOG` does.
fn filter_spec(wanted: &str) -> String {
    if wanted.split(',').any(|d| d.trim().parse::<LevelFilter>().is_ok()) {
        wanted.to_string()
    } else {
        format!("{DEFAULT_FILTER},{wanted}")
    }
}

/// What no filter turns on. At trace the HTTP client writes out every request as
/// it was sent, with the saved login in it, and whole addresses, with what
/// somebody searched for. Its DEBUG lines leave both out.
///
/// Not a directive added to the filter: a longer target in `CORDIAL_LOG` would
/// win over that.
fn may_log(line: &tracing::Metadata<'_>) -> bool {
    *line.level() != tracing::Level::TRACE || !line.target().starts_with("ureq")
}

/// The filter in force, for the line each program logs about itself first.
static ACTIVE: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

/// The filter in force, as `CORDIAL_LOG` would spell it. Empty before [`init`].
pub fn active_filter() -> String {
    ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

type Reload = Box<dyn Fn(EnvFilter) -> Result<(), String> + Send + Sync>;
static RELOAD: std::sync::OnceLock<Reload> = std::sync::OnceLock::new();

/// Change the filter of this running process. `wanted` means what it would in
/// `CORDIAL_LOG`, and replaces that rather than adding to it; empty goes back
/// to [`DEFAULT_FILTER`].
///
/// `linker::*`, `param_reads` and `audio` at trace are the exception: they
/// decide at startup what to install, so only `CORDIAL_LOG` turns them on.
pub fn set_filter(wanted: &str) -> Result<(), String> {
    let spec = if wanted.trim().is_empty() { DEFAULT_FILTER.to_string() } else { filter_spec(wanted) };
    let filter = EnvFilter::try_new(&spec).map_err(|e| e.to_string())?;
    RELOAD.get().ok_or("logging has not started")?(filter)?;
    tracing::info!(target: "cordial", "the log filter is now {spec}");
    *ACTIVE.lock().unwrap_or_else(|e| e.into_inner()) = spec;
    Ok(())
}

/// Install the subscriber, reading `CORDIAL_LOG`. Call once, before anything
/// logs; a second call does nothing. In the launcher, call it after
/// `session_log::install`, so colour is decided on the teed stream and no
/// escape codes reach the session file.
///
/// `warn_removed` names any variable ADR-075 removed that is still set. Only
/// `cordial-run` passes it: the launcher hands its environment to the client,
/// so both saying it printed every warning twice.
pub fn init(warn_removed: bool) {
    let wanted = std::env::var("CORDIAL_LOG").ok().filter(|v| !v.trim().is_empty());
    let mut spec = wanted.as_deref().map_or_else(|| DEFAULT_FILTER.to_string(), filter_spec);
    let (filter, bad) = match EnvFilter::try_new(&spec) {
        Ok(filter) => (filter, None),
        Err(e) => {
            spec = DEFAULT_FILTER.to_string();
            (EnvFilter::new(DEFAULT_FILTER), Some(e))
        }
    };
    let ansi = std::io::IsTerminal::is_terminal(&std::io::stderr());
    let subscriber = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_timer(LocalClock)
        .with_writer(|| Stderr)
        .with_ansi(ansi)
        .with_filter_reloading();
    let handle = subscriber.reload_handle();
    if subscriber.finish().with(filter_fn(may_log)).try_init().is_err() {
        return;
    }
    let _ = RELOAD.set(Box::new(move |filter| handle.reload(filter).map_err(|e| e.to_string())));
    *ACTIVE.lock().unwrap_or_else(|e| e.into_inner()) = spec;
    backtrace_on_panic();
    if let Some(e) = bad {
        tracing::warn!(target: "cordial", "CORDIAL_LOG is not a valid filter ({e}); using {DEFAULT_FILTER}");
    }
    for (old, new) in REMOVED {
        if warn_removed && std::env::var_os(old).is_some() {
            tracing::warn!(target: "cordial", "{old} no longer does anything; use CORDIAL_LOG={new} (ADR-075)");
        }
    }
}

/// Follow a panic's message with its backtrace, which otherwise takes a second
/// run with `RUST_BACKTRACE=1` that a user reporting a crash never makes. With
/// that variable set, to anything, Rust's own hook does what it asks.
///
/// Written directly, not through the subscriber: a panic inside a log call
/// would be dropped by it, and `CORDIAL_LOG=off` would hide the rest.
fn backtrace_on_panic() {
    if std::env::var_os("RUST_BACKTRACE").is_some() {
        return;
    }
    let message = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        message(info);
        let _ = writeln!(std::io::stderr(), "{}", std::backtrace::Backtrace::force_capture());
    }));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stamp_is_rfc3339_and_is_recognised_as_one() {
        let now = stamp();
        assert_eq!(now.len(), 29, "{now}");
        assert!(already_stamped(&format!("{now}  INFO audio: backend")), "{now}");
        assert!(!already_stamped("14:03:22.123 I/Roblox hi"));
        assert!(!already_stamped("[cordial] health: 1 presents"));
        assert!(!already_stamped("2026-12-21 something"));
    }

    #[test]
    fn a_target_filter_adds_to_the_default_and_a_level_replaces_it() {
        use tracing::Level;
        let with = |wanted: &str, check: fn()| {
            let filter = EnvFilter::try_new(filter_spec(wanted)).unwrap();
            let subscriber = tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::sink).finish();
            tracing::subscriber::with_default(subscriber, check);
        };
        with("input=trace", || {
            assert!(tracing::enabled!(target: "input::text", Level::TRACE));
            assert!(tracing::enabled!(target: "cordial", Level::INFO));
            assert!(tracing::enabled!(target: "engine", Level::DEBUG));
            assert!(!tracing::enabled!(target: "audio", Level::DEBUG));
        });
        with("engine=info", || {
            assert!(!tracing::enabled!(target: "engine", Level::DEBUG));
            assert!(tracing::enabled!(target: "engine", Level::INFO));
        });
        with("warn", || {
            assert!(!tracing::enabled!(target: "cordial", Level::INFO));
            assert!(!tracing::enabled!(target: "engine", Level::INFO));
            assert!(tracing::enabled!(target: "engine", Level::WARN));
        });
        with("off", || assert!(!tracing::enabled!(target: "engine", Level::ERROR)));
    }

    #[test]
    fn every_replacement_filter_parses() {
        assert!(EnvFilter::try_new(DETAILED_FILTER).is_ok());
        for (old, new) in REMOVED {
            let new = new.replace("<level>", "debug");
            assert!(EnvFilter::try_new(&new).is_ok(), "{old} -> {new}");
        }
        assert!(EnvFilter::try_new(DEFAULT_FILTER).is_ok());
    }
}
