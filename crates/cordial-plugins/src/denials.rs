//! Capabilities a plugin tried to use and was refused, kept where another process can read them:
//! the broker tracks this in the runtime and dies with it, and Settings runs in `cordial-shell`.
//!
//! ```json
//! { "discord-presence": ["presence.set"] }
//! ```
//!
//! **Cleared by granting, not by time:** `grants::set` clears the entry when it turns the
//! capability on, and nothing else does. Entries are not timestamped, so repeated launches do not
//! grow the file.

use crate::capability::Capability;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// This profile's denial record.
pub fn path_in(profile_dir: &Path) -> PathBuf {
    profile_dir.join("plugin-denials.json")
}

/// Parse a denial document. Unlike `grants::parse`, an unknown capability name is dropped: a stale
/// one cannot widen anything, and the rest of the file stays readable.
fn parse(text: &str) -> Result<BTreeMap<String, BTreeSet<Capability>>, String> {
    let raw: BTreeMap<String, Vec<String>> = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let mut out = BTreeMap::new();
    for (plugin, names) in raw {
        let caps: BTreeSet<Capability> = names.iter().filter_map(|n| Capability::parse(n)).collect();
        if !caps.is_empty() {
            out.insert(plugin, caps);
        }
    }
    Ok(out)
}

/// Load the record. A missing or malformed file reads as nothing recorded: the file is only
/// informative, and a read failure must not look like a plugin misbehaving.
pub fn load(path: &Path) -> BTreeMap<String, BTreeSet<Capability>> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    parse(&text).unwrap_or_default()
}

fn render(record: &BTreeMap<String, BTreeSet<Capability>>) -> String {
    let raw: BTreeMap<&str, Vec<&str>> =
        record.iter().map(|(id, caps)| (id.as_str(), caps.iter().map(|c| c.name()).collect())).collect();
    serde_json::to_string_pretty(&raw).expect("a set of capability names always serialises")
}

fn save(path: &Path, record: &BTreeMap<String, BTreeSet<Capability>>) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.new");
    std::fs::write(&tmp, render(record))?;
    std::fs::rename(&tmp, path)
}

/// Held while the record is read, changed and written, on the folder it is in: plugins are refused
/// on threads of their own, and Settings clears in another process.
pub(crate) fn lock(path: &Path) -> std::io::Result<std::fs::File> {
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let dir = std::fs::File::open(dir)?;
    dir.lock()?;
    Ok(dir)
}

/// Record that `plugin` was refused `cap`. Idempotent; the serving loop also remembers what it has
/// recorded, so a retrying plugin does not cause repeated disk writes.
pub fn record(path: &Path, plugin: &str, cap: Capability) -> std::io::Result<()> {
    let _lock = lock(path)?;
    let mut rec = load(path);
    rec.entry(plugin.to_string()).or_default().insert(cap);
    save(path, &rec)
}

/// Clear one recorded denial because `cap` has just been granted. A no-op if nothing was recorded.
pub fn clear(path: &Path, plugin: &str, cap: Capability) -> std::io::Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let _lock = lock(path)?;
    let mut rec = load(path);
    if let Some(caps) = rec.get_mut(plugin) {
        caps.remove(&cap);
        if caps.is_empty() {
            rec.remove(plugin);
        }
        return save(path, &rec);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch;

    #[test]
    fn a_missing_file_records_nothing() {
        assert!(load(Path::new("/nonexistent/plugin-denials.json")).is_empty());
    }

    #[test]
    fn a_malformed_file_reads_as_nothing_recorded() {
        let dir = scratch("malformed");
        let path = path_in(&dir);
        std::fs::write(&path, "{not json").unwrap();
        assert!(load(&path).is_empty());
    }

    #[test]
    fn recording_a_denial_persists_it() {
        let dir = scratch("record");
        let path = path_in(&dir);
        record(&path, "discord-presence", Capability::PresenceSet).unwrap();
        let rec = load(&path);
        assert!(rec["discord-presence"].contains(&Capability::PresenceSet));
    }

    #[test]
    fn recording_the_same_denial_twice_changes_nothing() {
        let dir = scratch("idempotent");
        let path = path_in(&dir);
        record(&path, "p", Capability::Log).unwrap();
        record(&path, "p", Capability::Log).unwrap();
        assert_eq!(load(&path)["p"].len(), 1);
    }

    #[test]
    fn plugins_refused_at_the_same_moment_are_all_recorded() {
        let path = path_in(&scratch("together"));
        std::thread::scope(|scope| {
            for plugin in 0..8 {
                let path = &path;
                scope.spawn(move || record(path, &format!("p{plugin}"), Capability::Log).unwrap());
            }
        });
        assert_eq!(load(&path).len(), 8);
    }

    #[test]
    fn recording_two_capabilities_for_one_plugin_keeps_both() {
        let dir = scratch("two-caps");
        let path = path_in(&dir);
        record(&path, "p", Capability::Log).unwrap();
        record(&path, "p", Capability::PresenceSet).unwrap();
        let rec = load(&path);
        assert!(rec["p"].contains(&Capability::Log));
        assert!(rec["p"].contains(&Capability::PresenceSet));
    }

    #[test]
    fn clearing_a_denial_that_was_never_recorded_is_a_harmless_no_op() {
        let dir = scratch("clear-nothing");
        let path = path_in(&dir);
        clear(&path, "p", Capability::Log).unwrap();
        assert!(load(&path).is_empty());
    }

    #[test]
    fn granting_clears_only_the_capability_that_was_granted() {
        // The whole reason this exists apart from a bare "delete the plugin's
        // entry": a plugin denied two different capabilities and then granted
        // one of them should still show the other as refused.
        let dir = scratch("clear-one");
        let path = path_in(&dir);
        record(&path, "p", Capability::Log).unwrap();
        record(&path, "p", Capability::PresenceSet).unwrap();
        clear(&path, "p", Capability::Log).unwrap();
        let rec = load(&path);
        assert!(!rec["p"].contains(&Capability::Log));
        assert!(rec["p"].contains(&Capability::PresenceSet));
    }

    #[test]
    fn clearing_the_last_denial_drops_the_plugin_entirely() {
        let dir = scratch("clear-last");
        let path = path_in(&dir);
        record(&path, "p", Capability::Log).unwrap();
        clear(&path, "p", Capability::Log).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains('p'), "{text}");
        assert!(load(&path).is_empty());
    }

    #[test]
    fn a_denial_recorded_for_one_plugin_does_not_touch_another() {
        let dir = scratch("isolation");
        let path = path_in(&dir);
        record(&path, "a", Capability::Log).unwrap();
        record(&path, "b", Capability::PresenceSet).unwrap();
        clear(&path, "a", Capability::Log).unwrap();
        let rec = load(&path);
        assert!(!rec.contains_key("a"));
        assert!(rec["b"].contains(&Capability::PresenceSet));
    }
}
