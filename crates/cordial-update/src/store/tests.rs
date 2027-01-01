use super::*;

#[test]
fn removing_refuses_the_newest_build_and_a_pinned_one_and_takes_the_rest() {
    let scratch = Scratch::new("remove");
    let root = scratch.path().join(BUILDS);
    for v in ["1.0", "2.0", "3.0"] {
        launchable(&root, v);
    }
    let pins = vec!["2.0".to_string()];

    assert!(remove_in(&root, "3.0", &pins).is_err(), "the newest build, which Latest launches");
    assert!(remove_in(&root, "2.0", &pins).is_err(), "a pinned build");
    assert!(remove_in(&root, "../lib", &pins).is_err(), "not a version");
    let gone = remove_in(&root, "0.9", &pins).unwrap_err();
    assert!(gone.contains("not here"), "{gone}");
    remove_in(&root, "1.0", &pins).unwrap();
    let left: Vec<String> = list_in(&root).into_iter().map(|e| e.version).collect();
    assert_eq!(left, ["3.0", "2.0"]);
}

/// An entry a launch may run: engine, its own archive, and a signer.
fn launchable(root: &Path, version: &str) -> PathBuf {
    let dir = root.join(version);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(crate::engine::LIBRARY), version).unwrap();
    std::fs::write(dir.join(crate::install::BASE_APK), format!("apk {version}")).unwrap();
    record_signer(&dir, &"ab".repeat(32)).unwrap();
    dir
}

/// A scratch directory that deletes itself, so these tests need no
/// dependency the workspace does not already have.
struct Scratch(PathBuf);
impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("cordial-store-test-{}-{}", tag, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Scratch(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn build(root: &Path, version: &str) -> PathBuf {
    let dir = root.join(version);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(crate::engine::LIBRARY), b"not really an engine").unwrap();
    dir
}

#[test]
fn a_version_is_only_ever_digits_and_dots() {
    assert!(is_valid_version("2.738.0.1393"));
    assert!(is_valid_version("2"));
    assert!(!is_valid_version(""));
    assert!(!is_valid_version(".."));
    assert!(!is_valid_version("../../etc"));
    assert!(!is_valid_version("2.738/0"));
    assert!(!is_valid_version("2.738.0."));
    assert!(!is_valid_version(".2.738"));
    assert!(!is_valid_version("2.738.0-beta"));
    assert!(!is_valid_version(&"1".repeat(33)));
}

/// The one this exists for. Sorted as strings, `2.99` beats `2.738`, and a
/// store that believes that offers the wrong build as newest and prunes the
/// right one.
#[test]
fn versions_compare_numerically_rather_than_as_text() {
    assert_eq!(compare("2.738.0.1393", "2.99.0.1"), Ordering::Greater);
    assert!("2.738.0.1393" < "2.99.0.1", "the string ordering this corrects");
    assert_eq!(compare("2.738.0.1393", "2.738.0.1393"), Ordering::Equal);
    assert_eq!(compare("2.738", "2.738.0"), Ordering::Equal);
    assert_eq!(compare("2.734.0.917", "2.738.0.1393"), Ordering::Less);
}

#[test]
fn the_store_lists_newest_first_and_skips_what_is_not_a_build() {
    let scratch = Scratch::new("list");
    let root = scratch.path();
    build(root, "2.734.0.917");
    build(root, "2.738.0.1393");
    build(root, "2.99.0.1");
    // A directory with no engine in it: what a killed install leaves.
    std::fs::create_dir_all(root.join("2.740.0.1")).unwrap();
    // And something that is not a version at all.
    std::fs::create_dir_all(root.join("scratch")).unwrap();

    let listed: Vec<String> = list_in(root).into_iter().map(|e| e.version).collect();
    assert_eq!(listed, vec!["2.738.0.1393", "2.734.0.917", "2.99.0.1"]);
}

#[test]
fn the_current_link_names_the_entry_it_points_at() {
    let scratch = Scratch::new("link");
    let root = scratch.path().join("builds");
    let live = scratch.path().join("lib/x86_64");
    std::fs::create_dir_all(&root).unwrap();
    let entry = build(&root, "2.738.0.1393");

    point_current_at(&live, &entry).unwrap();
    assert_eq!(current_in(&root, &live).as_deref(), Some("2.738.0.1393"));
    assert!(live.join(crate::engine::LIBRARY).is_file(), "reads through the link");

    // And it re-points rather than refusing, which is what an update does.
    let newer = build(&root, "2.740.0.5");
    point_current_at(&live, &newer).unwrap();
    assert_eq!(current_in(&root, &live).as_deref(), Some("2.740.0.5"));
}

/// The engine somebody may be running is not deleted to make room for a
/// link.
#[test]
fn a_real_directory_is_never_replaced_by_a_link_behind_your_back() {
    let scratch = Scratch::new("refuse");
    let root = scratch.path().join("builds");
    std::fs::create_dir_all(&root).unwrap();
    let live = scratch.path().join("lib/x86_64");
    std::fs::create_dir_all(&live).unwrap();
    std::fs::write(live.join(crate::engine::LIBRARY), b"the only engine there is").unwrap();
    let entry = build(&root, "2.738.0.1393");

    let refused = point_current_at(&live, &entry).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::AlreadyExists);
    assert!(live.join(crate::engine::LIBRARY).is_file(), "and it is still there");
}

/// A pinned build does not use up the spare, and an old unreferenced one does not stay for
/// ever: `gc_in` keeps the newest, the pin and one spare, and removes the rest.
#[test]
fn gc_keeps_the_newest_the_pin_and_one_spare_on_disk() {
    let scratch = Scratch::new("gc-disk");
    let root = scratch.path();
    for v in ["2.730.0.1", "2.734.0.917", "2.738.0.1393", "2.740.0.5", "2.742.0.9"] {
        build(root, v);
    }
    let removed = gc_in(root, &["2.730.0.1".to_string()], SPARE);
    assert_eq!(removed, vec!["2.738.0.1393", "2.734.0.917"]);

    let left: Vec<String> = list_in(root).into_iter().map(|e| e.version).collect();
    assert_eq!(left, vec!["2.742.0.9", "2.740.0.5", "2.730.0.1"]);
    assert!(gc_in(root, &["2.730.0.1".to_string()], SPARE).is_empty(), "idempotent on disk too");
}

#[test]
fn gc_removes_working_folders_only_once_nobody_can_be_using_them() {
    let scratch = Scratch::new("gc-abandoned");
    let root = scratch.path();
    build(root, "2.742.0.9");
    let day = std::time::Duration::from_secs(24 * 60 * 60);
    let names = [".filing.41", ".moving.42.2.1.0", ".pulling.43", ".filing.44", ".filing.45", ".fetching"];
    for name in names {
        std::fs::create_dir_all(root.join(name)).unwrap();
        let engine = root.join(name).join("engine");
        std::fs::write(&engine, "half").unwrap();
        // The folder of 45 is old and the file in it is still being written.
        let folder_age = if name == ".filing.44" { day / 2 } else { day * 2 };
        let file_age = if name == ".filing.45" { day / 2 } else { folder_age };
        for (path, age) in [(engine, file_age), (root.join(name), folder_age)] {
            std::fs::File::open(path).unwrap().set_modified(std::time::SystemTime::now() - age).unwrap();
        }
    }
    gc_in(root, &[], SPARE);
    let left: Vec<&str> = names.into_iter().filter(|n| root.join(n).exists()).collect();
    let kept = [".filing.44", ".filing.45", ".fetching"];
    assert_eq!(left, kept, "two may still be filling, the last is the next download's");
    assert_eq!(list_in(root).len(), 1);
}

#[test]
fn an_entry_says_whether_anything_has_ever_loaded_it() {
    let scratch = Scratch::new("loaded");
    let root = scratch.path();
    let dir = build(root, "2.738.0.1393");
    assert_eq!(list_in(root)[0].loaded_by, None, "fetched and never launched");

    record_loaded_by(&dir, "0.14.0").unwrap();
    assert_eq!(list_in(root)[0].loaded_by.as_deref(), Some("0.14.0"));
}

/// The bug this ordering exists for: with `live` a link into an entry, a
/// write to `live/libroblox.so` lands *inside* the build being kept.
#[test]
fn detaching_leaves_the_entry_alone_and_the_slot_writable() {
    let scratch = Scratch::new("detach");
    let root = scratch.path().join("builds");
    let live = scratch.path().join("lib/x86_64");
    std::fs::create_dir_all(&root).unwrap();
    let entry = build(&root, "2.738.0.1393");
    std::fs::write(entry.join(crate::engine::LIBRARY), b"the build being kept").unwrap();
    point_current_at(&live, &entry).unwrap();

    detach(&live).unwrap();
    assert!(live.is_dir() && !live.is_symlink());
    assert!(!live.join(crate::engine::LIBRARY).exists(), "an empty slot to extract into");

    // Writing the next build into the slot does not reach the old entry.
    std::fs::write(live.join(crate::engine::LIBRARY), b"the next build").unwrap();
    assert_eq!(std::fs::read(entry.join(crate::engine::LIBRARY)).unwrap(), b"the build being kept");
}

#[test]
fn a_content_hash_round_trips_through_its_file() {
    let scratch = Scratch::new("hash-roundtrip");
    let dir = build(scratch.path(), "2.738.0.1393");
    assert_eq!(content_hash(&dir), None, "nothing recorded yet");

    let hash = Sha256Hash::of(b"an engine's bytes, in this test");
    record_content_hash(&dir, &hash).unwrap();
    assert_eq!(content_hash(&dir), Some(hash));
}

/// Recorded once: the second call must return the same value even though the file has changed,
/// so that an ordinary launch never rehashes 100+ MB of engine.
#[test]
fn ensure_content_hash_computes_once_and_trusts_what_it_recorded() {
    let scratch = Scratch::new("hash-ensure");
    let dir = build(scratch.path(), "2.738.0.1393");
    std::fs::write(dir.join(crate::engine::LIBRARY), b"the real engine bytes").unwrap();

    let first = ensure_content_hash(&dir).expect("a library is there to hash");
    assert_eq!(first, Sha256Hash::of(b"the real engine bytes"));

    // The file changes underneath -- corruption, or a bug elsewhere -- but
    // nothing here re-reads it, because a hash was already recorded.
    std::fs::write(dir.join(crate::engine::LIBRARY), b"different bytes entirely").unwrap();
    let second = ensure_content_hash(&dir).unwrap();
    assert_eq!(second, first, "the stale recorded hash, not a fresh one");
}

#[test]
fn find_by_content_hash_locates_the_matching_entry() {
    let scratch = Scratch::new("hash-find");
    let root = scratch.path();
    let a = build(root, "2.734.0.917");
    let b = build(root, "2.738.0.1393");
    std::fs::write(a.join(crate::engine::LIBRARY), b"engine A").unwrap();
    std::fs::write(b.join(crate::engine::LIBRARY), b"engine B").unwrap();
    ensure_content_hash(&a);
    let hash_b = ensure_content_hash(&b).unwrap();

    let found = find_by_content_hash(root, &hash_b).expect("engine B is in the store");
    assert_eq!(found.version, "2.738.0.1393");
    assert!(find_by_content_hash(root, &Sha256Hash::of(b"nothing kept this")).is_none());
}

/// Holding the store lock from outside and timing how long a mutator waits is the only way to
/// see that writes are serialised, not merely that nothing was corrupted this run.
#[test]
fn concurrent_mutations_serialize_on_the_store_lock() {
    let scratch = Scratch::new("concurrent");
    let root = scratch.path().join("builds");
    std::fs::create_dir_all(&root).unwrap();
    build(&root, "1.0");

    let held = lock(&root).unwrap();
    let waited_root = root.clone();
    let start = std::time::Instant::now();
    let handle = std::thread::spawn(move || {
        // Must block until the lock taken above is released below.
        gc_in(&waited_root, &[], 5);
        start.elapsed()
    });
    std::thread::sleep(std::time::Duration::from_millis(200));
    drop(held);
    let elapsed = handle.join().unwrap();
    assert!(elapsed >= std::time::Duration::from_millis(180), "gc_in ran concurrently: {elapsed:?}");
}

// ---- planning ----

fn fake(version: &str, complete: bool, signed: bool) -> Entry {
    Entry {
        version: version.into(),
        dir: PathBuf::from("/nonexistent").join(version),
        loaded_by: None,
        bytes: 0,
        complete,
        content_hash: None,
        signer: signed.then(|| "ab".repeat(32)),
        provenance: None,
        version_code: None,
        known_broken: false,
    }
}

fn names(v: &[Entry]) -> Vec<&str> {
    v.iter().map(|e| e.version.as_str()).collect()
}

/// Sorted as text `2.99` beats `2.738`, and Latest would pick the wrong
/// build in whatever order the directory listing happened to come back.
#[test]
fn latest_is_the_numerically_newest_whatever_order_it_is_given() {
    let all = [fake("2.99.0.1", true, true), fake("2.738.0.1397", true, true), fake("2.734.0.917", true, true)];
    assert_eq!(latest(&all).unwrap().version, "2.738.0.1397");
    let reversed: Vec<Entry> = all.iter().rev().cloned().collect();
    assert_eq!(latest(&reversed).unwrap().version, "2.738.0.1397");
    assert_eq!(names(&all), ["2.99.0.1", "2.738.0.1397", "2.734.0.917"]);
}

#[test]
fn latest_ignores_what_cannot_be_launched() {
    let all = [fake("2.740.0.5", true, false), fake("2.739.0.1", false, true), fake("2.738.0.1397", true, true)];
    assert_eq!(resolve(Choice::Latest, &all), Resolved::Entry("2.738.0.1397".into()));
}

#[test]
fn latest_of_an_empty_store_is_the_first_run_state_and_of_an_unusable_one_a_refusal() {
    assert_eq!(resolve(Choice::Latest, &[]), Resolved::Refused(Refusal::Empty));
    let unusable = [fake("2.740.0.5", true, false), fake("2.739.0.1", false, true)];
    let Resolved::Refused(Refusal::NothingUsable { incomplete, unsigned }) = resolve(Choice::Latest, &unusable) else {
        panic!("expected a refusal naming what is unusable");
    };
    assert_eq!(incomplete, ["2.739.0.1"]);
    assert_eq!(unsigned, ["2.740.0.5"]);
    // The sentence names both builds, because a user has to be able to
    // tell which one is the problem.
    let said = Refusal::NothingUsable { incomplete, unsigned }.to_string();
    assert!(said.contains("2.740.0.5") && said.contains("2.739.0.1"), "{said}");
}

/// A pin is never turned into Latest: that would run the build the user
/// pinned away from, silently.
#[test]
fn a_pin_refuses_when_its_entry_is_missing_incomplete_or_unsigned() {
    let all = [fake("2.738.0.1397", true, true), fake("2.734.0.917", false, true), fake("2.730.0.1", true, false)];
    assert_eq!(resolve(Choice::Pinned("2.738.0.1397"), &all), Resolved::Entry("2.738.0.1397".into()));
    assert_eq!(resolve(Choice::Pinned("2.700.0.1"), &all), Resolved::Refused(Refusal::Missing("2.700.0.1".into())));
    assert_eq!(
        resolve(Choice::Pinned("2.734.0.917"), &all),
        Resolved::Refused(Refusal::Incomplete("2.734.0.917".into()))
    );
    assert_eq!(resolve(Choice::Pinned("2.730.0.1"), &all), Resolved::Refused(Refusal::Unsigned("2.730.0.1".into())));
    for refusal in [
        Refusal::Missing("2.700.0.1".into()),
        Refusal::Incomplete("2.734.0.917".into()),
        Refusal::Unsigned("2.730.0.1".into()),
    ] {
        assert!(refusal.to_string().contains("pinned to Roblox"), "{refusal}");
    }
}

fn store_of(versions: &[&str]) -> Vec<Entry> {
    versions.iter().map(|v| fake(v, true, true)).collect()
}

#[test]
fn gc_keeps_the_newest_the_pinned_the_in_use_and_the_spare() {
    let all = store_of(&["2.742.0.9", "2.740.0.5", "2.738.0.1397", "2.734.0.917", "2.730.0.1", "2.700.0.1"]);
    // Newest, one spare (2.740), a pin (2.700) and one in use (2.734).
    let doomed = gc_plan(&all, &["2.700.0.1".into()], &["2.734.0.917".into()], 1);
    assert_eq!(doomed, ["2.738.0.1397", "2.730.0.1"]);
    // Spare zero is the literal "newest only".
    assert_eq!(gc_plan(&all, &[], &[], 0), ["2.740.0.5", "2.738.0.1397", "2.734.0.917", "2.730.0.1", "2.700.0.1"]);
}

/// Counted against the bound, two pinned old builds would push the one before the newest out.
#[test]
fn pinned_builds_do_not_count_against_the_spare() {
    let all = store_of(&["2.742.0.9", "2.740.0.5", "2.738.0.1397", "2.700.0.1", "2.690.0.1"]);
    let doomed = gc_plan(&all, &["2.700.0.1".into(), "2.690.0.1".into()], &[], 1);
    assert_eq!(doomed, ["2.738.0.1397"], "2.740 stays as the spare although two older builds are pinned");
}

#[test]
fn gc_never_returns_a_name_that_is_not_a_version_and_is_idempotent() {
    let mut all = store_of(&["2.742.0.9", "2.740.0.5", "2.738.0.1397"]);
    all.push(fake("../../etc", true, true));
    all.push(fake("scratch", true, true));
    let doomed = gc_plan(&all, &[], &[], 0);
    assert!(doomed.iter().all(|v| is_valid_version(v)), "{doomed:?}");
    assert_eq!(doomed, ["2.740.0.5", "2.738.0.1397"]);
    let remaining: Vec<Entry> = all.into_iter().filter(|e| !doomed.contains(&e.version)).collect();
    assert!(gc_plan(&remaining, &[], &[], 0).is_empty(), "applying the plan and asking again changes nothing");
    assert!(gc_plan(&[], &[], &[], 1).is_empty());
}

#[test]
fn gc_keeps_the_newest_launchable_build_behind_newer_ones_that_cannot_launch() {
    let all = [
        fake("2.740.0.5", true, false),
        fake("2.739.0.1", false, true),
        fake("2.738.0.1397", true, true),
        fake("2.734.0.917", true, true),
    ];
    assert_eq!(gc_plan(&all, &[], &[], SPARE), ["2.734.0.917"]);
}

#[test]
fn gc_with_one_build_removes_nothing() {
    assert!(gc_plan(&store_of(&["2.742.0.9"]), &[], &[], 0).is_empty());
}

/// A launchable build, as it is after a launch got it through `dlopen`.
fn loaded(version: &str, known_broken: bool) -> Entry {
    Entry { loaded_by: Some("0.37.8".into()), known_broken, ..fake(version, true, true) }
}

#[test]
fn latest_stays_on_the_last_build_that_loaded_when_the_newest_is_known_broken() {
    let version = |e: Option<&Entry>| e.map(|e| e.version.clone());
    let (broken, good) = (loaded("2.740.0.5", true), loaded("2.738.0.1397", false));
    let never_loaded = fake("2.739.0.1", true, true);
    let all = [broken.clone(), never_loaded.clone(), good.clone()];
    assert_eq!(version(latest(&all)).as_deref(), Some("2.738.0.1397"));
    assert_eq!(version(held_back(&all)).as_deref(), Some("2.740.0.5"));
    // A pin is the user's own choice.
    assert_eq!(resolve(Choice::Pinned("2.740.0.5"), &all), Resolved::Entry("2.740.0.5".into()));

    // With nothing that is known to load, or with every build listed, the newest runs as before.
    for all in
        [vec![broken.clone()], vec![broken.clone(), never_loaded], vec![broken.clone(), loaded("2.738.0.1", true)]]
    {
        assert_eq!(version(latest(&all)).as_deref(), Some("2.740.0.5"));
        assert_eq!(held_back(&all), None);
    }
    // A newer build that is not listed ends it.
    let all = [fake("2.741.0.1", true, true), broken, good];
    assert_eq!(version(latest(&all)).as_deref(), Some("2.741.0.1"));
    assert_eq!(held_back(&all), None);
}

#[test]
fn gc_keeps_the_last_build_that_loaded_and_a_list_never_costs_one() {
    let all = |broken: [bool; 4]| {
        let [a, b, c, d] = broken;
        [
            Entry { known_broken: a, ..fake("2.742.0.9", true, true) },
            Entry { known_broken: b, ..fake("2.740.0.5", true, true) },
            loaded("2.738.0.1397", c),
            loaded("2.734.0.917", d),
        ]
    };
    let without = gc_plan(&all([false; 4]), &[], &[], SPARE);
    assert_eq!(without, ["2.734.0.917"]);
    assert!(gc_plan(&all([true, true, true, false]), &[], &[], SPARE).is_empty(), "the one Latest stays on");
    for bits in 0..16 {
        let broken = [1, 2, 4, 8].map(|bit| bits & bit != 0);
        let doomed = gc_plan(&all(broken), &[], &[], SPARE);
        assert!(doomed.iter().all(|v| without.contains(v)), "{broken:?} removes {doomed:?}");
    }
}

fn legacy() -> Legacy {
    Legacy {
        store_has_complete_entry: false,
        slot: Slot::Absent,
        slot_archive: None,
        orphan_archive: None,
        managed_apk: None,
        sober_apk: None,
        settings_apk: None,
    }
}

#[test]
fn a_slot_linked_into_the_store_or_a_store_with_a_build_has_nothing_to_migrate() {
    let sober =
        PathBuf::from("/home/u/.var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client/base.apk");
    assert!(migration_plan(&Legacy { slot: Slot::LinkIntoStore, ..legacy() }).is_empty());
    assert!(migration_plan(&Legacy { store_has_complete_entry: true, sober_apk: Some(sober), ..legacy() }).is_empty());
}

#[test]
fn an_unkeyed_slot_is_filed_from_the_archive_its_stamp_names() {
    let sober =
        PathBuf::from("/home/u/.var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client/base.apk");
    let plan = migration_plan(&Legacy { slot: Slot::Directory, slot_archive: Some(sober.clone()), ..legacy() });
    assert_eq!(plan, [Step::File { apk: sober, source: Source::Sober }]);

    let managed = PathBuf::from("/home/u/.cache/cordial/build/x86_64/base.apk");
    let plan = migration_plan(&Legacy {
        slot: Slot::Directory,
        slot_archive: None,
        managed_apk: Some(managed.clone()),
        ..legacy()
    });
    assert_eq!(plan, [Step::File { apk: managed, source: Source::Legacy }]);
}

/// A real slot directory naming nothing else means the old launch ran Sober's.
#[test]
fn a_slot_with_no_archive_of_its_own_falls_back_to_sober() {
    let sober =
        PathBuf::from("/home/u/.var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client/base.apk");
    let plan = migration_plan(&Legacy { slot: Slot::Directory, sober_apk: Some(sober.clone()), ..legacy() });
    assert_eq!(plan, [Step::File { apk: sober, source: Source::Sober }]);
}

/// **The case the ADR is most careful about.** Sober installed, Cordial
/// never run (or its cache wiped): no slot, so nothing is filed silently and
/// the first-run screen offers the download and the copy.
#[test]
fn sober_alone_is_never_imported_without_being_asked() {
    let sober =
        PathBuf::from("/home/u/.var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client/base.apk");
    assert!(migration_plan(&Legacy { sober_apk: Some(sober.clone()), ..legacy() }).is_empty());
    assert!(migration_plan(&Legacy { slot: Slot::LinkIntoStore, sober_apk: Some(sober), ..legacy() }).is_empty());
    assert!(migration_plan(&legacy()).is_empty());
}

/// The 0.24.1 Flatpak's shape: an engine-only entry and a dangling slot. Without the orphan
/// archive every launch is refused and nothing is filed.
#[test]
fn an_entry_kept_without_its_archives_is_completed_from_the_archive_it_names() {
    let sober =
        PathBuf::from("/home/u/.var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client/base.apk");
    let plan = migration_plan(&Legacy { orphan_archive: Some(sober.clone()), ..legacy() });
    assert_eq!(plan, [Step::File { apk: sober, source: Source::Sober }]);
    // Not a Sober path: filed as the old layout's own, like a managed build.
    let kept = PathBuf::from("/home/u/Downloads/roblox/base.apk");
    let plan = migration_plan(&Legacy { orphan_archive: Some(kept.clone()), ..legacy() });
    assert_eq!(plan, [Step::File { apk: kept, source: Source::Legacy }]);
    // A store that already has a complete build has nothing to complete.
    assert!(migration_plan(&Legacy {
        store_has_complete_entry: true,
        orphan_archive: Some(PathBuf::from("/x/base.apk")),
        ..legacy()
    })
    .is_empty());
}

#[test]
fn a_settings_apk_is_imported_even_when_the_store_has_builds() {
    let chosen = PathBuf::from("/home/u/Downloads/roblox.apk");
    let plan = migration_plan(&Legacy {
        store_has_complete_entry: true,
        settings_apk: Some(chosen.clone()),
        sober_apk: Some(PathBuf::from("/x/sober/packages/x86_64/com.roblox.client/base.apk")),
        ..legacy()
    });
    assert_eq!(plan, [Step::ImportChosen { apk: chosen }]);
}

#[test]
fn provenance_and_signer_round_trip_and_a_replaced_archive_unsigns_the_entry() {
    let scratch = Scratch::new("records");
    let dir = build(scratch.path(), "2.738.0.1393");
    std::fs::write(dir.join(crate::install::BASE_APK), b"the archive").unwrap();
    assert_eq!(signer_of(&dir), None);
    record_signer(&dir, "ABCD").unwrap();
    assert_eq!(signer_of(&dir).as_deref(), Some("abcd"));
    // The record names the bytes, not the place: moving the entry keeps it.
    let moved = scratch.path().join("moved");
    std::fs::rename(&dir, &moved).unwrap();
    assert_eq!(signer_of(&moved).as_deref(), Some("abcd"));
    // A replaced archive is a different archive.
    std::fs::write(moved.join(crate::install::BASE_APK), b"a different archive entirely").unwrap();
    assert_eq!(signer_of(&moved), None);
    // The slot's record format (three fields on line two) vouches for nothing.
    std::fs::write(moved.join(SIGNER), "abcd\n27 1700000000 /somewhere/base.apk\n").unwrap();
    assert_eq!(signer_of(&moved), None);

    assert_eq!(provenance_of(&moved), None);
    record_source(&moved, Source::Sober).unwrap();
    let first = provenance_of(&moved).unwrap();
    assert_eq!(first.source, Source::Sober);
    assert!(first.at.unwrap() > 1_700_000_000);
    record_source(&moved, Source::Mirror).unwrap();
    assert_eq!(provenance_of(&moved).unwrap().source, Source::Sober, "the first filing is the record");
}

#[test]
fn a_source_is_told_by_where_the_archive_sits() {
    let sober = Path::new("/home/u/.var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client/base.apk");
    assert_eq!(Source::for_path(sober), Source::Sober);
    assert_eq!(Source::for_path(Path::new("/home/u/.local/share/sober/packages/x86_64/c/base.apk")), Source::Sober);
    assert_eq!(Source::for_path(Path::new("/home/u/Downloads/roblox.apk")), Source::File);
    for s in [Source::Mirror, Source::Sober, Source::File, Source::Legacy] {
        assert_eq!(Source::parse(s.as_str()), Some(s));
    }
}

#[test]
fn gc_skips_a_build_a_client_holds_and_takes_it_once_the_client_is_gone() {
    let scratch = Scratch::new("gc-in-use");
    let root = scratch.path();
    for v in ["2.742.0.9", "2.738.0.1", "2.734.0.1"] {
        build(root, v);
    }
    let running = hold_in_use(&root.join("2.734.0.1")).unwrap();
    // Spare zero: 2.738 and 2.734 are both candidates; only the idle one goes.
    assert_eq!(gc_in(root, &[], 0), ["2.738.0.1"]);
    assert!(root.join("2.734.0.1").is_dir(), "held by a client");
    assert!(is_in_use(&root.join("2.734.0.1")));

    drop(running);
    assert_eq!(gc_in(root, &[], 0), ["2.734.0.1"]);
    assert_eq!(list_in(root).len(), 1, "the newest is never removed");
}

#[test]
fn two_clients_may_share_a_build_and_removal_refuses_it_by_name() {
    let scratch = Scratch::new("in-use-shared");
    let root = scratch.path().join("builds");
    let dir = launchable(&root, "2.738.0.1");
    launchable(&root, "2.742.0.9");
    let a = hold_in_use(&dir).unwrap();
    let b = hold_in_use(&dir).expect("a second client on the same build is fine");
    let refused = remove_in(&root, "2.738.0.1", &[]).unwrap_err();
    assert!(refused.contains("running"), "{refused}");
    drop((a, b));
    remove_in(&root, "2.738.0.1", &[]).unwrap();
}

/// `try_clone` shares the open file description, which is what a fork does.
#[test]
fn a_dropped_lock_is_free_even_while_a_copy_of_its_descriptor_is_open() {
    let scratch = Scratch::new("in-use-dup");
    let dir = build(scratch.path(), "2.738.0.1");
    let held = hold_in_use(&dir).unwrap();
    let _copy = held.0.try_clone().unwrap();
    drop(held);
    assert!(!is_in_use(&dir));
}

#[test]
fn a_build_that_is_being_removed_cannot_be_started() {
    let scratch = Scratch::new("in-use-removing");
    let dir = build(scratch.path(), "2.738.0.1");
    let claim = claim_unused(&dir).expect("nothing holds it");
    let refused = hold_in_use(&dir).unwrap_err();
    assert_eq!(refused.kind(), io::ErrorKind::WouldBlock);
    drop(claim);
    hold_in_use(&dir).unwrap();
}

#[test]
fn two_entries_have_two_asset_trees_and_removing_one_takes_its_own() {
    let scratch = Scratch::new("assets");
    let root = scratch.path();
    let a = build(root, "2.738.0.1");
    let b = build(root, "2.734.0.1");
    assert_ne!(assets_dir(&a), assets_dir(&b));
    assert_eq!(assets_dir(&a), a.join("assets"));
    std::fs::create_dir_all(assets_dir(&b).join("content")).unwrap();
    std::fs::write(assets_dir(&b).join("content/x"), b"x").unwrap();
    assert_eq!(gc_in(root, &[], 0), ["2.734.0.1"]);
    assert!(!b.exists(), "its assets went with it");
    assert!(a.is_dir());
}

/// What the runtime does with `--lib-dir`: a store entry gets its own tree,
/// through the slot's link as well as directly, and anything else has none.
#[test]
fn the_assets_root_follows_the_entry_and_a_foreign_lib_dir_has_none() {
    let scratch = Scratch::new("assets-root");
    let root = scratch.path().join("builds");
    let a = build(&root, "2.738.0.1");
    let b = build(&root, "2.734.0.1");
    let live = scratch.path().join("lib/x86_64");
    point_current_at(&live, &a).unwrap();

    let of = |p: &Path| entry_at_in(&root, p).map(|e| assets_dir(&e));
    let (ra, rb) = (of(&a).unwrap(), of(&b).unwrap());
    assert_ne!(ra, rb, "two versions, two trees");
    assert_eq!(of(&live), Some(ra), "through the slot's link it is the same entry's tree");

    let foreign = scratch.path().join("somewhere/lib");
    std::fs::create_dir_all(&foreign).unwrap();
    assert_eq!(of(&foreign), None, "a hand-typed --lib-dir keeps the shared tree");
    assert_eq!(of(&root.join("missing")), None);
}

#[test]
fn a_move_takes_its_own_hidden_files_away_and_nobody_elses() {
    let scratch = Scratch::new("relocate-hidden");
    for (case, extra, stays) in [("own", ".filing.12", false), ("other", ".notes", true)] {
        let (from, to) = (scratch.path().join(case), scratch.path().join(format!("{case}-to")));
        launchable(&from, "2.738.0.1397");
        std::fs::write(from.join(LOCK), b"").unwrap();
        std::fs::write(from.join(extra), b"").unwrap();
        relocate(&from, &to).unwrap();
        assert_eq!(from.join(extra).exists(), stays, "{extra}");
    }
}

#[test]
fn the_store_is_data_and_the_old_one_moves_in_whole_once() {
    let scratch = Scratch::new("relocate");
    let (from, to) = (scratch.path().join("cache/builds"), scratch.path().join("data/builds"));
    let a = launchable(&from, "2.738.0.1397");
    std::fs::write(a.join("marker"), b"travels with it").unwrap();
    launchable(&from, "2.736.0.1408");
    // The Quest store rides along as one directory, and a stray stays put.
    let quest = from.join("arm64-v8a/2.740.0.927");
    std::fs::create_dir_all(&quest).unwrap();
    std::fs::write(quest.join(crate::engine::LIBRARY), b"q").unwrap();
    std::fs::create_dir_all(from.join("not-a-version")).unwrap();
    std::fs::write(from.join(".store.lock"), b"").unwrap();

    let moved = relocate(&from, &to).unwrap();
    assert_eq!(moved, ["2.736.0.1408", "2.738.0.1397", "arm64-v8a"]);
    assert_eq!(std::fs::read(to.join("2.738.0.1397/marker")).unwrap(), b"travels with it");
    assert!(to.join("arm64-v8a/2.740.0.927").join(crate::engine::LIBRARY).is_file());
    assert!(from.join("not-a-version").is_dir(), "what is not an entry is left alone");
    assert!(!from.join("2.738.0.1397").exists());
    // A moved entry is still signed: the record names the bytes, not the place.
    assert!(list_in(&to).iter().all(|e| e.signer.is_some() && e.launchable()));

    // Once: a second run finds nothing to move and nothing to disturb.
    assert!(relocate(&from, &to).unwrap().is_empty());
    // And a name already at the destination is not overwritten.
    launchable(&from, "2.738.0.1397");
    std::fs::write(from.join("2.738.0.1397/marker"), b"the other one").unwrap();
    assert!(relocate(&from, &to).unwrap().is_empty());
    assert_eq!(std::fs::read(to.join("2.738.0.1397/marker")).unwrap(), b"travels with it");
    assert!(from.join("2.738.0.1397").is_dir());
}

#[test]
fn an_absent_cache_store_moves_nothing_and_creates_nothing() {
    let scratch = Scratch::new("relocate-none");
    let to = scratch.path().join("data/builds");
    assert!(relocate(&scratch.path().join("nope"), &to).unwrap().is_empty());
    assert!(!to.exists());
}

#[test]
fn dates_are_the_utc_day_of_the_filing() {
    assert_eq!(format_date(0), "1 Jan 1970");
    assert_eq!(format_date(1_759_579_200), "4 Oct 2025");
    assert_eq!(format_date(1_791_081_816), "4 Oct 2026");
    assert_eq!(format_date(951_782_400), "29 Feb 2000");
    let p = Provenance { source: Source::Sober, at: Some(1_791_081_816) };
    assert_eq!(p.label(), "Imported from Sober on 4 Oct 2026");
    assert_eq!(Provenance { source: Source::Mirror, at: None }.label(), "Downloaded");
    assert!(Provenance { source: Source::Legacy, at: Some(0) }.label().contains("earlier Cordial"));
}

#[test]
fn an_entry_that_fails_verification_stays_unrecorded_and_is_not_launchable() {
    let scratch = Scratch::new("verify");
    let root = scratch.path().join("builds");
    let dir = build(&root, "2.738.0.1393");
    std::fs::write(dir.join(crate::install::BASE_APK), b"not an apk at all").unwrap();
    let trusted = vec!["44932ea35a17a267372d71b54d1a0cb3da0dca5113e94406ae2fe18090ba1477".to_string()];
    let checked = ensure_verified(&root, &trusted);
    assert_eq!(checked.len(), 1);
    assert!(checked[0].1.is_err(), "{:?}", checked[0]);
    assert!(!list_in(&root)[0].launchable());
    // Nothing to check about an entry that is already recorded, or has no archive.
    launchable(&root, "2.740.0.1");
    build(&root, "2.730.0.1");
    assert_eq!(ensure_verified(&root, &trusted).len(), 1, "the failing one is retried; the rest are not");
}
