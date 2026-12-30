use super::*;
use std::io::Write;

fn scratch(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("cordial-shell-migration-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn env_in(dir: &Path) -> Env {
    Env {
        cache_store: dir.join("cache/cordial/builds"),
        store_root: dir.join("data/cordial/builds"),
        slot: dir.join("cache/cordial/lib/x86_64"),
        managed_apk: None,
        sober_apk: None,
        profiles: Vec::new(),
        // A key no archive made here was signed with: every filing is refused.
        trusted: vec!["44932ea35a17a267372d71b54d1a0cb3da0dca5113e94406ae2fe18090ba1477".into()],
    }
}

/// An APK-shaped zip whose engine scans as `version`, with no signature.
fn unsigned_apk(path: &Path, version: &str) {
    let mut w = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    w.start_file(cordial_update::apk::LIBRARY_IN_APK, zip::write::SimpleFileOptions::default()).unwrap();
    let mut engine = b"\0not an engine\0".to_vec();
    engine.extend_from_slice(version.as_bytes());
    engine.push(0);
    w.write_all(&engine).unwrap();
    w.finish().unwrap();
}

fn launchable(root: &Path, v: &str) {
    let dir = root.join(v);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("libroblox.so"), v).unwrap();
    std::fs::write(dir.join("base.apk"), format!("apk {v}")).unwrap();
    store::record_signer(&dir, &"ab".repeat(32)).unwrap();
}

/// Case 1 of the table: a store already holding a complete build, and the
/// slot already a link into it, is left exactly as it is.
#[test]
fn a_slot_already_linked_into_the_store_has_nothing_to_migrate() {
    let dir = scratch("linked");
    let env = env_in(&dir);
    launchable(&env.store_root, "2.738.0.1397");
    store::point_current_at(&env.slot, &env.store_root.join("2.738.0.1397")).unwrap();
    let mut config = ShellConfig::default();
    let report = run_with(&mut config, &env);
    assert_eq!(report, Report::default());
    assert_eq!(store::list_in(&env.store_root).len(), 1);
}

/// The store left in the cache moves to the data directory, and the slot
/// link that pointed into it is re-pointed rather than left dangling.
#[test]
fn a_cache_store_moves_and_the_slot_link_is_repaired() {
    let dir = scratch("moves");
    let env = env_in(&dir);
    launchable(&env.cache_store, "2.738.0.1397");
    launchable(&env.cache_store, "2.736.0.1408");
    store::point_current_at(&env.slot, &env.cache_store.join("2.738.0.1397")).unwrap();

    let report = run_with(&mut ShellConfig::default(), &env);
    assert_eq!(report.moved, ["2.736.0.1408", "2.738.0.1397"]);
    assert_eq!(store::list_in(&env.store_root).len(), 2);
    assert!(store::list_in(&env.store_root).iter().all(|e| e.launchable()), "records survive the move");
    assert!(!env.cache_store.exists());
    assert_eq!(
        store::current_in(&env.store_root, &env.slot).as_deref(),
        Some("2.738.0.1397"),
        "no dangling link into the cache"
    );
    assert!(env.slot.join("libroblox.so").is_file());
}

/// The entries the old layout left carry no record of who signed them: the
/// first launch checks them. The slot must still be repaired by then, or
/// it dangles into the cache until something else notices.
#[test]
fn the_slot_is_repaired_even_while_the_moved_entries_are_unchecked() {
    let dir = scratch("unchecked");
    let env = env_in(&dir);
    launchable(&env.cache_store, "2.738.0.1397");
    std::fs::remove_file(env.cache_store.join("2.738.0.1397/.signer")).unwrap();
    store::point_current_at(&env.slot, &env.cache_store.join("2.738.0.1397")).unwrap();

    run_with(&mut ShellConfig::default(), &env);
    assert!(!store::list_in(&env.store_root)[0].launchable(), "unchecked until it launches");
    assert_eq!(store::current_in(&env.store_root, &env.slot).as_deref(), Some("2.738.0.1397"));
    assert!(env.slot.join("libroblox.so").is_file());
}

/// An archive that does not verify is not filed, nothing of Sober's is
/// written, and the failure is said. The conditions stay, so it is tried
/// again next launch.
#[test]
fn an_unsigned_sober_build_is_refused_and_sober_is_untouched() {
    let dir = scratch("sober-unsigned");
    let mut env = env_in(&dir);
    let sober = dir.join("home/.var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client");
    std::fs::create_dir_all(&sober).unwrap();
    unsigned_apk(&sober.join("base.apk"), "2.738.0.1397");
    let before = std::fs::read(sober.join("base.apk")).unwrap();
    env.sober_apk = Some(sober.join("base.apk"));

    // Sober alone is not a reason to file anything: the first-run screen
    // offers it. What the old launch was *running* is, and that always
    // left a real directory in the slot.
    let alone = run_with(&mut ShellConfig::default(), &env);
    assert_eq!(alone, Report::default(), "no slot, so nothing silent");
    assert!(store::list_in(&env.store_root).is_empty());

    std::fs::create_dir_all(&env.slot).unwrap();
    std::fs::write(env.slot.join("libroblox.so"), b"an engine extracted from sober's apk").unwrap();
    let report = run_with(&mut ShellConfig::default(), &env);
    assert!(report.filed.is_empty());
    assert_eq!(report.failures.len(), 1, "{report:?}");
    assert!(store::list_in(&env.store_root).is_empty());
    assert_eq!(std::fs::read(sober.join("base.apk")).unwrap(), before);
    assert_eq!(std::fs::read_dir(&sober).unwrap().count(), 1, "nothing was added beside it");
    // And again next launch: still nothing filed, still said.
    assert_eq!(run_with(&mut ShellConfig::default(), &env).failures.len(), 1);
}

/// A Settings APK that cannot be imported stays saved, and nothing is
/// pinned to a build that was never filed.
#[test]
fn a_settings_apk_that_cannot_be_imported_stays_set_and_pins_nothing() {
    let dir = scratch("chosen-fails");
    let mut env = env_in(&dir);
    let profile = dir.join("data/cordial/profiles/default");
    std::fs::create_dir_all(&profile).unwrap();
    env.profiles = vec![profile.clone()];
    let chosen = dir.join("Downloads/roblox.apk");
    std::fs::create_dir_all(chosen.parent().unwrap()).unwrap();
    unsigned_apk(&chosen, "2.730.0.790");
    let mut config = ShellConfig::default();
    config.roblox.apk = Some(chosen.clone());

    let report = run_with(&mut config, &env);
    assert_eq!(report.failures.len(), 1, "{report:?}");
    assert_eq!(config.roblox.apk, Some(chosen));
    assert!(!report.config_changed());
    assert_eq!(cordial_shell::profile::pinned_version(&profile), None);
}

/// Settings-APK-pins-every-profile, at the step that does the pinning: a
/// profile with a pin keeps it, every other profile gets the file's build.
#[test]
fn every_profile_without_a_pin_is_pinned_to_the_imported_file() {
    let dir = scratch("pins");
    let mk = |n: &str| {
        let p = dir.join(n);
        std::fs::create_dir_all(&p).unwrap();
        p
    };
    let (a, b, c) = (mk("alpha"), mk("beta"), mk("gamma"));
    cordial_shell::profile::set_pinned_version(&b, Some("2.700.0.1")).unwrap();

    let mut failures = Vec::new();
    let pinned = pin_unpinned(&[a.clone(), b.clone(), c.clone()], "2.730.0.790", &mut failures);
    assert_eq!(pinned, ["alpha", "gamma"]);
    assert_eq!(cordial_shell::profile::pinned_version(&a).as_deref(), Some("2.730.0.790"));
    assert_eq!(cordial_shell::profile::pinned_version(&b).as_deref(), Some("2.700.0.1"), "an existing pin is kept");
    assert_eq!(cordial_shell::profile::pinned_version(&c).as_deref(), Some("2.730.0.790"));
    assert!(pin_unpinned(&[a, b, c], "2.730.0.790", &mut failures).is_empty(), "idempotent");
    assert!(failures.is_empty(), "{failures:?}");
    // A file where the profile's folder should be.
    let broken = dir.join("broken");
    std::fs::write(&broken, "").unwrap();
    assert!(pin_unpinned(&[broken], "2.730.0.790", &mut failures).is_empty());
    assert_eq!(failures.len(), 1);
}

#[test]
fn the_slot_is_read_for_what_it_is_and_what_it_was_extracted_from() {
    let dir = scratch("slot");
    let store_root = dir.join("builds");
    let slot = dir.join("lib/x86_64");
    assert_eq!(slot_state(&slot, &store_root), Slot::Absent);

    std::fs::create_dir_all(&slot).unwrap();
    std::fs::write(slot.join("libroblox.so"), b"e").unwrap();
    assert_eq!(slot_state(&slot, &store_root), Slot::Directory);

    // A stamp naming an archive with a space in its path, which exists.
    let apk = dir.join("with space/base.apk");
    std::fs::create_dir_all(apk.parent().unwrap()).unwrap();
    std::fs::write(&apk, b"apk").unwrap();
    cordial_update::cache::write_stamp(&slot, &apk).unwrap();
    assert_eq!(slot_archive(&slot), Some(apk.clone()));
    std::fs::remove_file(&apk).unwrap();
    assert_eq!(slot_archive(&slot), None, "an archive that is gone is not a source");

    std::fs::remove_dir_all(&slot).unwrap();
    launchable(&store_root, "2.738.0.1397");
    store::point_current_at(&slot, &store_root.join("2.738.0.1397")).unwrap();
    assert_eq!(slot_state(&slot, &store_root), Slot::LinkIntoStore);
    std::fs::remove_dir_all(store_root.join("2.738.0.1397")).unwrap();
    assert_eq!(slot_state(&slot, &store_root), Slot::Absent, "dangling");
}

/// What the 0.24.1 Flatpak leaves a Sober user: an engine-only entry in the
/// cache store, a slot link into it and Sober's archives. The next launch
/// must complete the entry from them, not file nothing and refuse to
/// launch.
#[test]
fn an_engine_only_entry_the_old_flatpak_kept_from_sober_is_completed_from_sober() {
    let dir = scratch("engine-only");
    let mut env = env_in(&dir);
    let sober = dir.join("home/.var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client");
    std::fs::create_dir_all(&sober).unwrap();
    unsigned_apk(&sober.join("base.apk"), "2.737.0.1584");
    std::fs::copy(sober.join("base.apk"), sober.join("split_config.x86_64.apk")).unwrap();
    env.sober_apk = Some(sober.join("base.apk"));
    // The fixture archive is unsigned and the filing checks the
    // certificate, so it is refused; that it was *tried* is the claim,
    // because before this the plan had nothing to try.
    let entry = env.cache_store.join("2.737.0.1584");
    std::fs::create_dir_all(&entry).unwrap();
    std::fs::write(entry.join("libroblox.so"), b"engine").unwrap();
    cordial_update::cache::write_stamp(&entry, &sober.join("base.apk")).unwrap();
    store::point_current_at(&env.slot, &entry).unwrap();

    let report = run_with(&mut ShellConfig::default(), &env);
    assert_eq!(report.moved, ["2.737.0.1584"]);
    // The plan reached for Sober's archive instead of doing nothing; the
    // refusal is the unsigned fixture's.
    assert_eq!(report.failures.len(), 1, "{report:?}");
    assert!(report.failures[0].contains("base.apk"), "{report:?}");
    assert_eq!(std::fs::read_dir(&sober).unwrap().count(), 2, "nothing was added beside Sober's files");
}

#[test]
fn only_complete_entries_have_no_orphan_and_the_stamp_beats_sober() {
    let dir = scratch("orphan");
    let root = dir.join("builds");
    launchable(&root, "2.738.0.1397");
    let sober = dir.join("sober/base.apk");
    std::fs::create_dir_all(sober.parent().unwrap()).unwrap();
    std::fs::write(&sober, b"sober").unwrap();
    assert_eq!(orphan_archive(&store::list_in(&root), Some(&sober)), None, "nothing is missing its archives");

    let bare = root.join("2.737.0.1584");
    std::fs::create_dir_all(&bare).unwrap();
    std::fs::write(bare.join("libroblox.so"), b"engine").unwrap();
    // No stamp: Sober's directory, because an entry is missing its archives.
    assert_eq!(orphan_archive(&store::list_in(&root), Some(&sober)), Some(sober.clone()));
    assert_eq!(orphan_archive(&store::list_in(&root), None), None);
    // A stamp naming a file that exists is preferred to Sober.
    let chosen = dir.join("chosen/base.apk");
    std::fs::create_dir_all(chosen.parent().unwrap()).unwrap();
    std::fs::write(&chosen, b"apk").unwrap();
    cordial_update::cache::write_stamp(&bare, &chosen).unwrap();
    assert_eq!(orphan_archive(&store::list_in(&root), Some(&sober)), Some(chosen));
}

#[test]
fn only_a_sober_filing_asks_whether_to_fetch_the_newest() {
    let sober = Report { filed: vec![("2.738.0.1397".into(), Source::Sober)], ..Default::default() };
    let file = Report { filed: vec![("2.738.0.1397".into(), Source::File)], ..Default::default() };
    assert!(sober.offer_newest());
    assert!(!file.offer_newest());
    assert!(!Report::default().offer_newest());
}
