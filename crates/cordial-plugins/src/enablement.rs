//! Whether a plugin runs at all, kept apart from what it may do.
//!
//! ```json
//! { "flag-inspector": false }
//! ```
//!
//! Not the grants file: if disabling meant revoking, re-enabling would cost every approval again,
//! and people would leave a suspect plugin on. **Absence means enabled**, still subject to its
//! grants, which start at nothing
//! ([ADR-003](../../../docs/adr/ADR-003-plugin-isolation.md)). "Not decided what to allow" and
//! "switched off" must not be shown as one state. Per profile, beside `plugin-grants.json`
//! ([ADR-013](../../../docs/adr/ADR-013-per-profile-configuration.md)).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// This profile's enablement file.
pub fn path_in(profile_dir: &Path) -> PathBuf {
    profile_dir.join("plugin-enabled.json")
}

/// Everything the user has an opinion about, by plugin id.
///
/// A missing or malformed file reads as no opinions, so each plugin falls back to its default: on
/// for user installs, **off** for [`SHIPS_DISABLED`]. Not a fail-open: the grants file still
/// decides what a plugin can do, and it fails closed.
pub fn load(path: &Path) -> BTreeMap<String, bool> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    match serde_json::from_str(&text) {
        Ok(map) => map,
        Err(e) => {
            // Says what actually happens rather than what this used to do.
            // "Every plugin as enabled" would send somebody whose fps-flex did
            // not start looking at a file that is not the reason.
            tracing::warn!(
                target: "plugins",
                "{} is not usable ({e}); no opinions recorded, so each plugin \
                 falls back to its own default",
                path.display()
            );
            BTreeMap::new()
        }
    }
}

/// The key under which the master switch is recorded. `*` cannot collide with a plugin, since
/// `manifest::is_valid_id` refuses it, and one document means two files cannot disagree.
pub const ALL: &str = "*";

/// Whether plugins run at all in this profile, the master switch in Settings. Absent means yes.
pub fn plugins_allowed(profile_dir: &Path) -> bool {
    load(&path_in(profile_dir)).get(ALL).copied().unwrap_or(true)
}

/// Record whether plugins run at all in this profile.
pub fn set_plugins_allowed(profile_dir: &Path, on: bool) -> std::io::Result<()> {
    set_enabled(profile_dir, ALL, on)
}

/// Whether `id` runs in this profile. Absent means yes; see the module docs.
///
/// The master switch is checked here, so no caller can forget it: "Use Plugins" off with processes
/// still running would be a stub returning success.
pub fn is_enabled(profile_dir: &Path, id: &str) -> bool {
    let opinions = load(&path_in(profile_dir));
    if !opinions.get(ALL).copied().unwrap_or(true) {
        return false;
    }
    opinions.get(id).copied().unwrap_or_else(|| default_for(id))
}

/// Plugins that ship with Cordial and start switched **off**: nobody chose them, so they must not
/// change how a machine behaves until somebody does. `fps-flex` uncaps presentation, which on a
/// laptop is heat and battery.
///
/// A list of ids, not a manifest field, or a plugin could declare itself on.
const SHIPS_DISABLED: &[&str] = &["fps-flex"];

/// What [`is_enabled`] answers for a plugin nobody has an opinion about.
pub fn default_for(id: &str) -> bool {
    !SHIPS_DISABLED.contains(&id)
}

/// Record that `id` should or should not run in this profile.
///
/// Written aside and renamed: a half-written document reads as malformed, which would silently
/// re-enable every plugin the user turned off.
pub fn set_enabled(profile_dir: &Path, id: &str, on: bool) -> std::io::Result<()> {
    let path = path_in(profile_dir);
    let mut map = load(&path);
    // Only exceptions are stored, measured against **this plugin's own default** and not against
    // `true`: dropping the entry whenever `on` would make enabling a ships-off plugin revert on
    // the next launch.
    if on == default_for(id) {
        map.remove(id);
    } else {
        map.insert(id.to_string(), on);
    }

    std::fs::create_dir_all(profile_dir)?;
    let text =
        serde_json::to_string_pretty(&map).map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    let tmp = path.with_extension("json.new");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, &path)
}

#[cfg(test)]
mod tests {
    /// `is_enabled` defaults to true, which is wrong for a plugin that arrived with Cordial: if
    /// `fps-flex` defaulted on, every user would get uncapped presentation unasked.
    #[test]
    fn a_built_in_that_changes_the_machine_ships_off() {
        let dir = scratch("ships-disabled");
        assert!(!super::is_enabled(&dir, "fps-flex"), "fps-flex must ship disabled");
        assert!(super::is_enabled(&dir, "some-plugin-a-user-installed"));
    }

    /// An unrecorded "on" for a default-off plugin would revert on the next launch.
    #[test]
    fn the_user_can_overrule_the_shipped_default_both_ways() {
        let dir = scratch("ships-disabled-override");
        super::set_enabled(&dir, "fps-flex", true).unwrap();
        assert!(super::is_enabled(&dir, "fps-flex"));
        super::set_enabled(&dir, "fps-flex", false).unwrap();
        assert!(!super::is_enabled(&dir, "fps-flex"));
    }

    /// The master switch still wins over a shipped default.
    #[test]
    fn turning_plugins_off_beats_an_enabled_built_in() {
        let dir = scratch("ships-disabled-master");
        super::set_enabled(&dir, "fps-flex", true).unwrap();
        super::set_plugins_allowed(&dir, false).unwrap();
        assert!(!super::is_enabled(&dir, "fps-flex"));
    }

    use super::*;
    use crate::scratch;

    #[test]
    fn a_plugin_nobody_has_an_opinion_about_is_enabled() {
        // Absence is not "off". An installed plugin with no grants still does
        // nothing, but for a reason the user has to be able to tell apart.
        let dir = scratch("default-on");
        assert!(is_enabled(&dir, "flag-inspector"));
    }

    #[test]
    fn turning_one_off_and_on_again_round_trips() {
        let dir = scratch("roundtrip");
        set_enabled(&dir, "flag-inspector", false).unwrap();
        assert!(!is_enabled(&dir, "flag-inspector"));
        assert!(is_enabled(&dir, "themer"), "one plugin's state must not decide another's");
        set_enabled(&dir, "flag-inspector", true).unwrap();
        assert!(is_enabled(&dir, "flag-inspector"));
    }

    #[test]
    fn re_enabling_leaves_no_entry_behind() {
        // The file records exceptions only, so that "absent means enabled" is
        // true of the file on disk and not merely of this module's reading of
        // it.
        let dir = scratch("exceptions");
        set_enabled(&dir, "a", false).unwrap();
        set_enabled(&dir, "a", true).unwrap();
        let text = std::fs::read_to_string(path_in(&dir)).unwrap();
        assert!(!text.contains("\"a\""), "{text}");
    }

    #[test]
    fn disabling_is_not_stored_where_grants_are() {
        // The whole point of the module. Turning a plugin off must leave its
        // approvals exactly where they were, or re-enabling costs the user
        // every decision again.
        let dir = scratch("separate");
        let grants = crate::grants::path_in(&dir);
        std::fs::write(&grants, r#"{"flag-inspector":["flags.read"]}"#).unwrap();
        set_enabled(&dir, "flag-inspector", false).unwrap();
        assert_ne!(path_in(&dir), grants);
        let still = crate::grants::load(&grants);
        assert!(still.get("flag-inspector").is_some_and(|c| !c.is_empty()), "disabling must not touch the grants file");
    }

    #[test]
    fn the_master_switch_stops_every_plugin_without_touching_their_own_entries() {
        // What "Use Plugins" off has to mean: nothing runs, and turning it back
        // on restores exactly the per-plugin choices that were there before --
        // including one plugin the user had separately switched off.
        let dir = scratch("master");
        set_enabled(&dir, "off-anyway", false).unwrap();
        assert!(is_enabled(&dir, "ordinary"));

        set_plugins_allowed(&dir, false).unwrap();
        assert!(!plugins_allowed(&dir));
        assert!(!is_enabled(&dir, "ordinary"), "the master switch must stop a plugin nobody disabled");
        assert!(!is_enabled(&dir, "off-anyway"));

        set_plugins_allowed(&dir, true).unwrap();
        assert!(is_enabled(&dir, "ordinary"));
        assert!(!is_enabled(&dir, "off-anyway"), "the master switch must not clear an individual choice");
    }

    #[test]
    fn the_master_key_cannot_be_mistaken_for_a_plugin() {
        // The whole reason one document can hold both. If `is_valid_id` ever
        // grew to allow `*`, a plugin called that would silently become the
        // master switch.
        assert!(!crate::manifest::is_valid_id(ALL));
    }

    #[test]
    fn a_malformed_file_does_not_silently_disable_everything() {
        let dir = scratch("malformed");
        std::fs::write(path_in(&dir), "{not json").unwrap();
        assert!(is_enabled(&dir, "anything"));
    }
}
