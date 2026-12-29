//! The last thing that went wrong with each plugin, for the settings window.
//!
//! Without it a plugin that cannot start looks like a working one. Like [`crate::denials`], a
//! per-profile JSON file (ADR-013) written by the runtime and read by the shell, keeping only the
//! latest failure per plugin.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// What went wrong, and when.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Failure {
    /// One line, as it would be shown to a person. Not a backtrace.
    pub message: String,
    /// Seconds since the Unix epoch, so the shell can say "just now" or a date
    /// without this module owning a time format.
    pub when: u64,
}

/// How the message for an update waiting on the user begins. Shared by the runtime that writes it
/// and the settings window that recognises it: it is not a failure and must not show as one.
pub const NEEDS_APPROVAL: &str = "Update needs approval";

/// Whether `message` is a [`NEEDS_APPROVAL`] notice rather than a failure.
pub fn is_approval_notice(message: &str) -> bool {
    message.starts_with(NEEDS_APPROVAL)
}

/// Every plugin that has failed since it last started cleanly.
pub type Record = BTreeMap<String, Failure>;

/// Where the record lives for `profile_dir`.
pub fn path_in(profile_dir: &Path) -> PathBuf {
    profile_dir.join("plugin-health.json")
}

/// Read the record, or an empty one. A malformed file reads as nothing failed: the diagnostic
/// must not itself fail loudly.
pub fn load(path: &Path) -> Record {
    std::fs::read_to_string(path).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

fn save(path: &Path, record: &Record) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let text = serde_json::to_string_pretty(record).unwrap_or_else(|_| "{}".into());
    // Written aside and renamed: the shell reads this while the runtime writes it, and a half
    // document would read as "nothing has failed".
    let tmp = path.with_extension("json.new");
    std::fs::write(&tmp, format!("{text}\n"))?;
    std::fs::rename(&tmp, path)
}

fn now() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// Record that `plugin` failed, replacing whatever it last said.
pub fn record(path: &Path, plugin: &str, message: &str) -> std::io::Result<()> {
    // One plugin can crash, on its own thread, while another is being started.
    let _lock = crate::denials::lock(path)?;
    let mut rec = load(path);
    rec.insert(plugin.to_string(), Failure { message: message.to_owned(), when: now() });
    save(path, &rec)
}

/// Forget `plugin`'s failure, because it has just started cleanly: a warning that stays after the
/// fix teaches people to ignore warnings. Writes nothing if there was nothing to clear.
pub fn clear(path: &Path, plugin: &str) -> std::io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let _lock = crate::denials::lock(path)?;
    let mut rec = load(path);
    if rec.remove(plugin).is_none() {
        return Ok(());
    }
    save(path, &rec)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        path_in(&crate::scratch(name))
    }

    #[test]
    fn a_failure_round_trips() {
        let p = scratch("round");
        record(&p, "fps-flex", "Deno is not installed").unwrap();
        let rec = load(&p);
        assert_eq!(rec["fps-flex"].message, "Deno is not installed");
        assert!(rec["fps-flex"].when > 0);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    /// The newest failure replaces the older one rather than accumulating.
    #[test]
    fn only_the_most_recent_failure_is_kept() {
        let p = scratch("recent");
        record(&p, "a", "first").unwrap();
        record(&p, "a", "second").unwrap();
        let rec = load(&p);
        assert_eq!(rec.len(), 1);
        assert_eq!(rec["a"].message, "second");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    /// **A warning that outlives the problem is worse than none.** With hot
    /// reload a plugin fails, gets edited and works again several times a
    /// minute, so clearing has to actually clear.
    #[test]
    fn a_clean_start_clears_the_warning() {
        let p = scratch("clear");
        record(&p, "a", "boom").unwrap();
        record(&p, "b", "bang").unwrap();
        clear(&p, "a").unwrap();
        let rec = load(&p);
        assert!(!rec.contains_key("a"), "a's failure must be gone");
        assert!(rec.contains_key("b"), "b's must not be");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    #[test]
    fn plugins_failing_at_the_same_moment_are_all_recorded() {
        let p = scratch("together");
        std::thread::scope(|scope| {
            for plugin in 0..8 {
                let p = &p;
                scope.spawn(move || record(p, &format!("p{plugin}"), "boom").unwrap());
            }
        });
        assert_eq!(load(&p).len(), 8);
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    /// Clearing a plugin that never failed writes nothing at all.
    #[test]
    fn clearing_nothing_does_not_create_a_file() {
        let p = scratch("noop");
        clear(&p, "never-failed").unwrap();
        assert!(!p.exists(), "a healthy launch must not create the file");
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }

    /// A corrupt file reads as "nothing has failed".
    ///
    /// The diagnostic must not itself be able to break the page it appears on.
    #[test]
    fn a_malformed_file_is_not_an_error() {
        let p = scratch("corrupt");
        std::fs::write(&p, "{ this is not json").unwrap();
        assert!(load(&p).is_empty());
        let _ = std::fs::remove_dir_all(p.parent().unwrap());
    }
}
