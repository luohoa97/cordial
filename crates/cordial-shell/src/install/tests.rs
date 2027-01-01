use super::*;

fn scratch(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("cordial-shell-install-test-{tag}"));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

/// `CORDIAL_APK` is process-wide, so the tests that care about it have to be
/// kept apart from each other. Same reasoning as `profile`'s own ENV mutex,
/// and the same reason: cargo runs these as threads of one process.
static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// An entry a launch may run, written to disk so `base_apk` finds a file.
fn kept(root: &Path, version: &str, signed: bool, with_apk: bool) -> Entry {
    let dir = root.join(version);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(LIBRARY), version).unwrap();
    if with_apk {
        std::fs::write(dir.join("base.apk"), format!("apk {version}")).unwrap();
        if signed {
            store::record_signer(&dir, &"ab".repeat(32)).unwrap();
        }
    }
    store::list_in(root).into_iter().find(|e| e.version == version).unwrap()
}

/// The certificate `kept` records, which the tests below trust.
fn trusted() -> Vec<String> {
    vec!["ab".repeat(32)]
}

/// A recorded signer is only as good as the set that is trusted now.
#[test]
fn an_entry_signed_by_a_certificate_no_longer_trusted_is_skipped_by_latest_and_refused_by_a_pin() {
    let dir = scratch("untrusted");
    let root = dir.join("builds");
    let entries = vec![kept(&root, "2.740.0.5", true, true), kept(&root, "2.738.0.1397", true, true)];
    // Trust nothing: Latest has nothing, and the pin names the fingerprint.
    assert!(matches!(pick(&entries, Choice::Latest, &[]), Err(NotFound::Unusable(_))));
    match pick(&entries, Choice::Pinned("2.740.0.5"), &[]) {
        Err(NotFound::Unusable(msg)) => assert!(msg.contains(&"ab".repeat(32)), "{msg}"),
        other => panic!("{other:?}"),
    }
    // Fingerprints compare without regard to case.
    assert!(pick(&entries, Choice::Latest, &["AB".repeat(32)]).is_ok());
}

/// The whole of ADR-106 as a launch meets it: a list on disk moves Latest, and nothing else.
#[test]
fn a_listed_build_gives_way_to_the_last_one_that_loaded_until_the_list_is_gone() {
    let root = scratch("listed").join("builds");
    for version in ["2.740.0.5", "2.739.0.1", "2.738.0.1397"] {
        kept(&root, version, true, true);
    }
    for version in ["2.740.0.5", "2.738.0.1397"] {
        store::record_loaded_by(&root.join(version), "0.37.8").unwrap();
    }
    let runs = |choice| pick(&store::list_in(&root), choice, &trusted()).unwrap().lib_dir;
    assert_eq!(runs(Choice::Latest), root.join("2.740.0.5"));

    let list = root.join(".known-broken-builds.json");
    std::fs::write(&list, r#"{"format":1,"builds":[{"roblox":"2.740.0.5"}]}"#).unwrap();
    assert_eq!(runs(Choice::Latest), root.join("2.738.0.1397"));
    assert_eq!(runs(Choice::Pinned("2.740.0.5")), root.join("2.740.0.5"), "a pin is the user's own choice");
    assert!(store::remove_in(&root, "2.738.0.1397", &[]).is_err(), "it is what Latest runs");

    cordial_update::broken::forget(&root);
    assert!(!list.exists());
    assert_eq!(runs(Choice::Latest), root.join("2.740.0.5"));
}

/// The decision a launch makes, over entries on disk: Latest is the newest
/// build a launch may run, and a build that is newer but unchecked or
/// without its archive does not take its place.
#[test]
fn latest_is_the_newest_build_that_can_be_run_and_the_pin_is_exact() {
    let dir = scratch("pick");
    let root = dir.join("builds");
    let entries = vec![
        kept(&root, "2.740.0.5", false, true),
        kept(&root, "2.739.0.1", true, false),
        kept(&root, "2.738.0.1397", true, true),
        kept(&root, "2.736.0.1408", true, true),
    ];
    let latest = pick(&entries, Choice::Latest, &trusted()).unwrap();
    assert_eq!(latest.lib_dir, root.join("2.738.0.1397"));
    assert_eq!(latest.apk, root.join("2.738.0.1397/base.apk"));
    let pinned = pick(&entries, Choice::Pinned("2.736.0.1408"), &trusted()).unwrap();
    assert_eq!(pinned.lib_dir, root.join("2.736.0.1408"));

    // A pin refuses and names itself; it never becomes Latest.
    for (pin, needle) in
        [("2.700.0.1", "not in Cordial's store"), ("2.739.0.1", "without the APK"), ("2.740.0.5", "who signed")]
    {
        match pick(&entries, Choice::Pinned(pin), &trusted()) {
            Err(NotFound::Unusable(msg)) => assert!(msg.contains(needle), "{pin}: {msg}"),
            other => panic!("{pin}: expected a refusal, got {other:?}"),
        }
    }
}

/// An empty store is the first-run state and not an error.
#[test]
fn an_empty_store_is_the_first_run_screen_and_an_unusable_one_is_a_message() {
    assert!(matches!(pick(&[], Choice::Latest, &trusted()), Err(NotFound::NoBuild)));
    let dir = scratch("pick-unusable");
    let root = dir.join("builds");
    let entries = vec![kept(&root, "2.740.0.5", false, true)];
    assert!(matches!(pick(&entries, Choice::Latest, &trusted()), Err(NotFound::Unusable(_))));
}

/// ADR-054 as a test: with Sober's file in place and a Settings APK saved,
/// a launch still finds an empty store.
#[test]
fn sober_and_a_saved_apk_are_not_launch_sources() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var(APK_OVERRIDE) };
    let dir = scratch("not-sources");
    let (data, home) = (dir.join("data"), dir.join("home"));
    let sober = sober_apk_under(&home);
    std::fs::create_dir_all(sober.parent().unwrap()).unwrap();
    std::fs::write(&sober, b"sober's base.apk").unwrap();
    let previous = (std::env::var_os("XDG_DATA_HOME"), std::env::var_os("HOME"));
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("XDG_DATA_HOME", &data);
        std::env::set_var("HOME", &home);
    }
    let outcome = resolve(&data.join("cordial/profiles/default"));
    for (k, v) in [("XDG_DATA_HOME", previous.0), ("HOME", previous.1)] {
        match v {
            // SAFETY: test only, see ADR-036.
            Some(v) => unsafe { std::env::set_var(k, v) },
            // SAFETY: test only, see ADR-036.
            None => unsafe { std::env::remove_var(k) },
        }
    }
    assert!(matches!(outcome, Err(NotFound::NoBuild)), "{outcome:?}");
    assert_eq!(std::fs::read(&sober).unwrap(), b"sober's base.apk", "and it was not touched");
}

#[test]
fn only_the_environment_override_turns_updates_off() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var(APK_OVERRIDE) };
    assert!(updates_blocked().is_none());
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var(APK_OVERRIDE, "/from/env/base.apk") };
    let why = updates_blocked();
    let installed = installed_version();
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var(APK_OVERRIDE) };
    assert!(why.unwrap().contains("CORDIAL_APK"));
    assert_eq!(installed, None, "the store says nothing about what an override runs");
}

/// An old `shell.json` that still names an engine directory must load, and
/// the value must go nowhere. See [`RobloxInstall`].
#[test]
fn a_saved_engine_directory_is_ignored_and_does_not_break_loading() {
    let old = r#"{"apk": "/chosen/base.apk", "lib_dir": "/old/lib/x86_64"}"#;
    let loaded: RobloxInstall = serde_json::from_str(old).unwrap();
    assert_eq!(loaded.apk, Some(PathBuf::from("/chosen/base.apk")));
    assert!(!serde_json::to_string(&loaded).unwrap().contains("lib_dir"));
}

#[test]
fn the_split_apk_is_tried_after_the_one_it_was_given() {
    // The engine is not in base.apk on a split build. Asserting otherwise
    // is the mistake this ordering exists to stop, so the order is pinned.
    let dir = scratch("candidates");
    let split_name = cordial_update::install::SPLIT_APK;
    for name in ["base.apk", split_name, "split_config.en.apk"] {
        std::fs::write(dir.join(name), b"not really a zip").unwrap();
    }
    let candidates = engine_candidates(&dir.join("base.apk"));
    assert_eq!(candidates[0], dir.join("base.apk"));
    assert!(candidates.contains(&dir.join(split_name)));
}

#[test]
fn the_detected_location_is_the_one_the_justfile_documents() {
    // `just dev` prints this path to anyone who has no build, and the two
    // must not drift: a user told to look in one place while the shell
    // looks in another has no way to tell which is wrong.
    let p = sober_apk_under(Path::new("/home/someone"));
    assert_eq!(
        p,
        Path::new(&format!(
            "/home/someone/.var/app/org.vinegarhq.Sober/data/sober/packages/{}/com.roblox.client/base.apk",
            cordial_update::apk::HOST_ABI
        ))
    );
}

#[test]
fn an_override_that_has_gone_away_is_reported_rather_than_ignored() {
    let dir = scratch("stale");
    match locate_override(&dir.join("gone.apk")) {
        Err(NotFound::Unusable(msg)) => assert!(msg.contains("CORDIAL_APK"), "{msg}"),
        other => panic!("expected a usable message, got {other:?}"),
    }
}

/// An APK-shaped zip whose engine is `engine`.
fn apk_holding(engine: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    w.start_file(LIBRARY_IN_APK, zip::write::SimpleFileOptions::default()).unwrap();
    w.write_all(engine).unwrap();
    w.finish().unwrap().into_inner()
}

#[test]
fn a_new_roblox_build_re_extracts_rather_than_running_the_old_engine() {
    // Presence alone must not count, or a new build runs the old engine.
    // Without the `is_current` call in `locate_verified` the second
    // assertion fails.
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var(APK_OVERRIDE) };
    let dir = scratch("restamp");
    let previous = std::env::var_os("XDG_CACHE_HOME");
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("XDG_CACHE_HOME", dir.join("cache")) };

    let apk = dir.join("base.apk");
    std::fs::write(&apk, apk_holding(b"the old engine")).unwrap();
    let first = locate_with(&apk, |_, _| Ok(None)).unwrap();
    assert_eq!(std::fs::read(first.lib_dir.join(LIBRARY)).unwrap(), b"the old engine");

    std::fs::write(&apk, apk_holding(b"the new engine, which is longer")).unwrap();
    let second = locate_with(&apk, |_, _| Ok(None)).unwrap();
    let got = std::fs::read(second.lib_dir.join(LIBRARY)).unwrap();

    match previous {
        // SAFETY: test only, see ADR-036.
        Some(v) => unsafe { std::env::set_var("XDG_CACHE_HOME", v) },
        // SAFETY: test only, see ADR-036.
        None => unsafe { std::env::remove_var("XDG_CACHE_HOME") },
    }
    assert_eq!(got, b"the new engine, which is longer", "the cache must follow the APK it was extracted from");
}

#[test]
fn an_unchanged_apk_does_not_re_extract() {
    // The control for the test above. Re-extracting every launch would be
    // 115 MB of pointless work.
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var(APK_OVERRIDE) };
    let dir = scratch("unchanged");
    let previous = std::env::var_os("XDG_CACHE_HOME");
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("XDG_CACHE_HOME", dir.join("cache")) };

    let apk = dir.join("base.apk");
    std::fs::write(&apk, apk_holding(b"the engine")).unwrap();
    let build = locate_with(&apk, |_, _| Ok(None)).unwrap();
    // Something no extraction would ever produce, so its survival is proof
    // the second call did not extract.
    std::fs::write(build.lib_dir.join(LIBRARY), b"left alone").unwrap();
    let again = locate_with(&apk, |_, _| Ok(None)).unwrap();
    let got = std::fs::read(again.lib_dir.join(LIBRARY)).unwrap();

    match previous {
        // SAFETY: test only, see ADR-036.
        Some(v) => unsafe { std::env::set_var("XDG_CACHE_HOME", v) },
        // SAFETY: test only, see ADR-036.
        None => unsafe { std::env::remove_var("XDG_CACHE_HOME") },
    }
    assert_eq!(got, b"left alone", "an unchanged APK must not re-extract");
}

/// **The override is never filed.** Extracting through the slot while it is
/// a link into a kept build must break the link and leave that build
/// alone, and the store must have no new entry afterwards.
#[test]
fn the_override_extracts_beside_the_store_and_files_nothing() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var(APK_OVERRIDE) };
    let dir = scratch("override-unfiled");
    let (cache, data) = (dir.join("cache"), dir.join("data"));
    let previous = (std::env::var_os("XDG_CACHE_HOME"), std::env::var_os("XDG_DATA_HOME"));
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("XDG_CACHE_HOME", &cache);
        std::env::set_var("XDG_DATA_HOME", &data);
    }

    let root = store::root();
    let entry = kept(&root, "2.738.0.1397", true, true);
    store::point_current_at(&engine_cache(), &entry.dir).unwrap();

    let apk = dir.join("base.apk");
    std::fs::write(&apk, apk_holding(b"an engine for this run only")).unwrap();
    let build = locate_with(&apk, |_, _| Ok(None)).unwrap();

    let after = store::list();
    let kept_bytes = std::fs::read(entry.dir.join(LIBRARY)).unwrap();
    let slot_is_link = std::fs::symlink_metadata(engine_cache()).unwrap().file_type().is_symlink();
    for (k, v) in [("XDG_CACHE_HOME", previous.0), ("XDG_DATA_HOME", previous.1)] {
        match v {
            // SAFETY: test only, see ADR-036.
            Some(v) => unsafe { std::env::set_var(k, v) },
            // SAFETY: test only, see ADR-036.
            None => unsafe { std::env::remove_var(k) },
        }
    }
    assert_eq!(std::fs::read(build.lib_dir.join(LIBRARY)).unwrap(), b"an engine for this run only");
    assert_eq!(after.len(), 1, "nothing was filed");
    assert_eq!(kept_bytes, b"2.738.0.1397", "the kept build was not written through the slot");
    assert!(!slot_is_link, "the link was broken, not followed");
}

#[test]
fn an_archive_without_the_engine_says_where_it_looked() {
    let dir = scratch("noengine");
    std::fs::write(dir.join("base.apk"), b"not really a zip").unwrap();
    let err = extract_engine(&dir.join("base.apk"), &dir.join("cache")).unwrap_err();
    assert!(err.contains("split_config"), "{err}");
}

/// Regression test for issue #51: a build the launcher was merely pointed
/// at must have its signature checked. Drives the real entry point, so
/// deleting the check fails here.
#[test]
fn an_unsigned_override_is_refused_by_the_real_entry_point() {
    let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var(APK_OVERRIDE) };
    let dir = scratch("unsigned");
    let previous = std::env::var_os("XDG_CACHE_HOME");
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("XDG_CACHE_HOME", dir.join("cache")) };

    let apk = dir.join("base.apk");
    std::fs::write(&apk, apk_holding(b"an engine nobody signed")).unwrap();
    let refused = locate_override(&apk);

    match previous {
        // SAFETY: test only, see ADR-036.
        Some(v) => unsafe { std::env::set_var("XDG_CACHE_HOME", v) },
        // SAFETY: test only, see ADR-036.
        None => unsafe { std::env::remove_var("XDG_CACHE_HOME") },
    }
    match refused {
        Err(NotFound::Unusable(msg)) => assert!(msg.contains("no APK signing block"), "{msg}"),
        other => panic!("an unsigned archive must not reach the loader, got {other:?}"),
    }
}
