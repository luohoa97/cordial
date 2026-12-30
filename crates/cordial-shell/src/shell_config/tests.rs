use super::*;

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join("cordial-shell-config-test");
    std::fs::create_dir_all(&dir).unwrap();
    dir.join(name)
}

#[test]
fn the_throttle_row_and_the_stored_word_agree() {
    // The `AdwComboRow` seam, and the word the client parses, checked
    // together — they are two encodings of the same three states and
    // nothing else would notice them drifting apart.
    for w in [ThrottleWhen::Visible, ThrottleWhen::Unfocused, ThrottleWhen::Off] {
        assert_eq!(ThrottleWhen::from_index(w.index()), w);
    }
    assert_eq!(ThrottleWhen::default(), ThrottleWhen::Visible);
    assert_eq!(ThrottleWhen::Visible.as_str(), "visible");
    assert_eq!(ThrottleWhen::Unfocused.as_str(), "unfocused");
    assert_eq!(ThrottleWhen::Off.as_str(), "off");
}

#[test]
fn the_touchscreen_words_are_the_ones_the_client_parses() {
    assert_eq!(ShellConfig::default().touchscreen.as_env(), None);
    let base = ShellConfig::default();
    for word in ["never", "always"] {
        assert_eq!(with_override(&base, "touchscreen", word).unwrap().touchscreen.as_env(), Some(word));
    }
}

#[test]
fn a_setting_is_typed_the_way_shell_json_types_it() {
    let base = ShellConfig::default();
    // A bool, an enum spelled as its stored word, and a plain string.
    assert!(with_override(&base, "mangohud", "true").unwrap().mangohud);
    assert_eq!(with_override(&base, "present_mode", "fifo").unwrap().present_mode, PresentMode::Fifo);
    assert_eq!(with_override(&base, "graphics", "vulkan").unwrap().graphics, "vulkan");
    // A string setting that happens to look like a number is still a string.
    assert_eq!(with_override(&base, "graphics", "123").unwrap().graphics, "123");
    // Nothing else about the config moves.
    let changed = with_override(&base, "mangohud", "true").unwrap();
    assert_eq!(ShellConfig { mangohud: false, ..changed }.profile, base.profile);
}

#[test]
fn a_wrong_value_or_name_is_refused_with_what_would_have_been_right() {
    let base = ShellConfig::default();
    let e = with_override(&base, "mangohud", "yes").unwrap_err();
    assert!(e.contains("mangohud=yes"), "{e}");
    let e = with_override(&base, "present_mode", "warp").unwrap_err();
    assert!(e.contains("fifo"), "serde names the variants it knows: {e}");
    let e = with_override(&base, "mangohood", "true").unwrap_err();
    assert!(e.contains("mangohud") && e.contains("present_mode"), "the valid names are listed: {e}");
    // The profile has a flag of its own, with its own validation.
    assert!(with_override(&base, "profile", "x").unwrap_err().contains("--profile"));
}

#[test]
fn an_optional_setting_that_is_not_set_yet_can_be_set() {
    let base = ShellConfig::default();
    assert_eq!(base.game_runtime, None);
    let changed = with_override(&base, "game_runtime", "rosemary").unwrap();
    assert_eq!(changed.game_runtime.as_deref(), Some("rosemary"));
    assert!(setting_keys().iter().any(|key| key == "game_runtime"));
}

#[test]
fn every_listed_setting_can_be_set_to_its_own_default() {
    // The listing and the setter must agree on what a setting is, or `--set`
    // would advertise keys it then refuses.
    let base = ShellConfig::default();
    let doc = serde_json::to_value(&base).unwrap();
    for key in setting_keys() {
        if key == "profile" {
            continue;
        }
        let raw = serde_json::to_string(&doc[&key]).unwrap();
        with_override(&base, &key, &raw).unwrap_or_else(|e| panic!("{key}: {e}"));
    }
}

#[test]
fn an_older_config_without_a_throttle_row_gets_the_visible_default() {
    // The row is new, so every existing shell.json lacks it. Landing on
    // anything but Visible would change behaviour for people who never
    // opened the setting.
    let p = scratch("no-throttle.json");
    std::fs::write(&p, br#"{"appearance":"dark","gamemode":true}"#).unwrap();
    assert_eq!(load(&p).throttle, ThrottleWhen::Visible);
}

#[test]
fn a_missing_file_defaults_to_system() {
    let p = scratch("missing.json");
    let _ = std::fs::remove_file(&p);
    assert_eq!(load(&p).appearance, AppearanceScheme::System);
}

#[test]
fn a_malformed_file_falls_back_to_defaults_rather_than_refusing_to_start() {
    let p = scratch("malformed.json");
    std::fs::write(&p, "{not json").unwrap();
    assert_eq!(load(&p).appearance, AppearanceScheme::System);
}

#[test]
fn one_value_this_cordial_does_not_know_costs_only_that_setting() {
    let p = scratch("unknown-value.json");
    let mut written = serde_json::to_value(every_setting_changed()).unwrap();
    written["appearance"] = "sepia".into();
    written["gamepad"] = 3.into();
    written["not_a_setting"] = "kept out".into();
    std::fs::write(&p, written.to_string()).unwrap();

    let want = ShellConfig {
        appearance: ShellConfig::default().appearance,
        gamepad: ShellConfig::default().gamepad,
        ..every_setting_changed()
    };
    let got = load(&p);
    assert_eq!(serde_json::to_value(&got).unwrap(), serde_json::to_value(&want).unwrap());

    // It was JSON, so there is nothing to put aside.
    save(&p, &got).unwrap();
    assert!(!p.with_extension("json.broken").exists());
}

#[test]
fn a_file_that_is_not_json_is_kept_beside_the_one_that_replaces_it() {
    let p = scratch("syntax-error.json");
    let kept = p.with_extension("json.broken");
    let _ = std::fs::remove_file(&kept);
    let typed = r#"{"appearance":"dark" "gamemode":false}"#;
    std::fs::write(&p, typed).unwrap();

    assert!(!load(&p).usage_count, "the file may have said no");
    assert!(load(&p.with_extension("absent")).usage_count, "nobody has said no yet");
    save(&p, &load(&p)).unwrap();
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), typed);

    // Once: the next save finds a readable file and leaves the copy alone.
    save(&p, &ShellConfig::default()).unwrap();
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), typed);
}

#[test]
fn a_saved_roblox_app_identity_is_the_default_now_and_windows_is_still_a_choice() {
    // `roblox-app` was its own entry while the default was a Windows PC.
    let mode = |text: &str| parse(text).expect("an object").graphics_optimization_mode;
    assert_eq!(mode(r#"{"graphics_optimization_mode": "roblox-app"}"#), GraphicsOptimization::Balanced);
    assert_eq!(GraphicsOptimization::Balanced.device_profile_env(), None);
    for dropped in ["more-cores", "fewer-cores"] {
        let saved = format!(r#"{{"graphics_optimization_mode": "{dropped}"}}"#);
        assert_eq!(mode(&saved), GraphicsOptimization::Balanced, "{dropped}");
    }
    let windows = mode(r#"{"graphics_optimization_mode": "windows-pc"}"#);
    assert_eq!(windows.device_profile_env(), Some("pc-windows-11"));
    for index in 0..3 {
        assert_eq!(GraphicsOptimization::from_index(index).index(), index);
    }
}

#[test]
fn a_saved_choice_round_trips() {
    let p = scratch("roundtrip.json");
    save(&p, &ShellConfig { appearance: AppearanceScheme::Dark, ..Default::default() }).unwrap();
    assert_eq!(load(&p).appearance, AppearanceScheme::Dark);
}

#[test]
fn a_config_with_every_setting_changed_loads_and_saves_back_unchanged() {
    let p = scratch("every-setting.json");
    save(&p, &every_setting_changed()).unwrap();
    let written = std::fs::read_to_string(&p).unwrap();
    let stored: serde_json::Value = serde_json::from_str(&written).unwrap();
    let default = serde_json::to_value(ShellConfig::default()).unwrap();
    for (key, value) in stored.as_object().unwrap() {
        assert_ne!(default.get(key), Some(value), "{key} is still at its default, so this proves nothing about it");
    }
    save(&p, &load(&p)).unwrap();
    assert_eq!(std::fs::read_to_string(&p).unwrap(), written);
}

#[test]
fn an_unusable_render_scale_is_native_and_costs_no_other_setting() {
    let p = scratch("render-scale.json");
    for (stored, expected) in [("75", 75), ("200", 200), ("0", 100), ("75.5", 100), ("\"big\"", 100), ("null", 100)]
    {
        std::fs::write(&p, format!(r#"{{"appearance":"dark","render_scale":{stored}}}"#)).unwrap();
        let config = load(&p);
        assert_eq!((config.render_scale, config.appearance), (expected, AppearanceScheme::Dark), "{stored}");
    }
}

#[test]
fn a_config_written_before_the_roblox_fields_existed_still_loads() {
    // Everyone who has run this shell may have a `shell.json` holding only
    // `appearance`.
    let p = scratch("older-schema.json");
    std::fs::write(&p, r#"{"appearance":"dark"}"#).unwrap();
    let config = load(&p);
    assert_eq!(config.appearance, AppearanceScheme::Dark);
    assert_eq!(config.profile, DEFAULT_PROFILE);
    assert_eq!(config.roblox, crate::install::RobloxInstall::default());
    // The performance fields are newer still, and the same argument
    // applies to them: everybody's shell.json predates them.
    assert!(config.gamemode, "an older config must still get GameMode's default");
    assert!(!config.mangohud);
    assert!(!config.vkbasalt, "vkbasalt is newer still and every existing shell.json predates it");
}

#[test]
fn a_layout_from_a_newer_cordial_is_the_shelf_and_the_rest_is_kept() {
    let p = scratch("newer-layout.json");
    std::fs::write(&p, r#"{"launcher_layout": "carousel", "profile": "kept", "mangohud": true}"#).unwrap();
    let config = load(&p);
    assert_eq!(config.launcher_layout, LauncherLayout::Shelf);
    assert_eq!((config.profile.as_str(), config.mangohud), ("kept", true));
}

#[test]
fn the_update_settings_round_trip() {
    // Same shape as `a_saved_choice_round_trips`, for the same reason: a
    // control that accepts a choice and does not keep it is worse than one
    // that refuses, because the user finds out a launch later.
    use cordial_update::settings::{Automatic, DownloadOn};
    let p = scratch("updates.json");
    save(
        &p,
        &ShellConfig {
            automatic_updates: Automatic::Manual,
            download_on: DownloadOn { metered: true },
            ..Default::default()
        },
    )
    .unwrap();
    let back = load(&p);
    assert_eq!(back.automatic_updates, Automatic::Manual);
    assert!(back.download_on.metered);
}

#[test]
fn a_config_written_before_the_update_settings_existed_gets_their_defaults() {
    // Everybody's shell.json predates these three controls, and a launcher
    // that refuses to start over a field it has just invented is a worse
    // failure than any it exists to report.
    use cordial_update::settings::Automatic;
    let p = scratch("pre-updates.json");
    std::fs::write(&p, r#"{"appearance":"dark","profile":"default"}"#).unwrap();
    let config = load(&p);
    assert_eq!(config.automatic_updates, Automatic::Background);
    assert!(!config.download_on.metered, "a data allowance is not the default to spend");
}

#[test]
fn the_performance_switches_round_trip() {
    // Both directions, because both defaults are worth being able to
    // reverse and a setting that only saves the value it already had would
    // pass a one-way test.
    let p = scratch("performance.json");
    save(&p, &ShellConfig { gamemode: false, mangohud: true, vkbasalt: true, ..Default::default() }).unwrap();
    let back = load(&p);
    assert!(!back.gamemode);
    assert!(back.mangohud);
    assert!(back.vkbasalt);
}

#[test]
fn the_roblox_apk_round_trips() {
    let p = scratch("roblox.json");
    let mut config = ShellConfig::default();
    config.roblox.apk = Some(PathBuf::from("/somewhere/base.apk"));
    config.profile = "alt_account".into();
    save(&p, &config).unwrap();
    let back = load(&p);
    assert_eq!(back.roblox.apk, config.roblox.apk);
    assert_eq!(back.profile, "alt_account");
}

#[test]
fn an_unanswered_portal_is_dark_rather_than_light() {
    // Unknown is dark: without a session bus `Default` rendered light on a
    // `prefer-dark` desktop.
    assert_eq!(system_scheme(None), libadwaita::ColorScheme::ForceDark);
}

#[test]
fn a_desktop_that_answers_is_still_followed_live() {
    // `Default` alone keeps tracking changes, and forcing dark would take
    // light from somebody who chose it.
    for reported in [0, 1, 2] {
        assert_eq!(system_scheme(Some(reported)), libadwaita::ColorScheme::Default);
    }
}

/// Files written while the launcher still had an audio picker, a recorder
/// and a sign-in ticket switch carry keys that no longer exist. They must
/// load, not reset the rest of the file.
#[test]
fn a_file_with_removed_keys_still_loads() {
    let p = scratch("removed-keys.json");
    std::fs::write(
        &p,
        r#"{"appearance":"dark","audio_output":"some-sink","audio_input":"a-mic","record_session":true,"record_audio":true,"carry_launch_ticket":true}"#,
    )
    .unwrap();
    assert_eq!(load(&p).appearance, AppearanceScheme::Dark);
}

#[test]
fn index_and_from_index_agree_with_each_other() {
    for scheme in [AppearanceScheme::Light, AppearanceScheme::Dark, AppearanceScheme::System] {
        assert_eq!(AppearanceScheme::from_index(scheme.index()), scheme);
    }
}

/// Controllers are on by default and the off switch round-trips. A
/// field-level `#[serde(default)]` would make them off for every existing
/// install.
#[test]
fn controllers_are_on_unless_the_switch_says_otherwise() {
    assert!(ShellConfig::default().gamepad, "a fresh install has controllers on");
    let older = r#"{"gamemode":true,"graphics":"automatic","mangohud":false}"#;
    let parsed: ShellConfig = serde_json::from_str(older).expect("an older shell.json must load");
    assert!(parsed.gamepad, "a config predating the key must not read as controllers off");
    let off: ShellConfig = serde_json::from_str(r#"{"gamepad":false}"#).unwrap();
    assert!(!off.gamepad, "an explicit false must survive");
}

/// Nothing is chosen for a fresh install, or for a file that predates the
/// key: the client takes MAILBOX itself, and a plugin may say otherwise.
#[test]
fn a_fresh_install_leaves_the_present_mode_to_the_client() {
    assert_eq!(ShellConfig::default().present_mode, PresentMode::Automatic);
    let older = r#"{"gamemode":true,"graphics":"automatic","mangohud":false}"#;
    let parsed: ShellConfig = serde_json::from_str(older).expect("an older shell.json must load");
    assert_eq!(parsed.present_mode, PresentMode::Automatic);
}

/// Mailbox was a choice of its own and resolved to what Automatic does.
/// Automatic must send nothing, or ADR-020's plugin path is unreachable.
#[test]
fn a_saved_mailbox_is_automatic_and_passes_no_variable() {
    let saved = parse(r#"{"present_mode":"mailbox","mangohud":true}"#).expect("an object");
    assert_eq!((saved.present_mode, saved.mangohud), (PresentMode::Automatic, true));
    assert_eq!(saved.present_mode.as_env(), None);
    assert_eq!(serde_json::to_value(&saved).unwrap()["present_mode"], "automatic");
    for mode in [PresentMode::Fifo, PresentMode::Immediate] {
        assert!(mode.as_env().is_some(), "{mode:?} must name itself to the client");
    }
}

/// The combo's positions and the enum must not drift: only the list order
/// in `settings/` ties them.
#[test]
fn the_combo_rows_and_the_stored_words_agree() {
    for mode in [PresentMode::Automatic, PresentMode::Fifo, PresentMode::Immediate] {
        assert_eq!(PresentMode::from_index(mode.index()), mode);
    }
}

/// The Frame rate row writes a FastFlag now and not this key. A
/// `shell.json` that still carries the key, in any spelling an earlier build
/// wrote, must load and have it ignored rather than fail to parse.
#[test]
fn a_config_that_still_has_the_removed_frame_rate_limit_key_loads() {
    for old in [
        r#"{"frame_rate_limit":"cap240"}"#,
        r#"{"frame_rate_limit":"unlimited"}"#,
        r#"{"frame_rate_limit":"display"}"#,
    ] {
        serde_json::from_str::<ShellConfig>(old).unwrap_or_else(|e| panic!("{old}: {e}"));
    }
}

/// A saved config no longer carries the removed key, so a downgrade does not
/// find a stale cap.
#[test]
fn a_saved_config_does_not_write_the_removed_key() {
    let text = serde_json::to_string(&ShellConfig::default()).unwrap();
    assert!(!text.contains("frame_rate_limit"), "{text}");
}

/// An older `shell.json` must load, with the warning unseen.
#[test]
fn an_older_config_without_the_multi_instance_flag_has_not_seen_the_warning() {
    let older = r#"{"gamemode":true,"profile":"default"}"#;
    let parsed: ShellConfig = serde_json::from_str(older).expect("an older shell.json must load");
    assert!(!parsed.multi_instance_warning_seen);
}

#[test]
fn accepting_the_multi_instance_warning_round_trips() {
    let p = scratch("multi-instance.json");
    save(&p, &ShellConfig { multi_instance_warning_seen: true, ..Default::default() }).unwrap();
    assert!(load(&p).multi_instance_warning_seen);
}

/// Needs a directory on a small filesystem it may fill, so it does not run
/// by default: `unshare -rm` and a 64 KiB tmpfs is enough, see the commit.
#[test]
#[ignore = "fills the filesystem under CORDIAL_TEST_FULL_FS_DIR"]
fn a_save_on_a_full_disk_keeps_the_previous_settings() {
    use std::io::Write;
    let dir = PathBuf::from(std::env::var("CORDIAL_TEST_FULL_FS_DIR").expect("set CORDIAL_TEST_FULL_FS_DIR"));
    let p = dir.join("shell.json");
    save(&p, &ShellConfig { profile: "mine".into(), gamemode: false, ..Default::default() }).unwrap();
    let mut filler = std::fs::File::create(dir.join("filler")).unwrap();
    while filler.write_all(&[0u8; 4096]).is_ok() {}
    drop(filler);

    let bigger =
        ShellConfig { profile: "mine".into(), unpacked_plugins: vec!["x".repeat(16 * 1024)], ..Default::default() };
    assert!(save(&p, &bigger).is_err(), "the disk is full, so the save has to fail");
    let after = load_file(&p);
    assert_eq!(after.profile, "mine", "the settings that were on disk are gone");
    assert!(!after.gamemode);
}
