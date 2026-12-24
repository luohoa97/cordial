//! The profile's saved Roblox sign-in, handed to the macOS client before it starts.
//!
//! Cordial already keeps one sign-in per profile for the Android client, in the
//! desktop secret service (`secrets.rs`). The macOS client reads its own
//! cookie jar from a tab-separated file Rosemary keeps inside the prefix, so a
//! profile signed in for Android still showed the macOS client a login page.
//! This writes the profile's `.ROBLOSECURITY` into that file, replacing only
//! that one row, so the two runtimes share a sign-in without sharing a store.
//!
//! The value is read from the secret store and written to a `0600` file in the
//! profile. It is never put in argv, the environment, or a log line; the only
//! thing printed is whether a row was written.
//!
//! The file format is read from Rosemary's own `foundation/src/cookies.rs`. A
//! client seeded this way reaches Home signed in (Rosemary 0.5.31, ADR-066).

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
    /// The row was written.
    Written,
    /// The row was already there with the same value.
    Unchanged,
    /// The profile has no saved sign-in, so the client starts signed out.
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

/// The file's new text: every row but ours, then ours.
fn merged(existing: &str, value: &str, expires: u64) -> String {
    let mut out = String::new();
    for line in existing.lines() {
        if line.split('\t').next() != Some(NAME) && !line.trim().is_empty() {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str(&format!("{NAME}\t{value}\troblox.com\t/\t1\t{expires}\n"));
    out
}

/// The user's home inside the prefix: the one directory under `root/Users`
/// that is not `Shared`, or one named for the host user when there is none yet,
/// which includes a prefix Rosemary has not made: it sets one up around a home
/// that is already there.
///
/// The name is the passwd one, as Rosemary's is, and not `$USER`: a different
/// spelling would leave the sign-in in a second home the client never reads.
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

/// Write the profile's saved sign-in into the macOS client's cookie file.
pub fn seed(profile_dir: &Path, prefix: &Path) -> Seeded {
    let store = secrets::configured(&profile_dir.join("cookies"));
    let Some(body) = secrets::load(store, profile_dir, Kind::Cookies) else {
        return Seeded::NoSession;
    };
    let Some(value) = session_value(&body) else {
        return Seeded::NoSession;
    };
    let Some(home) = prefix_home(prefix) else {
        return Seeded::Skipped("could not tell which user's home the prefix holds".into());
    };
    let dir = home.join("Library/Cookies");
    let path = dir.join(JAR_FILE);
    let existing = std::fs::read_to_string(&path).unwrap_or_default();
    let already = existing.lines().any(|l| {
        let mut f = l.split('\t');
        f.next() == Some(NAME) && f.next() == Some(value.as_str())
    });
    if already {
        return Seeded::Unchanged;
    }
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let text = merged(&existing, &value, now + LIFETIME_SECS);
    match write_private(&dir, &path, &text) {
        Ok(()) => Seeded::Written,
        Err(e) => Seeded::Skipped(format!("could not write the cookie file: {e}")),
    }
}

fn write_private(dir: &Path, path: &Path, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    std::fs::create_dir_all(dir)?;
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_all()?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn replaces_only_our_row() {
        let existing = "GuestData\tUserID=-1\troblox.com\t/\t0\t5\n.ROBLOSECURITY\told\troblox.com\t/\t1\t5\n";
        let out = merged(existing, "new", 9);
        assert!(out.contains("GuestData\tUserID=-1"));
        assert!(!out.contains("old"));
        assert_eq!(out.lines().filter(|l| l.starts_with(NAME)).count(), 1);
        assert!(out.ends_with(".ROBLOSECURITY\tnew\troblox.com\t/\t1\t9\n"));
    }
}
