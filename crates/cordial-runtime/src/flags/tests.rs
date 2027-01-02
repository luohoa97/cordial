/// The default must exist (games gate presence output on it) and the user must
/// be able to retract it, being a fingerprinting signal.
#[test]
fn the_bloxstrap_protocol_flag_is_a_default_the_user_can_overrule() {
    let builtin = super::builtin_layer();
    assert_eq!(
        builtin.values.get("FFlagUserLaunchedWithBloxstrap").map(String::as_str),
        Some("True"),
        "games gate their presence output on this"
    );

    let mut mine = std::collections::BTreeMap::new();
    mine.insert("FFlagUserLaunchedWithBloxstrap".to_string(), "False".to_string());
    let resolved = super::resolve(vec![builtin, super::Layer { source: super::Source::User, values: mine }]);
    assert_eq!(
        resolved["FFlagUserLaunchedWithBloxstrap"].value, "False",
        "the user layer must win, or the default is not opt-out"
    );
}
use super::*;

/// The window writes through `cordial_plugins::flag_document` and the client
/// reads through `read_layer`; this is what asserts the two agree.
#[test]
fn a_written_document_round_trips_through_the_loader() {
    let dir = std::env::temp_dir().join(format!("cordial-flags-rt-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();

    let values = cordial_plugins::flag_document::parse(r#"{"FFlagA": "True", "DFIntB": 12}"#).unwrap();
    cordial_plugins::flag_document::write(&user_path_in(&dir), &values).expect("write");

    let layer = read_layer(&user_path_in(&dir), Source::User).expect("read back");
    assert_eq!(layer.values, values);

    let _ = std::fs::remove_dir_all(&dir);
}

/// Both `FLog` value shapes must survive unchanged; no "helpful"
/// normalisation (`docs/analysis/flag-init.md` §22).
#[test]
fn a_flog_channels_value_survives_whichever_shape_it_was_written_in() {
    let dir = std::env::temp_dir().join("cordial-flags-test-flog-shape");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("flags.json");
    std::fs::write(&path, r#"{"FLogNativeDM":"Verbose","FLogAppShellReporter":9,"FLogNetwork":"7"}"#).unwrap();

    let layer = read_layer(&path, Source::User).expect("valid JSON should read");
    assert_eq!(layer.values["FLogNativeDM"], "Verbose");
    assert_eq!(layer.values["FLogAppShellReporter"], "9");
    assert_eq!(layer.values["FLogNetwork"], "7");
}

fn layer(source: Source, pairs: &[(&str, &str)]) -> Layer {
    Layer { source, values: pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
}

#[test]
fn the_user_beats_a_plugin() {
    let r = resolve(vec![
        layer(Source::Plugin("fps".into()), &[("DFFlagX", "false")]),
        layer(Source::User, &[("DFFlagX", "true")]),
    ]);
    assert_eq!(r["DFFlagX"].value, "true");
    assert_eq!(r["DFFlagX"].source, Source::User);
}

#[test]
fn a_losing_value_is_kept_so_the_conflict_can_be_explained() {
    let r = resolve(vec![
        layer(Source::Plugin("fps".into()), &[("DFFlagX", "false")]),
        layer(Source::User, &[("DFFlagX", "true")]),
    ]);
    assert_eq!(r["DFFlagX"].overridden, vec![(Source::Plugin("fps".into()), "false".to_string())]);
}

#[test]
fn two_plugins_disagreeing_is_recorded_not_hidden() {
    let r = resolve(vec![
        layer(Source::Plugin("a".into()), &[("FIntQ", "1")]),
        layer(Source::Plugin("b".into()), &[("FIntQ", "2")]),
    ]);
    // Deterministic — later layer wins — but the disagreement survives.
    assert_eq!(r["FIntQ"].value, "2");
    assert_eq!(r["FIntQ"].overridden.len(), 1);
    assert_eq!(r["FIntQ"].overridden[0].0, Source::Plugin("a".into()));
}

#[test]
fn untouched_flags_carry_no_conflict() {
    let r = resolve(vec![layer(Source::User, &[("FFlagY", "true")])]);
    assert!(r["FFlagY"].overridden.is_empty());
    assert_eq!(r["FFlagY"].source, Source::User);
}

#[test]
fn the_device_profile_key_carries_the_cordial_prefix_client_settings_filters_on() {
    // `client_settings.rs`'s `is_roblox_flag` checks this prefix to keep the
    // key out of Roblox's settings document.
    assert!(DEVICE_PROFILE_KEY.starts_with("Cordial"));
}

#[test]
fn device_profile_parses_every_spelling_and_nothing_else() {
    // The empty string means "the default".
    assert_eq!(DeviceProfile::parse(""), Some(DeviceProfile::default()));
    assert_eq!(DeviceProfile::parse("android-tablet"), Some(DeviceProfile::AndroidTablet));
    assert_eq!(DeviceProfile::parse("PC-Windows-11"), Some(DeviceProfile::PcWindows11));
    assert_eq!(DeviceProfile::parse("windows"), Some(DeviceProfile::PcWindows11));
    assert_eq!(DeviceProfile::parse("roblox-app"), Some(DeviceProfile::RobloxApp));
    assert_eq!(DeviceProfile::parse(" Roblox "), Some(DeviceProfile::RobloxApp));
    assert_eq!(DeviceProfile::parse("meta-quest"), Some(DeviceProfile::MetaQuest));
    assert_eq!(DeviceProfile::MetaQuest.label(), "meta-quest");
    assert_eq!(DeviceProfile::parse("ps5"), None);
}

#[test]
fn the_default_profile_is_the_one_the_engine_gets_with_nothing_set() {
    // `tests/default_identity.rs` holds the native half to the same answer.
    assert_eq!(DeviceProfile::default(), DeviceProfile::RobloxApp);
}

#[test]
fn an_absent_device_profile_flag_resolves_to_nothing_at_all() {
    // Nothing rather than a default, so the caller can tell "no layer
    // asked for an identity" from "a layer asked for the default one" --
    // `device_profile` is where the default is applied.
    let resolved = resolve(vec![layer(Source::User, &[("FFlagUnrelated", "true")])]);
    assert_eq!(device_profile_from_resolved(&resolved), None);
}

#[test]
fn the_pc_identity_is_reachable_through_the_flag_layer_by_its_cordial_key() {
    let resolved = resolve(vec![layer(Source::User, &[(DEVICE_PROFILE_KEY, "pc-windows-11")])]);
    assert_eq!(device_profile_from_resolved(&resolved), Some(DeviceProfile::PcWindows11));
}

#[test]
fn the_users_flag_file_beats_a_plugin_asking_for_the_other_identity() {
    // Same precedence rule as everything else in this module: the user's
    // own choice is the one thing a plugin must not override.
    let resolved = resolve(vec![
        layer(Source::Plugin("fps".into()), &[(DEVICE_PROFILE_KEY, "pc-windows-11")]),
        layer(Source::User, &[(DEVICE_PROFILE_KEY, "android-tablet")]),
    ]);
    assert_eq!(device_profile_from_resolved(&resolved), Some(DeviceProfile::AndroidTablet));
}

#[test]
fn a_flag_layer_is_exported_only_where_the_environment_says_nothing() {
    let resolved = resolve(vec![layer(Source::Plugin("p".into()), &[(DEVICE_PROFILE_KEY, "android-tablet")])]);
    assert_eq!(
        device_profile_to_export(None, &resolved),
        Some((DeviceProfile::AndroidTablet, Source::Plugin("p".into())))
    );
    // Set to anything, `--guest-arm64`'s `meta-quest` included, it wins.
    for env in ["pc-windows-11", "meta-quest", "amiga-500", ""] {
        assert_eq!(device_profile_to_export(Some(env.as_ref()), &resolved), None, "{env:?}");
    }
    assert_eq!(device_profile_to_export(None, &resolve(Vec::new())), None);
    let invalid = resolve(vec![layer(Source::User, &[(DEVICE_PROFILE_KEY, "amiga-500")])]);
    assert_eq!(device_profile_to_export(None, &invalid), None);
}

/// `XDG_CONFIG_HOME`, `CORDIAL_FLAGS` and `CORDIAL_PLUGIN_DIR` are
/// process-wide and tests run in parallel. `pub(crate)` so `plugin_host.rs`'s
/// tests take the same lock: two mutexes would not exclude each other.
pub(crate) static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

// `pub(crate)` so `display_refresh_tests` (this file, below) can share the
// same scratch-and-lock helper rather than a second copy of it -- the same
// reasoning `ENV`'s own `pub(crate)` already gives for `plugin_host.rs`.
pub(crate) fn scratch(tag: &str) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
    let guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let root = std::env::temp_dir().join(format!("cordial-flags-test-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::remove_var("CORDIAL_FLAGS");
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
    }
    (root, guard)
}

#[test]
fn one_profiles_overrides_are_not_another_profiles() {
    // One file for the whole machine would put a flag set on a test account
    // onto the account someone plays.
    let (root, _g) = scratch("isolation");
    let alt = root.join("profiles/alt");
    let main = root.join("profiles/main");
    std::fs::create_dir_all(&alt).unwrap();
    std::fs::create_dir_all(&main).unwrap();
    std::fs::write(user_path_in(&alt), r#"{"DFFlagDebugSomething":"true"}"#).unwrap();

    assert!(read_layer(&user_path_in(&alt), Source::User).is_some());
    assert!(
        read_layer(&user_path_in(&main), Source::User).is_none(),
        "an override made in another profile must not apply here"
    );
}

#[test]
fn a_pre_existing_global_overrides_file_is_moved_into_the_profile() {
    // Leaving it to be ignored would look exactly like overrides never
    // having worked, which is a bug report about the wrong thing.
    let (root, _g) = scratch("migrate");
    let profile = root.join("profiles/default");
    std::fs::create_dir_all(&profile).unwrap();
    let legacy = legacy_user_path();
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(&legacy, r#"{"FIntTaskSchedulerAutoThreadLimit":"8"}"#).unwrap();

    let moved = migrate_legacy_user_file(&profile).expect("the legacy file should have moved");
    assert_eq!(moved, user_path_in(&profile));
    assert!(!legacy.exists(), "the old file should be gone, not copied");
    let layer = read_layer(&moved, Source::User).expect("the moved file should read");
    assert_eq!(layer.values["FIntTaskSchedulerAutoThreadLimit"], "8");
}

#[test]
fn migration_never_overwrites_overrides_this_profile_already_has() {
    let (root, _g) = scratch("migrate-existing");
    let profile = root.join("profiles/alt");
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::write(user_path_in(&profile), r#"{"FIntQ":"1"}"#).unwrap();

    let legacy = legacy_user_path();
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(&legacy, r#"{"FIntQ":"2"}"#).unwrap();

    assert!(migrate_legacy_user_file(&profile).is_none());
    let layer = read_layer(&user_path_in(&profile), Source::User).unwrap();
    assert_eq!(layer.values["FIntQ"], "1", "the profile's own file must win");
    assert!(legacy.exists(), "and the old file is left untouched");
}

fn scratch_plugin_dir(tag: &str) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
    let guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let root = std::env::temp_dir().join(format!("cordial-flags-plugin-write-test-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("CORDIAL_PLUGIN_DIR", &root) };
    (root, guard)
}

#[test]
fn a_plugin_can_write_its_own_flags_layer_and_read_it_back() {
    let (root, _g) = scratch_plugin_dir("roundtrip");
    let values: BTreeMap<String, String> = [("FFlagFoo".to_string(), "true".to_string())].into_iter().collect();
    write_plugin_layer("tuner", &values).unwrap();

    let layer = read_layer(&root.join("tuner/flags.json"), Source::Plugin("tuner".into()))
        .expect("the written file should read back");
    assert_eq!(layer.values["FFlagFoo"], "true");
}

#[test]
fn writing_a_plugins_flags_replaces_rather_than_merges() {
    // The plugin is the only writer of its own file, so it must be able
    // to drop a flag it has stopped wanting overridden — a merge would
    // leave it there with nothing able to remove it.
    let (root, _g) = scratch_plugin_dir("replace");
    let first: BTreeMap<String, String> =
        [("FFlagA".to_string(), "true".to_string()), ("FFlagStale".to_string(), "true".to_string())]
            .into_iter()
            .collect();
    assert_eq!(write_plugin_layer("tuner", &first), Ok(true));
    assert_eq!(write_plugin_layer("tuner", &first), Ok(false), "unchanged");
    let second: BTreeMap<String, String> = [("FFlagA".to_string(), "false".to_string())].into_iter().collect();
    write_plugin_layer("tuner", &second).unwrap();

    let layer = read_layer(&root.join("tuner/flags.json"), Source::Plugin("tuner".into())).unwrap();
    assert_eq!(layer.values["FFlagA"], "false");
    assert!(!layer.values.contains_key("FFlagStale"), "{:?}", layer.values);
}

#[test]
fn a_plugin_id_that_is_not_valid_is_refused_rather_than_used_as_a_path() {
    let (_root, _g) = scratch_plugin_dir("bad-id");
    let values = BTreeMap::new();
    for bad in ["..", "../../etc", "a/b", "/etc/passwd"] {
        assert!(write_plugin_layer(bad, &values).is_err(), "{bad:?} should be refused");
    }
}

#[test]
fn an_oversized_flags_layer_is_refused() {
    let (_root, _g) = scratch_plugin_dir("oversized");
    let huge: BTreeMap<String, String> =
        [("FFlagHuge".to_string(), "x".repeat(MAX_PLUGIN_FLAGS_BYTES + 1))].into_iter().collect();
    assert!(write_plugin_layer("tuner", &huge).is_err());
}

#[test]
fn one_plugins_write_does_not_touch_another_plugins_flags_json() {
    let (root, _g) = scratch_plugin_dir("isolation");
    let a: BTreeMap<String, String> = [("FFlagA".to_string(), "true".to_string())].into_iter().collect();
    let b: BTreeMap<String, String> = [("FFlagB".to_string(), "true".to_string())].into_iter().collect();
    write_plugin_layer("plugin-a", &a).unwrap();
    write_plugin_layer("plugin-b", &b).unwrap();

    let layer_a = read_layer(&root.join("plugin-a/flags.json"), Source::Plugin("plugin-a".into())).unwrap();
    let layer_b = read_layer(&root.join("plugin-b/flags.json"), Source::Plugin("plugin-b".into())).unwrap();
    assert!(!layer_a.values.contains_key("FFlagB"));
    assert!(!layer_b.values.contains_key("FFlagA"));
}

#[test]
fn only_a_real_plugin_is_reported_as_shadowing_and_only_once() {
    let (root, _g) = scratch("shadow-report");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("flags.json"), "{}").unwrap();
    assert!(!newly_shadowing(&root), "a folder of written flags shadows nothing");
    std::fs::write(root.join("plugin.json"), "{}").unwrap();
    assert!(newly_shadowing(&root));
    assert!(!newly_shadowing(&root));
}

/// A user plugin may not take a first-party id, or a plugin the user did not
/// install could answer as one they trust.
#[test]
fn a_user_plugin_cannot_shadow_a_first_party_id() {
    let (root, _g) = scratch("shadow");
    let sys = root.join("sys");
    let usr = root.join("usr");
    std::fs::create_dir_all(sys.join("studio-links")).unwrap();
    std::fs::create_dir_all(usr.join("studio-links")).unwrap();
    std::fs::create_dir_all(usr.join("mine")).unwrap();
    std::fs::write(sys.join("studio-links/flags.json"), r#"{"FFlagFirstParty":"true"}"#).unwrap();
    std::fs::write(usr.join("studio-links/flags.json"), r#"{"FFlagImposter":"true"}"#).unwrap();
    std::fs::write(usr.join("mine/flags.json"), r#"{"FFlagMine":"true"}"#).unwrap();
    // Two that ship no flags: one that wrote some, and one somebody imitates.
    for id in ["writer", "bare"] {
        std::fs::create_dir_all(sys.join(id)).unwrap();
        std::fs::create_dir_all(usr.join(id)).unwrap();
        std::fs::write(usr.join(id).join("flags.json"), format!(r#"{{"FFlag_{id}":"true"}}"#)).unwrap();
    }
    std::fs::write(usr.join("bare/plugin.json"), "{}").unwrap();
    // SAFETY: `scratch` holds the lock these tests share for process env.
    unsafe {
        std::env::set_var("CORDIAL_SYSTEM_PLUGIN_DIR", &sys);
        std::env::set_var("CORDIAL_PLUGIN_DIR", &usr);
    }

    let resolved = resolve(collect());

    // SAFETY: as above.
    unsafe {
        std::env::remove_var("CORDIAL_SYSTEM_PLUGIN_DIR");
        std::env::remove_var("CORDIAL_PLUGIN_DIR");
    }
    assert!(resolved.contains_key("FFlagFirstParty"), "the system plugin should load");
    assert!(!resolved.contains_key("FFlagImposter"), "a user plugin must not take a first-party id");
    assert!(resolved.contains_key("FFlagMine"), "a user plugin with its own id still loads");
    assert!(resolved.contains_key("FFlag_writer"), "what a built-in plugin wrote is read");
    assert!(!resolved.contains_key("FFlag_bare"), "an ignored plugin's flags are ignored too");
}
