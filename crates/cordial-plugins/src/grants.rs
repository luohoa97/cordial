//! What the user has actually approved.
//!
//! A manifest *requests* capabilities; what was *granted* lives in a separate file with a
//! different owner, so installing is never enough to grant.
//!
//! ```json
//! {
//!   "flag-inspector": ["flags.read", "log"],
//!   "themer": ["log"]
//! }
//! ```
//!
//! Default deny. A plugin absent from the file gets nothing, and there is deliberately no "grant
//! everything" entry to paste from a forum.
//!
//! **The file lives inside the profile, and that is a security property:** a global list would
//! make an approval in a throwaway profile hold on the account somebody plays on (ADR-003,
//! ADR-013).

use crate::capability::Capability;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// This profile's grants file. `CORDIAL_PLUGIN_GRANTS` overrides it for tests and development; it
/// makes one file serve every profile, so it is not a supported configuration.
pub fn path_in(profile_dir: &Path) -> PathBuf {
    path_or(std::env::var_os("CORDIAL_PLUGIN_GRANTS"), profile_dir)
}

fn path_or(everywhere: Option<OsString>, profile_dir: &Path) -> PathBuf {
    everywhere.map(PathBuf::from).unwrap_or_else(|| profile_dir.join("plugin-grants.json"))
}

/// Where grants lived before they were per profile.
pub fn legacy_path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(std::env::temp_dir)
        .join("cordial/plugin-grants.json")
}

/// Move a pre-existing global grants file into `profile_dir`, once, and only if the profile has
/// none, so approvals already made are not overwritten.
///
/// **Moved, not copied**, or every profile would rebuild the global allow-list: one gets the
/// grants and the rest start at default deny.
pub fn migrate_legacy_into(profile_dir: &Path) -> Option<PathBuf> {
    migrate(&legacy_path(), path_in(profile_dir), profile_dir)
}

fn migrate(legacy: &Path, target: PathBuf, profile_dir: &Path) -> Option<PathBuf> {
    if !legacy.is_file() || target.exists() {
        return None;
    }
    std::fs::create_dir_all(profile_dir).ok()?;
    match std::fs::rename(legacy, &target) {
        Ok(()) => {
            tracing::info!(
                target: "plugins",
                "plugin grants: moved {} to {}; other profiles start at default deny",
                legacy.display(),
                target.display()
            );
            Some(target)
        }
        // A cross-device rename is the plausible failure. Saying so and leaving
        // the old file alone beats a half-written grants document, which would
        // be read as granting nothing at all.
        Err(e) => {
            tracing::warn!(
                target: "plugins",
                "plugin grants: could not move {} to {} ({e}); the old location is untouched",
                legacy.display(),
                target.display()
            );
            None
        }
    }
}

/// Parse a grants document. Unknown capability names are refused rather than
/// ignored: silently dropping one would grant less than the user believes they
/// granted, and they would have no way to tell.
pub fn parse(text: &str) -> Result<BTreeMap<String, BTreeSet<Capability>>, String> {
    let raw: BTreeMap<String, Vec<String>> = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let mut out = BTreeMap::new();
    for (plugin, names) in raw {
        let mut caps = BTreeSet::new();
        for n in names {
            match Capability::parse(&n) {
                Some(c) => {
                    caps.insert(c);
                }
                None => return Err(format!("unknown capability {n:?} granted to {plugin:?}")),
            }
        }
        out.insert(plugin, caps);
    }
    Ok(out)
}

/// Load grants, or nothing at all. A missing file means nothing is approved. A malformed one
/// grants nothing and says so: falling back to what was requested would turn a typo into a
/// privilege escalation.
pub fn load(path: &Path) -> BTreeMap<String, BTreeSet<Capability>> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    match parse(&text) {
        Ok(g) => g,
        Err(e) => {
            tracing::warn!(target: "plugins", "plugin grants: {} is not usable ({e}); granting nothing", path.display());
            BTreeMap::new()
        }
    }
}

/// Serialise grants to the JSON shape [`parse`] reads back, with plugin ids
/// and capability names in sorted order so writing the same grants twice
/// produces the same bytes rather than a spurious diff.
fn render(grants: &BTreeMap<String, BTreeSet<Capability>>) -> String {
    let raw: BTreeMap<&str, Vec<&str>> =
        grants.iter().map(|(id, caps)| (id.as_str(), caps.iter().map(|c| c.name()).collect())).collect();
    serde_json::to_string_pretty(&raw).expect("a set of capability names always serialises")
}

/// Replace the whole grants document at `path`, by a sibling file and a rename: a half-written one
/// reads as malformed, and every approval would silently vanish.
pub fn save(path: &Path, grants: &BTreeMap<String, BTreeSet<Capability>>) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.new");
    std::fs::write(&tmp, render(grants))?;
    std::fs::rename(&tmp, path)
}

/// Grant or revoke one capability for one plugin, leaving all else untouched. What a settings UI
/// calls. Granting also clears the denial recorded for it, which would otherwise still be shown.
pub fn set(path: &Path, plugin: &str, cap: Capability, on: bool) -> std::io::Result<()> {
    let mut grants = load(path);
    let entry = grants.entry(plugin.to_string()).or_default();
    if on {
        entry.insert(cap);
    } else {
        entry.remove(&cap);
        // An empty set means the same as an absent key, so drop it rather than leave `[]`.
        if entry.is_empty() {
            grants.remove(plugin);
        }
    }
    save(path, &grants)?;
    if on {
        let denials = crate::denials::path_in(path.parent().unwrap_or(Path::new(".")));
        if let Err(e) = crate::denials::clear(&denials, plugin, cap) {
            tracing::warn!(target: "plugins", "could not clear {plugin}'s recorded {} denial: {e}", cap.name());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
