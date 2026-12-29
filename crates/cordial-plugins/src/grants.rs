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
mod tests {
    use super::*;

    use crate::scratch;

    /// A profile's own file, whatever `CORDIAL_PLUGIN_GRANTS` says here: the override points every
    /// profile at one file, which is the arrangement these tests exist to prove is gone.
    fn path_in(profile_dir: &Path) -> PathBuf {
        path_or(None, profile_dir)
    }

    fn migrate_into(profile_dir: &Path, legacy: &Path) -> Option<PathBuf> {
        migrate(legacy, path_in(profile_dir), profile_dir)
    }

    #[test]
    fn the_override_is_one_file_for_every_profile() {
        let everywhere = || Some("/x/grants.json".into());
        assert_eq!(path_or(everywhere(), Path::new("/a")), path_or(everywhere(), Path::new("/b")));
    }

    #[test]
    fn grants_parse() {
        let g = parse(r#"{"a":["log","flags.read"],"b":[]}"#).unwrap();
        assert!(g["a"].contains(&Capability::Log));
        assert!(g["a"].contains(&Capability::FlagsRead));
        assert!(g["b"].is_empty());
    }

    #[test]
    fn an_unknown_capability_is_refused() {
        // Dropping it silently would grant less than the user thinks.
        assert!(parse(r#"{"a":["log","process.spawn"]}"#).is_err());
    }

    #[test]
    fn a_missing_file_grants_nothing() {
        assert!(load(Path::new("/nonexistent/plugin-grants.json")).is_empty());
    }

    #[test]
    fn a_malformed_file_grants_nothing_rather_than_everything() {
        let dir = std::env::temp_dir().join("cordial-grants-test");
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("bad.json");
        std::fs::write(&p, "{not json").unwrap();
        assert!(load(&p).is_empty());
    }

    #[test]
    fn approving_a_plugin_in_one_profile_grants_it_nothing_in_another() {
        // A grant in a throwaway profile must not hold in the one someone plays on.
        let root = scratch("isolation");
        let throwaway = root.join("throwaway");
        let main = root.join("main");
        std::fs::create_dir_all(&throwaway).unwrap();
        std::fs::create_dir_all(&main).unwrap();
        std::fs::write(path_in(&throwaway), r#"{"sketchy-plugin":["presence.set","url.open"]}"#).unwrap();

        assert!(load(&path_in(&throwaway)).contains_key("sketchy-plugin"));
        assert!(load(&path_in(&main)).is_empty(), "a grant made in another profile must not follow the plugin here");
    }

    #[test]
    fn a_pre_existing_global_grants_file_is_moved_into_the_profile() {
        // Ignoring it instead would present as every plugin having silently
        // lost its permissions, with the old file still sitting there looking
        // correct.
        let root = scratch("migrate");
        let profile = root.join("profiles/default");
        std::fs::create_dir_all(&profile).unwrap();
        let legacy = root.join("config/cordial/plugin-grants.json");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, r#"{"flag-inspector":["flags.read","log"]}"#).unwrap();

        let moved = migrate_into(&profile, &legacy).expect("the legacy file should have moved");
        assert_eq!(moved, path_in(&profile));
        assert!(!legacy.exists(), "the old file should be gone, not copied");
        assert!(load(&moved).contains_key("flag-inspector"));
    }

    #[test]
    fn migration_never_overwrites_grants_this_profile_already_has() {
        // Approvals made here are the user's most recent decision about this
        // profile; a stale global file must not be able to widen or replace
        // them.
        let root = scratch("migrate-existing");
        let profile = root.join("profiles/alt");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(path_in(&profile), r#"{"flag-inspector":["log"]}"#).unwrap();

        let legacy = root.join("config/cordial/plugin-grants.json");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, r#"{"flag-inspector":["flags.read","flags.write","log"]}"#).unwrap();

        assert!(migrate_into(&profile, &legacy).is_none());
        let held = load(&path_in(&profile));
        assert_eq!(held["flag-inspector"].len(), 1, "the profile's own grants must win");
        assert!(legacy.exists(), "and the old file is left where it was, untouched");
    }

    #[test]
    fn migration_moves_into_one_profile_rather_than_seeding_every_one() {
        // Copying would faithfully rebuild the global allow-list this change
        // exists to remove: the second profile has to come up at default deny.
        let root = scratch("migrate-once");
        let first = root.join("profiles/default");
        let second = root.join("profiles/alt");
        std::fs::create_dir_all(&first).unwrap();
        std::fs::create_dir_all(&second).unwrap();
        let legacy = root.join("config/cordial/plugin-grants.json");
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, r#"{"sketchy-plugin":["url.open"]}"#).unwrap();

        assert!(migrate_into(&first, &legacy).is_some());
        assert!(migrate_into(&second, &legacy).is_none());
        assert!(load(&path_in(&second)).is_empty());
    }

    #[test]
    fn granting_one_capability_persists_and_leaves_the_rest_of_the_file_alone() {
        // The call a settings UI wants: flip one checkbox, touch nothing else.
        let root = scratch("set-grant");
        let dir = root.join("profile");
        std::fs::create_dir_all(&dir).unwrap();
        let path = path_in(&dir);
        std::fs::write(&path, r#"{"themer":["log"]}"#).unwrap();

        set(&path, "flag-inspector", Capability::FlagsRead, true).unwrap();

        let grants = load(&path);
        assert!(grants["flag-inspector"].contains(&Capability::FlagsRead));
        assert_eq!(grants["themer"], [Capability::Log].into_iter().collect(), "untouched");
    }

    #[test]
    fn revoking_one_capability_leaves_its_siblings_granted() {
        let root = scratch("set-revoke");
        let dir = root.join("profile");
        std::fs::create_dir_all(&dir).unwrap();
        let path = path_in(&dir);
        std::fs::write(&path, r#"{"flag-inspector":["flags.read","log"]}"#).unwrap();

        set(&path, "flag-inspector", Capability::FlagsRead, false).unwrap();

        let grants = load(&path);
        assert!(!grants["flag-inspector"].contains(&Capability::FlagsRead));
        assert!(grants["flag-inspector"].contains(&Capability::Log), "log should still be granted");
    }

    #[test]
    fn revoking_the_last_capability_drops_the_plugin_from_the_file_rather_than_leaving_an_empty_list() {
        // A fully revoked plugin leaves no `"id": []` behind.
        let root = scratch("set-revoke-last");
        let dir = root.join("profile");
        std::fs::create_dir_all(&dir).unwrap();
        let path = path_in(&dir);
        std::fs::write(&path, r#"{"flag-inspector":["log"]}"#).unwrap();

        set(&path, "flag-inspector", Capability::Log, false).unwrap();

        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("flag-inspector"), "{text}");
        assert!(load(&path).is_empty());
    }

    #[test]
    fn granting_a_capability_to_a_plugin_nobody_has_approved_yet_creates_its_entry() {
        let root = scratch("set-new");
        let dir = root.join("profile");
        std::fs::create_dir_all(&dir).unwrap();
        let path = path_in(&dir);
        assert!(!path.exists());

        set(&path, "brand-new", Capability::Log, true).unwrap();

        assert!(load(&path)["brand-new"].contains(&Capability::Log));
    }

    #[test]
    fn a_capability_granted_in_one_profile_is_not_granted_in_another() {
        // The ADR-013 isolation again, through the write path.
        let root = scratch("set-isolation");
        let throwaway = root.join("throwaway");
        let main = root.join("main");
        std::fs::create_dir_all(&throwaway).unwrap();
        std::fs::create_dir_all(&main).unwrap();

        set(&path_in(&throwaway), "sketchy-plugin", Capability::PresenceSet, true).unwrap();

        assert!(load(&path_in(&throwaway))["sketchy-plugin"].contains(&Capability::PresenceSet));
        assert!(load(&path_in(&main)).is_empty(), "a grant written in one profile must not be readable from another");
    }

    #[test]
    fn saving_replaces_the_whole_document() {
        let root = scratch("save-whole");
        let dir = root.join("profile");
        std::fs::create_dir_all(&dir).unwrap();
        let path = path_in(&dir);
        std::fs::write(&path, r#"{"stale-plugin":["log"]}"#).unwrap();

        let mut fresh = BTreeMap::new();
        fresh.insert("themer".to_string(), [Capability::Log].into_iter().collect());
        save(&path, &fresh).unwrap();

        let grants = load(&path);
        assert!(!grants.contains_key("stale-plugin"), "{grants:?}");
        assert!(grants["themer"].contains(&Capability::Log));
    }
}
