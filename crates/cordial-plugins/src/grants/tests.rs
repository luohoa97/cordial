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
