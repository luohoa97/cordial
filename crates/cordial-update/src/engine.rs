//! Which Roblox engine is on this disk, read out of `libroblox.so`.
//!
//! [`changelog`](crate::changelog) says what Roblox has published; this says what is here. The
//! version is an ASCII literal in the binary, found by string search as `strings` would, not by
//! disassembly.
//!
//! **`None` when the match is not unique is the point:** a wrong version told to the server is
//! worse than claiming none.
//!
//! The scan takes maximal runs of `[0-9.]`, 9 to 20 characters, four numeric parts, the first
//! `2`, so that OIDs such as `2.16.840.1.101.3.4.2.1` do not offer candidates from inside. It
//! streams in blocks, carrying the run across the boundary, because the engine is 117 MB.

use std::io::Read;
use std::path::{Path, PathBuf};

/// The engine object, and the name of the file inside a lib directory.
pub const LIBRARY: &str = "libroblox.so";

/// How much of a digit run is worth keeping. Longer than the longest version
/// this shape can express, so a run that reaches it is already not one.
const MAX_RUN: usize = 20;
const MIN_RUN: usize = 9;

/// The version of the engine extracted into `lib_dir`, if it can be read.
///
/// Answered from a stamp file keyed on the library's length and mtime, because the scan was 8.8%
/// of startup CPU and must reach EOF to notice a second candidate
/// (`docs/analysis/startup-and-idle-cost.md`). [`version_of`] is there for anything that must not
/// trust the stamp.
pub fn installed_version(lib_dir: &Path) -> Option<String> {
    let library = lib_dir.join(LIBRARY);
    let stamp = stamp_of(&library);
    if let Some(stamp) = &stamp {
        if let Some(cached) = cached_version(lib_dir, stamp) {
            // An empty record is a remembered "the shape was not unique here".
            // Kept, because rescanning 118 MB every launch to reach the same
            // answer is the case this exists to avoid.
            return if cached.is_empty() { None } else { Some(cached) };
        }
    }
    let found = version_of(&library);
    if let Some(stamp) = &stamp {
        remember(lib_dir, stamp, found.as_deref().unwrap_or(""));
    }
    found
}

/// The stamp file's name. Beside the engine, because that is the directory
/// that is rewritten whenever the engine is.
const VERSION_STAMP: &str = ".cordial-engine-version";

/// `<len> <mtime_nanos>` for the library, or `None` if it cannot be read.
fn stamp_of(library: &Path) -> Option<String> {
    let meta = std::fs::metadata(library).ok()?;
    let modified = meta.modified().ok()?;
    let nanos = modified.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_nanos()).unwrap_or(0);
    Some(format!("{} {}", meta.len(), nanos))
}

/// The remembered version for this stamp, if the stamp still matches.
fn cached_version(lib_dir: &Path, stamp: &str) -> Option<String> {
    let text = std::fs::read_to_string(lib_dir.join(VERSION_STAMP)).ok()?;
    // `<stamp>\n<version>`, and the version may be empty.
    let (recorded, version) = text.split_once('\n')?;
    (recorded == stamp).then(|| version.trim_end().to_string())
}

/// Record the answer. Best effort: a read-only lib directory is a slow launch,
/// not a broken one, so a failure here is not reported and not an error.
fn remember(lib_dir: &Path, stamp: &str, version: &str) {
    let path = lib_dir.join(VERSION_STAMP);
    let tmp = path.with_extension("new");
    // Written and renamed like every other document this project keeps, so a
    // process killed mid-write leaves the old stamp rather than a torn one
    // that would be read back as a version.
    if std::fs::write(&tmp, format!("{stamp}\n{version}\n")).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}

/// Whether there is an engine in `lib_dir` at all.
pub fn present(lib_dir: &Path) -> bool {
    lib_dir.join(LIBRARY).is_file()
}

/// The path of the engine in `lib_dir`, whether or not it exists.
pub fn library_in(lib_dir: &Path) -> PathBuf {
    lib_dir.join(LIBRARY)
}

/// The version literal in one `libroblox.so`.
pub fn version_of(library: &Path) -> Option<String> {
    let file = std::fs::File::open(library).ok()?;
    scan(std::io::BufReader::new(file))
}

/// The scan itself, over anything readable, so tests can use bytes this crate wrote: the
/// repository may hold no Roblox byte (ADR-015).
pub fn scan<R: Read>(mut source: R) -> Option<String> {
    let mut found: Option<String> = None;
    let mut run: Vec<u8> = Vec::with_capacity(MAX_RUN + 1);
    // A run longer than the cap is not a version, and holding it would let a
    // file of nothing but digits decide how much memory this uses.
    let mut overlong = false;
    let mut buf = vec![0u8; 256 * 1024];

    loop {
        let n = match source.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            // A read error part way through is not "no version": it is not
            // knowing, which is the same answer and reached honestly.
            Err(_) => return None,
        };
        for &b in &buf[..n] {
            if b.is_ascii_digit() || b == b'.' {
                if run.len() == MAX_RUN {
                    overlong = true;
                    run.clear();
                } else if !overlong {
                    run.push(b);
                }
                continue;
            }
            if !overlong {
                if let Some(candidate) = version_in_run(&run) {
                    match &found {
                        // Two distinct candidates means the shape is not unique
                        // in this build and the assumption behind reading it
                        // has stopped holding. Say nothing rather than pick.
                        Some(previous) if *previous != candidate => return None,
                        _ => found = Some(candidate),
                    }
                }
            }
            run.clear();
            overlong = false;
        }
    }
    // The last run, if the file ends inside one.
    if !overlong {
        if let Some(candidate) = version_in_run(&run) {
            match &found {
                Some(previous) if *previous != candidate => return None,
                _ => found = Some(candidate),
            }
        }
    }
    found
}

/// Whether a **whole** run of `[0-9.]` is the engine's version literal, never a substring of it:
/// an OID contains `2.16.840.1`, which has the shape.
fn version_in_run(run: &[u8]) -> Option<String> {
    if run.len() < MIN_RUN || run.len() > MAX_RUN {
        return None;
    }
    let text = std::str::from_utf8(run).ok()?;
    let parts: Vec<&str> = text.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    if !parts.iter().all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit())) {
        return None;
    }
    // The engine's own versions have been `2.NNN.x.y` for the whole life of
    // this project, and the leading component is what keeps timestamps and
    // OIDs out.
    (parts[0] == "2").then(|| text.to_string())
}

/// The engine major, `734` out of `2.734.0.917`: the field the version endpoint's `0.734.x.y` and
/// the release-note titles share.
pub fn major_of(version: &str) -> Option<u32> {
    crate::version::major_of(version)
}

#[cfg(test)]
mod tests {

    /// Without the stamp every launch walks 118 MB; without invalidation an APK update would leave
    /// the previous build's version reported.
    #[test]
    fn the_version_is_remembered_until_the_engine_changes() {
        let dir = std::env::temp_dir().join(format!("cordial-engine-stamp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let library = dir.join(super::LIBRARY);

        // A fixture this crate wrote itself: ADR-015 forbids a Roblox byte here.
        std::fs::write(&library, b"noise 2.736.0.1408 noise").unwrap();
        assert_eq!(super::installed_version(&dir).as_deref(), Some("2.736.0.1408"));
        assert!(dir.join(super::VERSION_STAMP).is_file(), "the answer must be recorded");

        // The stamp is what is read now: corrupt the library and the recorded
        // answer still stands, which is what proves the scan was skipped.
        std::fs::write(&library, b"noise 2.736.0.1408 noise").unwrap();
        let stamp = super::stamp_of(&library).unwrap();
        super::remember(&dir, &stamp, "9.9.9.9");
        assert_eq!(super::installed_version(&dir).as_deref(), Some("9.9.9.9"));

        // A different engine has a different length, so the stamp misses and
        // the real scan runs again.
        std::fs::write(&library, b"noise 2.800.0.1 and more bytes than before").unwrap();
        assert_eq!(super::installed_version(&dir).as_deref(), Some("2.800.0.1"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An ambiguous build is remembered as ambiguous rather than rescanned.
    #[test]
    fn not_knowing_is_cached_too() {
        let dir = std::env::temp_dir().join(format!("cordial-engine-ambig-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let library = dir.join(super::LIBRARY);
        // Two different four-part candidates: the scan answers None.
        std::fs::write(&library, b"a 2.736.0.1408 b 2.800.0.1409 c").unwrap();
        assert_eq!(super::installed_version(&dir), None);

        let recorded = std::fs::read_to_string(dir.join(super::VERSION_STAMP)).unwrap();
        assert!(recorded.ends_with("\n\n"), "an empty version is the record: {recorded:?}");
        assert_eq!(super::installed_version(&dir), None, "and it is answered from the stamp");

        let _ = std::fs::remove_dir_all(&dir);
    }
    use super::*;

    /// Not a Roblox byte anywhere near this file: the fixture is a version
    /// string this test wrote, surrounded by the shapes that were observed
    /// beside the real one.
    fn haystack(version: &str) -> Vec<u8> {
        let mut v = Vec::new();
        v.extend_from_slice(b"\0\0some symbol name\0");
        v.extend_from_slice(version.as_bytes());
        v.extend_from_slice(b"\0GCC: (GNU) 14.2.0\0");
        v
    }

    #[test]
    fn the_version_literal_is_found() {
        assert_eq!(scan(&haystack("2.734.0.917")[..]), Some("2.734.0.917".into()));
    }

    #[test]
    fn an_oid_is_not_a_version() {
        // The measured near miss, and the reason the whole run is taken rather
        // than a match inside it: this string contains `2.16.840.1`, which has
        // four numeric parts and starts with 2. A substring search reports it.
        let mut v = haystack("2.734.0.917");
        v.extend_from_slice(b"\0" as &[u8]);
        v.extend_from_slice(b"2.16.840.1.101.3.4.2.1");
        v.extend_from_slice(b"\0");
        assert_eq!(scan(&v[..]), Some("2.734.0.917".into()));
    }

    #[test]
    fn two_different_candidates_answer_nothing() {
        // The rule that keeps this honest. A build where the shape is no longer
        // unique is a build this cannot read, and picking one would put a
        // number in front of the user that nothing established.
        let mut v = haystack("2.734.0.917");
        v.extend_from_slice(b"2.700.1.2\0");
        assert_eq!(scan(&v[..]), None);
    }

    #[test]
    fn the_same_candidate_twice_is_still_an_answer() {
        let mut v = haystack("2.734.0.917");
        v.extend_from_slice(b"2.734.0.917\0");
        assert_eq!(scan(&v[..]), Some("2.734.0.917".into()));
    }

    #[test]
    fn a_run_that_spans_a_read_boundary_is_still_one_run() {
        // A literal across a block boundary must not be read as two runs, nor its four-part half
        // as a version.
        let mut v = vec![b'\0'; 256 * 1024 - 4];
        v.extend_from_slice(b"2.734.0.917\0");
        assert_eq!(scan(&v[..]), Some("2.734.0.917".into()));
    }

    #[test]
    fn a_file_of_digits_is_not_a_version_and_is_not_held_in_memory() {
        // The cap doing its job: one run of a megabyte is one candidate that is
        // far too long, and nothing accumulates.
        let v = vec![b'7'; 1024 * 1024];
        assert_eq!(scan(&v[..]), None);
    }

    #[test]
    fn nothing_at_all_is_none_rather_than_a_guess() {
        assert_eq!(scan(&b""[..]), None);
        assert_eq!(scan(&haystack("0.734.0.917")[..]), None, "the desktop scheme is not this one");
        assert_eq!(scan(&haystack("2.734.0")[..]), None, "three parts is not the shape");
    }

    #[test]
    fn the_major_is_the_one_the_release_notes_are_titled_by() {
        assert_eq!(major_of("2.734.0.917"), Some(734));
    }

    #[test]
    fn an_absent_library_is_not_readable_and_says_so_by_returning_nothing() {
        let dir = std::env::temp_dir().join("cordial-update-engine-absent");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!present(&dir));
        assert_eq!(installed_version(&dir), None);
    }
}

#[cfg(test)]
mod scan_the_real_build {
    /// The version is in the extracted engine and not findable in the APK: a caller that scanned
    /// the archive recorded none, so "is there an update" answered no for ever. Do not merge the
    /// two scans. Ignored: needs a Roblox build, named by `CORDIAL_TEST_APK` and
    /// `CORDIAL_TEST_LIB`.
    #[test]
    #[ignore = "needs a Roblox build; set CORDIAL_TEST_APK and CORDIAL_TEST_LIB"]
    fn the_version_is_in_the_engine_and_not_in_the_archive_around_it() {
        let apk = std::env::var("CORDIAL_TEST_APK").expect("CORDIAL_TEST_APK");
        let lib = std::env::var("CORDIAL_TEST_LIB").expect("CORDIAL_TEST_LIB");
        let from_apk = super::version_of(std::path::Path::new(&apk));
        let from_lib = super::version_of(std::path::Path::new(&lib));
        println!("apk: {from_apk:?}\nlib: {from_lib:?}");
        assert!(from_lib.is_some(), "the engine carries a version");
        assert_ne!(from_apk, from_lib, "and reading it off the archive does not find it");
    }
}
