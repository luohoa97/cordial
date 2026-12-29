//! Everything Cordial did not answer, in one place: libc stubs, unknown JNI
//! classes and methods, AGDK natives called before registration and placeholder
//! framework answers, so one report says what the engine was not told.
//!
//! **A gap listed here is not a cause**, only a place to start. It lists only
//! what the run reached, so it is no coverage audit.
//!
//! It goes to the log and to a file beside the engine's logs, overwritten each
//! run. The file needs a clean exit, so each gap is also logged the first time it
//! is hit.

use std::collections::BTreeMap;
use std::ffi::{c_char, CStr};
use std::path::PathBuf;
use std::sync::Mutex;

/// Which kind of gap this is. The categories are the four seams, not a severity
/// ordering — a missing JNI method is not inherently worse than a stubbed libc
/// call, and pretending otherwise would put a guess in the report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    /// A JNI class, method or field libjnivm was asked for and does not have.
    /// Captured from libjnivm's own `Constructed Unresolved symbol` line.
    Jni,
    /// A generated libc stub, from `build.rs`'s table. Returns zero.
    LibcStub,
    /// An AGDK native the engine called before, or without, it being registered.
    NativeNotRegistered,
    /// A framework method that answered with something made up. Each has to be
    /// recorded by hand at its site; see [`placeholder`].
    Placeholder,
}

impl Kind {
    fn heading(self) -> &'static str {
        match self {
            Kind::Jni => "JNI classes, methods and fields libjnivm does not have",
            Kind::LibcStub => "libc stubs called (they return zero)",
            Kind::NativeNotRegistered => "AGDK natives called while unregistered",
            Kind::Placeholder => "framework calls answered with a made-up value",
        }
    }

    fn from_code(code: u32) -> Kind {
        match code {
            1 => Kind::LibcStub,
            2 => Kind::NativeNotRegistered,
            3 => Kind::Placeholder,
            _ => Kind::Jni,
        }
    }
}

/// Everything seen this run, counted, since one missing method can be asked for
/// tens of thousands of times.
static SEEN: Mutex<BTreeMap<(Kind, String), u64>> = Mutex::new(BTreeMap::new());

/// Record one gap, and log it if it is new. Cheap enough for a hot path: a lock
/// and a counter bump.
pub fn record(kind: Kind, detail: impl Into<String>) {
    let detail = detail.into();
    if bump(&mut SEEN.lock().unwrap_or_else(|e| e.into_inner()), kind, &detail) {
        // Outside the lock, so a slow stderr holds up one thread and not all.
        tracing::info!(target: "unanswered", "{detail}");
    }
}

/// Count one, and say whether it should be logged: the first of its kind, unless
/// the site that found it already prints a line of its own (`stubs.rs` and
/// `input::report_unregistered` both do).
fn bump(seen: &mut BTreeMap<(Kind, String), u64>, kind: Kind, detail: &str) -> bool {
    let count = seen.entry((kind, detail.to_string())).or_insert(0);
    *count += 1;
    *count == 1 && matches!(kind, Kind::Jni | Kind::Placeholder)
}

/// Say that this call answered with something invented, from the site that does
/// it:
///
/// ```ignore
/// unimplemented::placeholder("PackageManager.getPackageInfo", "an empty PackageInfo");
/// ```
///
/// Name the value returned: that is what the engine then reasons from.
pub fn placeholder(what: &str, returned: &str) {
    record(Kind::Placeholder, format!("{what} -> {returned}"));
}

/// The C entry point, for `native/`.
///
/// # Safety
/// `detail` must be a NUL-terminated C string valid for the duration of the
/// call. It is copied before returning.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn cordial_unimplemented_record(kind: u32, detail: *const c_char) {
    if detail.is_null() {
        return;
    }
    // SAFETY: the caller's contract, and the bytes are copied here.
    let text = unsafe { CStr::from_ptr(detail) }.to_string_lossy().into_owned();
    record(Kind::from_code(kind), text);
}

/// Where the report is written: beside the engine's own logs, where someone
/// collecting diagnostics already looks.
fn report_path() -> PathBuf {
    // `XDG_DATA_HOME` first: in a Flatpak, `$HOME/.local/share` is not writable.
    let base = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir)
        .join("cordial");
    // Relative to the client's working directory, mirroring the engine.
    std::env::var_os("CORDIAL_UNIMPLEMENTED_LOG").map(PathBuf::from).unwrap_or_else(|| {
        let dir = PathBuf::from("files/appData/logs");
        let log = dir.join("cordial-unimplemented.log");
        if log.exists() || std::fs::create_dir_all(&dir).is_ok() {
            log
        } else {
            base.join("cordial-unimplemented.log")
        }
    })
}

/// The report, grouped by kind, most called first.
pub fn render() -> String {
    let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    render_from(&seen)
}

/// The formatting, over a map passed in, so tests need not share the process
/// global.
fn render_from(seen: &BTreeMap<(Kind, String), u64>) -> String {
    if seen.is_empty() {
        return "=== nothing went unanswered this run ===\n".to_string();
    }

    let mut out = String::new();
    out.push_str("=== what Cordial did not answer this run ===\n");
    out.push_str(
        "Each line is a question the engine asked that Cordial answered badly or not at\n\
         all. This is a work queue, not a diagnosis: a gap here is not evidence that it\n\
         is the gap that broke anything. Only what was reached this run is listed.\n\n",
    );
    for kind in [Kind::Placeholder, Kind::Jni, Kind::NativeNotRegistered, Kind::LibcStub] {
        let mut rows: Vec<(&String, u64)> =
            seen.iter().filter(|((k, _), _)| *k == kind).map(|((_, detail), count)| (detail, *count)).collect();
        if rows.is_empty() {
            continue;
        }
        // Most-called first: the thing being asked for in a loop is usually the
        // thing the engine is stuck retrying.
        rows.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
        out.push_str(&format!("{} ({}):\n", kind.heading(), rows.len()));
        for (detail, count) in rows {
            out.push_str(&format!("  {count:>9}  {detail}\n"));
        }
        out.push('\n');
    }
    out
}

/// Print the report and write it beside the engine's logs.
pub fn report() {
    let text = render();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        tracing::info!(target: "report", "{line}");
    }
    let path = report_path();
    match std::fs::write(&path, &text) {
        Ok(()) => tracing::debug!(target: "report", "also written to {}", path.display()),
        // Not worth failing a shutdown over, and the report is in the log anyway.
        Err(e) => tracing::warn!(target: "report", "could not write {}: {e}", path.display()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A register of its own, so tests do not race through the global one.
    fn map(entries: &[(Kind, &str, u64)]) -> BTreeMap<(Kind, String), u64> {
        entries.iter().map(|(k, d, n)| ((*k, (*d).to_string()), *n)).collect()
    }

    #[test]
    fn repeats_are_counted_rather_than_repeated() {
        // The behaviour that makes this readable at all: one missing callback
        // arrived tens of thousands of times in a single session, and a report
        // that printed it once per call would be the log it was meant to replace.
        let text = render_from(&map(&[(Kind::Jni, "Class=`Foo`, Method=`bar`", 3)]));
        assert_eq!(text.matches("Class=`Foo`, Method=`bar`").count(), 1, "{text}");
        assert!(text.contains("3  Class=`Foo`, Method=`bar`"), "{text}");
    }

    #[test]
    fn a_placeholder_records_what_it_returned_not_just_that_it_failed() {
        // The value handed back is what the engine then reasons from.
        let text =
            render_from(&map(&[(Kind::Placeholder, "PackageManager.getInstallerPackageName -> an empty string", 1)]));
        assert!(text.contains("an empty string"), "{text}");
        assert!(text.contains("PackageManager.getInstallerPackageName"), "{text}");
    }

    #[test]
    fn the_report_says_it_is_a_work_queue_rather_than_a_cause() {
        // Load-bearing wording: the report must say it is not a diagnosis.
        let text = render_from(&map(&[(Kind::LibcStub, "some_symbol", 1)]));
        assert!(text.contains("not a diagnosis"), "{text}");
        assert!(text.contains("Only what was reached this run"), "{text}");
    }

    #[test]
    fn a_gap_is_logged_once_and_not_where_the_site_already_prints_it() {
        // Logged when hit, because a crash never reaches the report at exit.
        let mut seen = BTreeMap::new();
        assert!(bump(&mut seen, Kind::Jni, "Class=`Foo`"));
        assert!(!bump(&mut seen, Kind::Jni, "Class=`Foo`"));
        assert!(bump(&mut seen, Kind::Placeholder, "x -> an empty string"));
        assert!(!bump(&mut seen, Kind::LibcStub, "some_symbol"));
        assert!(!bump(&mut seen, Kind::NativeNotRegistered, "onKeyDown"));
        assert_eq!(seen[&(Kind::Jni, "Class=`Foo`".to_string())], 2);
    }

    #[test]
    fn the_c_entry_point_maps_its_codes_to_the_right_headings() {
        // Exercises the global deliberately -- it is the only way to reach the
        // C entry point -- and asserts only on its own detail string, so it
        // cannot be disturbed by, or disturb, anything else in the register.
        let name = std::ffi::CString::new("from_cpp_marker").unwrap();
        // SAFETY: a live, NUL-terminated string for the duration of the call.
        unsafe { cordial_unimplemented_record(0, name.as_ptr()) };
        let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(seen.get(&(Kind::Jni, "from_cpp_marker".to_string())), Some(&1));
    }

    #[test]
    fn every_kind_has_a_heading_so_none_can_be_added_without_one() {
        for kind in [Kind::Jni, Kind::LibcStub, Kind::NativeNotRegistered, Kind::Placeholder] {
            let text = render_from(&map(&[(kind, "detail", 1)]));
            assert!(text.contains(kind.heading()), "{kind:?} missing its heading");
        }
    }
}
