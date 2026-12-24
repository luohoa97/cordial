//! Stamping the extracted engine with the APK it came from.
//!
//! `~/.cache/cordial/lib/x86_64` holds `libroblox.so`, usually a symlink into the keyed store
//! ([`crate::store`], ADR-033), where the stamp travels with the entry. **Presence alone must never
//! be the test:** a new build would leave the old engine running against the new APK's assets, a
//! silent mismatch that does not look like a caching problem.
//!
//! The stamp is the string `justfile`'s `client` recipe writes, with no trailing newline:
//!
//! ```text
//! stamp="$cache/.from"
//! want="$(stat -c '%s %Y %n' "$apk")"
//! ```
//!
//! The two share the directory, and differing formats would make each re-extract 115 MB in turn.
//! A relative `--apk` stamps differently, which costs one extraction.
//! The extracted file's mtime cannot be used: zip preserves the stored timestamp, around 1981.
//! Size and mtime rather than a hash, which would add half a second to every cold start to catch
//! only a forged timestamp.

use std::path::Path;
use std::time::UNIX_EPOCH;

/// The stamp file, beside the engine it describes. Dot-prefixed so it is not
/// mistaken for something the loader wants, and the same name `justfile` uses.
pub const STAMP: &str = ".from";

/// The Roblox version, beside the engine it describes. A constant because `store` keys a
/// directory on the same fact and the two must not drift.
pub const VERSION: &str = ".version";

/// The signing certificate the APK was verified against, beside the engine it describes.
///
/// Verifying digests the whole archive, so it happens where a build enters and not on every
/// launch. Absent means "nobody checked", not "refused" (which never gets this far).
pub const SIGNER: &str = ".signer";

/// What the cache should be stamped with for this APK, or `None` if the APK cannot be looked at.
/// [`is_current`] treats `None` as a mismatch, not as unchanged.
pub fn stamp_for(apk: &Path) -> Option<String> {
    let meta = std::fs::metadata(apk).ok()?;
    let mtime = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    Some(format!("{} {} {}", meta.len(), mtime, apk.display()))
}

/// What the cache says it was extracted from.
pub fn stamp_of(cache_dir: &Path) -> Option<String> {
    std::fs::read_to_string(cache_dir.join(STAMP)).ok()
}

/// Whether what is in `cache_dir` came from `apk` as it is now. An unstamped cache is not current:
/// its provenance is unknown.
pub fn is_current(cache_dir: &Path, apk: &Path) -> bool {
    match (stamp_of(cache_dir), stamp_for(apk)) {
        (Some(have), Some(want)) => have == want,
        _ => false,
    }
}

/// Record that what is in `cache_dir` came from `apk`. Only after the extraction has landed, or a
/// failed one would leave a stamp claiming it.
pub fn write_stamp(cache_dir: &Path, apk: &Path) -> std::io::Result<()> {
    let want = stamp_for(apk).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("cannot stat {} to stamp the engine cache", apk.display()),
        )
    })?;
    std::fs::create_dir_all(cache_dir)?;
    std::fs::write(cache_dir.join(STAMP), want)
}

/// The Roblox version of an extracted engine, if one was recorded. `None` rather than a guess, so
/// no number nothing established is shown.
pub fn recorded_version(cache_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(cache_dir.join(VERSION)).ok()?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// Record the version of a build Cordial fetched itself.
pub fn record_version(cache_dir: &Path, version: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(cache_dir)?;
    std::fs::write(cache_dir.join(VERSION), version.trim())
}

/// The signing certificate `apk` was verified against, if it was, as it is right now. `None` means
/// nobody checked this archive.
///
/// The record names the archive by the stamp [`is_current`] uses, because a bare fingerprint
/// would vouch for whatever sits at that path next launch, such as a replaced `CORDIAL_APK`
/// (issue #51). A record with no second line vouches for nothing.
pub fn recorded_signer(cache_dir: &Path, apk: &Path) -> Option<String> {
    let text = std::fs::read_to_string(cache_dir.join(SIGNER)).ok()?;
    let mut lines = text.lines();
    let fingerprint = lines.next()?.trim();
    let vouched_for = lines.next()?;
    let matches = stamp_for(apk).is_some_and(|now| now == vouched_for);
    (matches && !fingerprint.is_empty()).then(|| fingerprint.to_string())
}

/// Record the certificate `apk` verified against, so the next launch need not digest it again.
/// Lowercase hex, as [`crate::apk_signature::Signer::certificate_sha256`] and the pinned list are.
pub fn record_signer(cache_dir: &Path, fingerprint: &str, apk: &Path) -> std::io::Result<()> {
    let stamp = stamp_for(apk).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("cannot stat {} to record who signed it", apk.display()),
        )
    })?;
    record_signer_stamped(cache_dir, fingerprint, &stamp)
}

/// [`record_signer`], with the archive's [`stamp_for`] taken by the caller **before** it
/// verified: a stamp taken at record time would vouch for a file replaced in between.
pub fn record_signer_stamped(cache_dir: &Path, fingerprint: &str, stamp: &str) -> std::io::Result<()> {
    std::fs::create_dir_all(cache_dir)?;
    std::fs::write(cache_dir.join(SIGNER), format!("{}\n{stamp}\n", fingerprint.trim().to_ascii_lowercase()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch;

    #[test]
    fn the_stamp_is_the_string_the_justfile_writes() {
        // `stat -c '%s %Y %n'`. If this drifts, `just client` and the shell
        // re-extract 115 MB in turn every time somebody alternates between
        // them, and neither of them looks wrong on its own.
        let dir = scratch("format");
        let apk = dir.join("base.apk");
        std::fs::write(&apk, b"0123456789").unwrap();
        let stamp = stamp_for(&apk).unwrap();
        let mut fields = stamp.split(' ');
        assert_eq!(fields.next().unwrap(), "10");
        assert!(fields.next().unwrap().parse::<u64>().unwrap() > 1_500_000_000);
        assert_eq!(fields.next().unwrap(), apk.to_str().unwrap());
        assert_eq!(fields.next(), None);
        assert!(!stamp.ends_with('\n'), "stat prints no newline and printf writes none");
    }

    #[test]
    fn a_recorded_signer_vouches_only_for_the_archive_it_was_recorded_for() {
        let dir = scratch("signer");
        let apk = dir.join("base.apk");
        std::fs::write(&apk, b"the archive that was checked").unwrap();
        record_signer(&dir, "ABCDEF", &apk).unwrap();
        assert_eq!(recorded_signer(&dir, &apk).as_deref(), Some("abcdef"));

        let other = dir.join("other.apk");
        std::fs::write(&other, b"the archive that was checked").unwrap();
        assert_eq!(recorded_signer(&dir, &other), None, "a different path is a different archive");

        std::fs::write(&apk, b"a replacement of a different length").unwrap();
        assert_eq!(recorded_signer(&dir, &apk), None, "a replaced archive must be checked again");

        std::fs::write(dir.join(SIGNER), "abcdef").unwrap();
        assert_eq!(recorded_signer(&dir, &apk), None, "an old one-line record vouches for nothing");
    }

    #[test]
    fn an_unstamped_cache_is_not_current() {
        // The whole defect: presence alone. Every cache from before this
        // existed lands here, and re-extracting once is the right answer for a
        // directory nobody can vouch for.
        let dir = scratch("unstamped");
        let apk = dir.join("base.apk");
        std::fs::write(&apk, b"apk").unwrap();
        let cache = dir.join("cache");
        std::fs::create_dir_all(&cache).unwrap();
        std::fs::write(cache.join("libroblox.so"), b"engine").unwrap();
        assert!(!is_current(&cache, &apk));
    }

    #[test]
    fn a_stamped_cache_is_current_until_the_apk_changes() {
        let dir = scratch("changed");
        let apk = dir.join("base.apk");
        std::fs::write(&apk, b"the old build").unwrap();
        let cache = dir.join("cache");
        write_stamp(&cache, &apk).unwrap();
        assert!(is_current(&cache, &apk), "nothing changed, so nothing should re-extract");

        // A new Roblox build arrives at the same path. This is the case that
        // used to leave the old engine in place and run it against the new
        // APK's assets.
        std::fs::write(&apk, b"a different build, and a different length").unwrap();
        assert!(!is_current(&cache, &apk));
    }

    #[test]
    fn a_different_apk_at_a_different_path_is_not_current() {
        // The user pointing Settings at another build has to re-extract even if
        // the two files happen to be the same size.
        let dir = scratch("path");
        let a = dir.join("a.apk");
        let b = dir.join("b.apk");
        std::fs::write(&a, b"same length!").unwrap();
        std::fs::write(&b, b"same length!").unwrap();
        let cache = dir.join("cache");
        write_stamp(&cache, &a).unwrap();
        assert!(is_current(&cache, &a));
        assert!(!is_current(&cache, &b));
    }

    #[test]
    fn an_apk_that_has_gone_away_is_not_current() {
        let dir = scratch("gone");
        let apk = dir.join("base.apk");
        std::fs::write(&apk, b"apk").unwrap();
        let cache = dir.join("cache");
        write_stamp(&cache, &apk).unwrap();
        std::fs::remove_file(&apk).unwrap();
        assert!(!is_current(&cache, &apk));
        assert!(write_stamp(&cache, &apk).is_err(), "and it cannot be stamped either");
    }

    #[test]
    fn the_recorded_version_is_absent_rather_than_guessed() {
        let dir = scratch("version");
        assert_eq!(recorded_version(&dir), None);
        record_version(&dir, "0.732.23.7321040\n").unwrap();
        assert_eq!(recorded_version(&dir).as_deref(), Some("0.732.23.7321040"));
    }
}
