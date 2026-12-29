//! The profile's saved Roblox sign-in (`secrets.rs`), written into the macOS
//! client's cookie file when its Rosemary prefix is first made. Once the prefix
//! exists, Rosemary keeps its own sign-in (ADR-066, ADR-089). The file is
//! `0600`, and the value never goes to argv, the environment or a log. The
//! format is Rosemary's `foundation/src/cookies.rs`.

use std::path::{Path, PathBuf};

use crate::secrets::{self, Kind};

/// The cookie file's name inside `Library/Cookies`, from the client's bundle
/// identifier (`com.roblox.RobloxPlayer`).
const JAR_FILE: &str = "com.roblox.RobloxPlayer.cookies.tsv";
const NAME: &str = ".ROBLOSECURITY";
/// The largest value accepted, as on the web view path.
const MAX_VALUE: usize = 4096;
/// Roblox sets this for a year. The server decides whether it is still good;
/// this only has to be in the future so Rosemary does not drop the row.
const LIFETIME_SECS: u64 = 400 * 24 * 3600;

/// What [`seed`] did.
#[derive(Debug, PartialEq, Eq)]
pub enum Seeded {
    /// The row was written into a new prefix.
    Written,
    /// The prefix already exists, so Rosemary keeps its own sign-in.
    ExistingPrefix,
    /// No usable saved sign-in was available.
    NoSession,
    /// Not written, and why. Never contains the value.
    Skipped(String),
}

/// Pull `.ROBLOSECURITY` out of the stored cookie body: `host<TAB>jar` lines,
/// where a jar is `name=value; name=value` with tab and newline escaped.
fn session_value(body: &str) -> Option<String> {
    for line in body.lines() {
        let Some((host, jar)) = line.split_once('\t') else { continue };
        if host != "roblox.com" && host != ".roblox.com" {
            continue;
        }
        for pair in jar.split(';') {
            let Some((name, value)) = pair.trim().split_once('=') else { continue };
            if name == NAME && usable(value) {
                return Some(value.to_string());
            }
        }
    }
    None
}

/// A value fit for a tab-separated line and for a `Cookie:` header.
fn usable(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_VALUE
        && value.bytes().all(|b| {
            b == 0x21
                || (0x23..=0x2b).contains(&b)
                || (0x2d..=0x3a).contains(&b)
                || (0x3c..=0x5b).contains(&b)
                || (0x5d..=0x7e).contains(&b)
        })
}

/// The user's home in the prefix: the one directory under `root/Users` that is
/// not `Shared`, or one named for the host user if there is none yet (Rosemary
/// sets a prefix up around an existing home). The passwd name, as Rosemary
/// uses, not `$USER`, or the sign-in lands in a home the client never reads.
pub(crate) fn prefix_home(prefix: &Path) -> Option<PathBuf> {
    let users = prefix.join("root/Users");
    let entries = match std::fs::read_dir(&users) {
        Ok(entries) => Some(entries),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return None,
    };
    let mut found: Vec<PathBuf> = entries
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false) && e.file_name() != "Shared")
        .map(|e| e.path())
        .collect();
    if found.len() == 1 {
        return found.pop();
    }
    if found.is_empty() {
        return Some(users.join(gtk4::glib::user_name()));
    }
    None
}

/// Where this profile's prefix is. `cordial-rosemary` sets `ROSEMARY_PREFIX`
/// to this itself, over anything inherited, so the user's own is not read here.
pub fn prefix_for(profile_dir: &Path) -> PathBuf {
    profile_dir.join("rosemary").join("prefix")
}

/// Write the profile's saved sign-in into a new Rosemary prefix's cookie file.
pub fn seed(profile_dir: &Path, prefix: &Path) -> Seeded {
    seed_with(prefix, || {
        let store = secrets::configured(&profile_dir.join("cookies"));
        secrets::load(store, profile_dir, Kind::Cookies)
    })
}

fn check_parent(prefix: &Path) -> Result<(), String> {
    let Some(parent) = prefix.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(());
    };
    match std::fs::symlink_metadata(parent) {
        Ok(meta) if meta.file_type().is_symlink() => Err("the prefix parent is a symlink".into()),
        Ok(meta) if !meta.is_dir() => Err("the prefix parent is not a directory".into()),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("could not inspect the prefix parent: {e}")),
    }
}

fn check_prefix(prefix: &Path) -> Option<Seeded> {
    match std::fs::symlink_metadata(prefix) {
        Ok(meta) if meta.file_type().is_symlink() => Some(Seeded::Skipped("the prefix path is a symlink".into())),
        Ok(meta) if meta.is_dir() => Some(Seeded::ExistingPrefix),
        Ok(_) => Some(Seeded::Skipped("the prefix path is not a directory".into())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => Some(Seeded::Skipped(format!("could not inspect the prefix: {e}"))),
    }
}

/// Remove empty directories from `from` up to and including `stop_at`, stopping
/// as soon as a directory is non-empty or cannot be removed.
fn unwind_empty_dirs(from: &Path, stop_at: &Path) {
    if !from.starts_with(stop_at) {
        return;
    }
    for dir in from.ancestors() {
        match std::fs::remove_dir(dir) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => break,
        }
        if dir == stop_at {
            break;
        }
    }
}

fn seed_with(prefix: &Path, load: impl FnOnce() -> Option<String>) -> Seeded {
    if let Err(why) = check_parent(prefix) {
        return Seeded::Skipped(why);
    }
    if let Some(outcome) = check_prefix(prefix) {
        return outcome;
    }
    let Some(body) = load() else {
        return Seeded::NoSession;
    };
    let Some(value) = session_value(&body) else {
        return Seeded::NoSession;
    };
    let Some(home) = prefix_home(prefix) else {
        return Seeded::Skipped("could not tell which user's home the prefix holds".into());
    };
    if let Err(why) = check_parent(prefix) {
        return Seeded::Skipped(why);
    }
    if let Some(parent) = prefix.parent().filter(|p| !p.as_os_str().is_empty()) {
        if let Err(e) = std::fs::create_dir_all(parent) {
            return Seeded::Skipped(format!("could not create the prefix parent: {e}"));
        }
    }
    match std::fs::create_dir(prefix) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            return check_prefix(prefix)
                .unwrap_or_else(|| Seeded::Skipped(format!("could not create the prefix: {e}")));
        }
        Err(e) => return Seeded::Skipped(format!("could not create the prefix: {e}")),
    }
    let dir = home.join("Library/Cookies");
    let path = dir.join(JAR_FILE);
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let expires = now + LIFETIME_SECS;
    let text = format!("{NAME}\t{value}\troblox.com\t/\t1\t{expires}\n");
    match write_private(&dir, &path, &text) {
        Ok(()) => Seeded::Written,
        Err(e) => {
            // Unwind only the empty directories we made so a failed write does
            // not leave an empty prefix blocking the next launch.
            unwind_empty_dirs(&dir, prefix);
            Seeded::Skipped(format!("could not write the cookie file: {e}"))
        }
    }
}

fn write_private(dir: &Path, path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("tmp");
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    let written = (|| -> std::io::Result<()> {
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        Ok(())
    })();
    drop(f);
    let result = written.and_then(|()| std::fs::rename(&tmp, path));
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::{symlink, PermissionsExt};

    fn jar_path(prefix: &Path) -> PathBuf {
        prefix.join("root/Users").join(gtk4::glib::user_name()).join("Library/Cookies").join(JAR_FILE)
    }

    #[test]
    fn finds_the_session_for_the_roblox_host_only() {
        let body = "# header\nexample.com\t.ROBLOSECURITY=nope\nroblox.com\ta=1; .ROBLOSECURITY=abc123; b=2\n";
        assert_eq!(session_value(body).as_deref(), Some("abc123"));
        assert_eq!(session_value("roblox.com\ta=1\n"), None);
    }

    #[test]
    fn refuses_a_value_that_would_break_the_line() {
        assert!(!usable("a\tb"));
        assert!(!usable("a b"));
        assert!(!usable(""));
        assert!(usable("_|WARNING:-DO-NOT-SHARE|_abc"));
    }

    #[test]
    fn a_prefix_not_made_yet_still_has_a_home() {
        let prefix = std::env::temp_dir().join(format!("cordial-rose-unmade-{}", std::process::id()));
        assert_eq!(prefix_home(&prefix), Some(prefix.join("root/Users").join(gtk4::glib::user_name())));
        assert!(!prefix.exists(), "asking must not create it");
    }

    #[test]
    fn seeds_a_fresh_prefix_with_a_private_cookie_file() {
        let scratch = tempfile::tempdir().unwrap();
        let prefix = prefix_for(scratch.path());
        let before = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let seeded = seed_with(&prefix, || Some("roblox.com\t.ROBLOSECURITY=fresh_token\n".into()));
        assert_eq!(seeded, Seeded::Written);

        let path = jar_path(&prefix);
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let text = std::fs::read_to_string(&path).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1);
        let fields: Vec<&str> = lines[0].split('\t').collect();
        assert_eq!(fields.len(), 6);
        assert_eq!(&fields[..5], [".ROBLOSECURITY", "fresh_token", "roblox.com", "/", "1"]);
        assert!(fields[5].parse::<u64>().unwrap() > before);
    }

    #[test]
    fn existing_prefix_is_left_alone_without_reading_the_secret_store() {
        // Existing Rosemary cookie already in the jar.
        let scratch = tempfile::tempdir().unwrap();
        let prefix = prefix_for(scratch.path());
        let path = jar_path(&prefix);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let kept = "GuestData\tUserID=1\troblox.com\t/\t0\t5\n.ROBLOSECURITY\trosemary_kept\troblox.com\t/\t1\t9\n";
        std::fs::write(&path, kept).unwrap();
        assert_eq!(seed_with(&prefix, || panic!("secret store must not be read")), Seeded::ExistingPrefix);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), kept);

        // Signed-out / empty jar in an existing prefix.
        let empty = "";
        std::fs::write(&path, empty).unwrap();
        assert_eq!(seed_with(&prefix, || panic!("secret store must not be read")), Seeded::ExistingPrefix);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), empty);

        // Existing prefix with no cookie file at all.
        std::fs::remove_file(&path).unwrap();
        assert_eq!(seed_with(&prefix, || panic!("secret store must not be read")), Seeded::ExistingPrefix);
        assert!(!path.exists());
    }

    #[test]
    fn clearing_the_prefix_allows_seeding_again() {
        let scratch = tempfile::tempdir().unwrap();
        let prefix = prefix_for(scratch.path());
        assert_eq!(seed_with(&prefix, || Some("roblox.com\t.ROBLOSECURITY=first\n".into())), Seeded::Written);
        assert_eq!(seed_with(&prefix, || panic!("secret store must not be read")), Seeded::ExistingPrefix);

        // What `profile::clear_engine_data` deletes.
        std::fs::remove_dir_all(&prefix).unwrap();
        assert_eq!(seed_with(&prefix, || Some("roblox.com\t.ROBLOSECURITY=second\n".into())), Seeded::Written);
        let text = std::fs::read_to_string(jar_path(&prefix)).unwrap();
        assert!(text.starts_with(".ROBLOSECURITY\tsecond\t"));
    }

    #[test]
    fn no_session_leaves_the_prefix_and_rosemary_dir_unmade() {
        let scratch = tempfile::tempdir().unwrap();
        let prefix = prefix_for(scratch.path());
        assert_eq!(seed_with(&prefix, || None), Seeded::NoSession);
        assert!(!scratch.path().join("rosemary").exists());
        assert!(!prefix.exists());

        assert_eq!(seed_with(&prefix, || Some("roblox.com\tGuestData=1\n".into())), Seeded::NoSession);
        assert!(!scratch.path().join("rosemary").exists());
        assert!(!prefix.exists());
    }

    #[test]
    fn refuses_symlinks_and_non_directories_without_reading_the_secret_store() {
        // Dangling symlink at `prefix`.
        let scratch = tempfile::tempdir().unwrap();
        let outside = scratch.path().join("outside");
        let rosemary = scratch.path().join("p1/rosemary");
        std::fs::create_dir_all(&rosemary).unwrap();
        let prefix = rosemary.join("prefix");
        symlink(&outside, &prefix).unwrap();
        let res = seed_with(&prefix, || panic!("secret store must not be read"));
        assert!(matches!(res, Seeded::Skipped(ref msg) if !msg.is_empty()));
        assert!(!outside.exists(), "must not follow a dangling symlink");

        // Symlink at `prefix.parent()`.
        let target_dir = scratch.path().join("outside_dir");
        std::fs::create_dir(&target_dir).unwrap();
        let profile2 = scratch.path().join("p2");
        std::fs::create_dir(&profile2).unwrap();
        symlink(&target_dir, profile2.join("rosemary")).unwrap();
        let res = seed_with(&prefix_for(&profile2), || panic!("secret store must not be read"));
        assert!(matches!(res, Seeded::Skipped(_)));
        assert!(!target_dir.join("prefix").exists());

        // Regular file at `prefix`.
        let profile3 = scratch.path().join("p3");
        let prefix3 = prefix_for(&profile3);
        std::fs::create_dir_all(prefix3.parent().unwrap()).unwrap();
        std::fs::write(&prefix3, "keep").unwrap();
        let res = seed_with(&prefix3, || panic!("secret store must not be read"));
        assert!(matches!(res, Seeded::Skipped(_)));
        assert_eq!(std::fs::read_to_string(&prefix3).unwrap(), "keep");
    }

    #[test]
    fn handles_prefix_created_while_loading_the_session() {
        // Real directory + sentinel created during `load`.
        let scratch = tempfile::tempdir().unwrap();
        let prefix = prefix_for(scratch.path());
        let sentinel = prefix.join("sentinel");
        let res = seed_with(&prefix, || {
            std::fs::create_dir_all(&prefix).unwrap();
            std::fs::write(&sentinel, "keep").unwrap();
            Some("roblox.com\t.ROBLOSECURITY=late_token\n".into())
        });
        assert_eq!(res, Seeded::ExistingPrefix);
        assert_eq!(std::fs::read_to_string(&sentinel).unwrap(), "keep");
        assert!(!jar_path(&prefix).exists());

        // Symlink created at `prefix` during `load`.
        let outside = scratch.path().join("outside");
        let prefix2 = prefix_for(&scratch.path().join("p2"));
        let res = seed_with(&prefix2, || {
            std::fs::create_dir_all(prefix2.parent().unwrap()).unwrap();
            symlink(&outside, &prefix2).unwrap();
            Some("roblox.com\t.ROBLOSECURITY=late_token\n".into())
        });
        assert!(matches!(res, Seeded::Skipped(ref msg) if msg.contains("symlink") && !msg.contains("late_token")));
        assert!(!outside.exists(), "must not follow a symlink created during load");
    }

    #[test]
    fn write_private_refuses_an_existing_temporary_file() {
        let scratch = tempfile::tempdir().unwrap();
        let dir = scratch.path().join("Cookies");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(JAR_FILE);
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, "pre-existing").unwrap();

        let err = write_private(&dir, &path, "new").unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&tmp).unwrap(), "pre-existing");
        assert!(!path.exists());
    }
}
