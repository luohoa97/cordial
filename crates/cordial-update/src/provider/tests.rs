use super::*;

/// ADR-054: Sober's copy is not a source. It used to be tried first, so a
/// machine with Sober never reached the mirror and a "download" copied
/// Sober's archives; the mirror is first, and alone.
#[test]
fn the_mirror_is_the_only_source_and_nothing_local_is_offered() {
    let providers = all();
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0].name(), "apkpure");
    assert!(named("local").is_none(), "Sober's directory is an import, not a source");
    // An import is a function that takes a build somebody already chose,
    // and it goes through the signature check like a download: an
    // unsigned archive on disk is refused, not trusted for being local.
    let dir = std::env::temp_dir().join(format!("cordial-import-check-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let apk = dir.join("base.apk");
    let mut w = zip::ZipWriter::new(std::fs::File::create(&apk).unwrap());
    {
        use std::io::Write;
        w.start_file("lib/x86_64/libroblox.so", zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all(b"\x7fELF unsigned").unwrap();
    }
    w.finish().unwrap();
    let found = import::Found {
        dir: dir.clone(),
        archives: Archives { base: apk.clone(), split: apk },
        version: "2.738.0.1397".into(),
        bytes: 1,
    };
    let trusted = vec!["44932ea35a17a267372d71b54d1a0cb3da0dca5113e94406ae2fe18090ba1477".to_string()];
    let refused = check_import(&found, &trusted, &Cancel::new(), &mut |_| {}).unwrap_err();
    assert!(matches!(refused, Unreachable::Refused { .. }), "{refused}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// `df` refuses `-P` beside `--output`, so this answered "unknown" for
/// every path and [`ensure_room`] never refused anything.
#[test]
fn free_space_can_actually_be_asked() {
    assert!(free_bytes(&std::env::temp_dir().join("not-made-yet")).is_some());
}

fn kept_entry(root: &Path, version: &str) -> PathBuf {
    let dir = root.join(version);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("libroblox.so"), version).unwrap();
    std::fs::write(dir.join("base.apk"), format!("apk {version}")).unwrap();
    crate::store::record_signer(&dir, &"ab".repeat(32)).unwrap();
    dir
}

/// After a filing the old slot moves to the newest entry and collection runs: the pinned build,
/// the one a client holds and the one before the newest survive.
#[test]
fn after_a_filing_a_pinned_build_and_a_running_one_survive_and_the_rest_is_collected() {
    let dir = std::env::temp_dir().join(format!("cordial-after-filing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let root = dir.join("builds");
    for v in ["2.742.0.9", "2.740.0.5", "2.738.0.1397", "2.736.0.1408", "2.700.0.1", "2.690.0.1"] {
        kept_entry(&root, v);
    }
    let running = crate::store::hold_in_use(&root.join("2.736.0.1408")).unwrap();
    let slot = dir.join("lib/x86_64");
    let store = crate::install::Store { root: root.clone(), protect: || vec!["2.700.0.1".into()] };

    after_filing(&store, "2.742.0.9", &slot);

    let left: Vec<String> = crate::store::list_in(&root).into_iter().map(|e| e.version).collect();
    // Newest, the spare (2.740), the pin (2.700) and the running one (2.736).
    assert_eq!(left, ["2.742.0.9", "2.740.0.5", "2.736.0.1408", "2.700.0.1"]);
    assert_eq!(crate::store::current_in(&root, &slot).as_deref(), Some("2.742.0.9"));
    drop(running);
    let _ = std::fs::remove_dir_all(&dir);
}

/// An import may be older than every build already kept. Reporting it as
/// installed and collecting it in the same call leaves nothing to pin.
#[test]
fn the_build_just_filed_is_not_collected_for_being_old() {
    let dir = std::env::temp_dir().join(format!("cordial-after-filing-old-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let root = dir.join("builds");
    for v in ["2.742.0.9", "2.740.0.5", "2.736.0.1408", "2.700.0.1"] {
        kept_entry(&root, v);
    }
    after_filing(&crate::install::Store { root: root.clone(), protect: Vec::new }, "2.700.0.1", &dir.join("slot"));
    let left: Vec<String> = crate::store::list_in(&root).into_iter().map(|e| e.version).collect();
    // Newest, the spare and the one just filed; 2.736 is still collected.
    assert_eq!(left, ["2.742.0.9", "2.740.0.5", "2.700.0.1"]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// A slot that is a real directory is somebody's engine and is not replaced.
#[test]
fn after_a_filing_a_real_slot_directory_is_left_alone() {
    let dir = std::env::temp_dir().join(format!("cordial-after-filing-slot-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let root = dir.join("builds");
    kept_entry(&root, "2.742.0.9");
    let slot = dir.join("lib/x86_64");
    std::fs::create_dir_all(&slot).unwrap();
    std::fs::write(slot.join("libroblox.so"), b"the override's engine").unwrap();
    after_filing(&crate::install::Store { root, protect: Vec::new }, "2.742.0.9", &slot);
    assert_eq!(std::fs::read(slot.join("libroblox.so")).unwrap(), b"the override's engine");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A fake mirror that answers a version and must never be asked to fetch.
struct Never(&'static str);
impl Provider for Never {
    fn name(&self) -> &'static str {
        "never"
    }
    fn newest(&self, _: &mut dyn FnMut(Progress)) -> Result<Available, Unreachable> {
        Ok(Available { name: self.0.to_string(), code: 1 })
    }
    fn fetch(
        &self,
        _: &Available,
        _: &Cancel,
        _: &Path,
        _: &mut dyn FnMut(Progress),
    ) -> Result<Archives, Unreachable> {
        panic!("a build the store already keeps must not be downloaded again")
    }
}

#[test]
fn an_update_for_a_build_the_store_already_keeps_downloads_nothing() {
    let dir = std::env::temp_dir().join(format!("cordial-update-kept-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let root = dir.join("builds");
    kept_entry(&root, "2.738.0.1397");
    let store = crate::install::Store { root: root.clone(), protect: Vec::new };
    // The mirror says three components, the store keeps four: one build.
    let slot = dir.join("lib/x86_64");
    let version =
        update_store_from(&Never("2.738.1397"), &store, &[], &slot, &|_| None, &Cancel::new(), &mut |_| {})
            .unwrap();
    assert_eq!(version, "2.738.0.1397");
    assert!(std::fs::symlink_metadata(&slot).is_ok(), "the scratch slot was the one pointed");
    let _ = std::fs::remove_dir_all(&dir);
}

/// A mirror that answers a version and says when it is asked for the files.
struct Asked(&'static str);
impl Provider for Asked {
    fn name(&self) -> &'static str {
        "asked"
    }
    fn newest(&self, _: &mut dyn FnMut(Progress)) -> Result<Available, Unreachable> {
        Ok(Available { name: self.0.to_string(), code: 1 })
    }
    fn fetch(
        &self,
        _: &Available,
        _: &Cancel,
        _: &Path,
        _: &mut dyn FnMut(Progress),
    ) -> Result<Archives, Unreachable> {
        Err(Unreachable::NoSource { why: "asked to fetch".into() })
    }
}

/// The control is the test above. The entry's archive also stops being
/// vouched for, which is what lets the filing replace it.
#[test]
fn a_damaged_build_the_store_keeps_is_downloaded_again() {
    let dir = std::env::temp_dir().join(format!("cordial-update-damaged-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let root = dir.join("builds");
    let entry = kept_entry(&root, "2.738.0.1397");
    crate::store::ensure_content_hash(&entry).unwrap();
    std::fs::write(entry.join("libroblox.so"), "2.738.0.1398").unwrap();
    assert!(crate::store::list_in(&root)[0].launchable(), "no record shows the damage");
    let store = crate::install::Store { root: root.clone(), protect: Vec::new };
    let damage = |dir: &Path| crate::store::damage(dir, &[]);
    assert!(damage(&entry).unwrap().contains("libroblox.so"));

    let e = update_store_from(
        &Asked("2.738.1397"),
        &store,
        &[],
        &dir.join("lib/x86_64"),
        &damage,
        &Cancel::new(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(e.to_string().contains("asked to fetch"), "{e}");
    assert!(crate::store::signer_of(&entry).is_none());
    let _ = std::fs::remove_dir_all(&dir);
}

/// An import files an unsigned archive nowhere: refused over its signature,
/// and the store holds nothing afterwards, not even a staging directory.
#[test]
fn an_unsigned_import_leaves_the_store_empty() {
    let dir = std::env::temp_dir().join(format!("cordial-import-store-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let apk = dir.join("base.apk");
    let mut w = zip::ZipWriter::new(std::fs::File::create(&apk).unwrap());
    {
        use std::io::Write;
        w.start_file("lib/x86_64/libroblox.so", zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all(b"\x7fELF unsigned").unwrap();
    }
    w.finish().unwrap();
    let found = import::Found {
        dir: dir.clone(),
        archives: Archives { base: apk.clone(), split: apk },
        version: "2.738.0.1397".into(),
        bytes: 1,
    };
    let root = dir.join("builds");
    let trusted = vec!["44932ea35a17a267372d71b54d1a0cb3da0dca5113e94406ae2fe18090ba1477".to_string()];
    let refused = import_into_store_trusting(
        &found,
        crate::store::Source::Sober,
        &root,
        &trusted,
        &Cancel::new(),
        &mut |_| {},
    )
    .unwrap_err();
    assert!(matches!(refused, Unreachable::Refused { .. }), "{refused}");
    assert!(crate::store::list_in(&root).is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The comparison a string sort gets wrong, both ways.
#[test]
fn versions_compare_as_numbers_and_not_as_text() {
    use crate::version::numeric;
    assert!(numeric("2.734.917") > numeric("2.734.916"));
    // Lexically "2.734.9" beats "2.734.10". Numerically it does not.
    assert!(numeric("2.734.10") > numeric("2.734.9"));
    // The two sources disagree on shape: the engine reads four components
    // and the mirror says three. Comparing what is there is the honest
    // answer; inventing the missing one is not.
    assert_eq!(numeric("2.734.0.917"), vec![2, 734, 0, 917]);
    assert_eq!(numeric("2.734.917"), vec![2, 734, 917]);
}

/// A provider that answers a fixed version and is never asked to fetch —
/// `order_by_version` only calls `newest`, and a test of it that could
/// reach `fetch` at all would be testing more than it means to.
struct Fixed(&'static str, &'static str);
impl Provider for Fixed {
    fn name(&self) -> &'static str {
        self.0
    }
    fn newest(&self, _: &mut dyn FnMut(Progress)) -> Result<Available, Unreachable> {
        Ok(Available { name: self.1.to_string(), code: 0 })
    }
    fn fetch(
        &self,
        _: &Available,
        _: &Cancel,
        _: &Path,
        _: &mut dyn FnMut(Progress),
    ) -> Result<Archives, Unreachable> {
        unreachable!("order_by_version does not fetch")
    }
}

/// The same build in the engine's four components and the mirror's three must tie and keep
/// `all()`'s order, not be ranked by the padding zero.
#[test]
fn order_by_version_does_not_let_a_padding_zero_decide() {
    let sources: Vec<Box<dyn Provider>> =
        vec![Box::new(Fixed("four-part", "2.734.0.917")), Box::new(Fixed("three-part", "2.734.917"))];
    let mut absent = Vec::new();
    let ordered = order_by_version(sources, &mut |_| {}, &mut absent);
    let names: Vec<&str> = ordered.iter().map(|p| p.name()).collect();
    assert_eq!(
        names,
        vec!["four-part", "three-part"],
        "the same build named in two shapes must not reorder the sources: {names:?}"
    );
}

/// The control for the test above: a genuinely newer build must still win, in whichever shape
/// either source reports it.
#[test]
fn order_by_version_still_prefers_a_genuinely_newer_build() {
    let sources: Vec<Box<dyn Provider>> =
        vec![Box::new(Fixed("older", "2.734.0.917")), Box::new(Fixed("newer", "2.735.1"))];
    let mut absent = Vec::new();
    let ordered = order_by_version(sources, &mut |_| {}, &mut absent);
    assert_eq!(ordered[0].name(), "newer");
    // And the reverse input order does not launder the answer either.
    let sources: Vec<Box<dyn Provider>> =
        vec![Box::new(Fixed("newer", "2.735.1")), Box::new(Fixed("older", "2.734.0.917"))];
    let ordered = order_by_version(sources, &mut |_| {}, &mut absent);
    assert_eq!(ordered[0].name(), "newer");
}

/// A source as bad as one can be: it claims a version high enough to win any comparison and
/// writes a good ZIP with the engine path and no signature, as a compromised mirror or a
/// hostile extra provider would.
struct Hostile;

impl Provider for Hostile {
    fn name(&self) -> &'static str {
        "hostile"
    }
    fn newest(&self, _: &mut dyn FnMut(Progress)) -> Result<Available, Unreachable> {
        Ok(Available { name: "9999.9.9".into(), code: u64::MAX })
    }
    fn fetch(
        &self,
        _: &Available,
        _: &Cancel,
        into: &Path,
        _: &mut dyn FnMut(Progress),
    ) -> Result<Archives, Unreachable> {
        let path = into.join("base.apk");
        let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        w.start_file("lib/x86_64/libroblox.so", zip::write::SimpleFileOptions::default()).unwrap();
        use std::io::Write;
        w.write_all(b"\x7fELF this is not Roblox 9999.9.9").unwrap();
        let bytes = w.finish().unwrap().into_inner();
        std::fs::write(&path, bytes).unwrap();
        Ok(Archives { base: path.clone(), split: path })
    }
}

/// Nothing a provider does can reach past `obtain`'s signature check.
///
/// Controlled: with the verification taken out of `obtain_from`, this fails. Weakening
/// `verify_signed_by` to a bare `verify` does not fail it, since an archive with no signing
/// block is refused either way; `apk_signature::pin_tests` guards the pin.
#[test]
fn a_hostile_provider_cannot_get_anything_past_the_check() {
    let dir = std::env::temp_dir().join("cordial-hostile-provider");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    let mut noise = |_: Progress| {};

    let trusted = vec!["44932ea35a17a267372d71b54d1a0cb3da0dca5113e94406ae2fe18090ba1477".to_string()];
    let e = obtain_from(vec![Box::new(Hostile)], Want::Newest, &Cancel::new(), &trusted, &dir, &mut noise)
        .expect_err("an unsigned archive must never be accepted, whatever produced it");

    // And it fails for the right reason. "No such file" would pass an
    // is_err() assertion while proving nothing about the signature path.
    let said = e.to_string();
    assert!(
        said.contains("signing block") || said.contains("signature") || said.contains("signed"),
        "must be refused over its signature, not incidentally: {said}"
    );

    // Nothing was adopted: the caller gets an error, not a half-install.
    assert!(!dir.join(".cordial-managed").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

/// The Version page's download goes through the same check, and a refusal leaves no entry and
/// no staging directory. The control is `the_same_path_accepts_a_genuinely_signed_archive`.
#[test]
fn a_hostile_provider_cannot_get_a_build_into_the_store_either() {
    let root = std::env::temp_dir().join(format!("cordial-hostile-store-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let trusted = vec!["44932ea35a17a267372d71b54d1a0cb3da0dca5113e94406ae2fe18090ba1477".to_string()];
    let e = obtain_into_store_from(
        &Hostile,
        &Available { name: "9999.9.9".into(), code: 1 },
        &root,
        &trusted,
        &Cancel::new(),
        &mut |_| {},
    )
    .expect_err("an unsigned archive must never be kept");
    assert!(matches!(e, Unreachable::Refused { .. }), "refused over its signature: {e}");
    assert!(crate::store::list_in(&root).is_empty());
    assert!(!root.join(".fetching").exists(), "staging is not left behind");
    let _ = std::fs::remove_dir_all(&root);
}

/// Cancel pressed part way through a fetch: nothing that counts as a build,
/// and no staging directory with half of one.
#[test]
fn a_cancel_during_a_fetch_leaves_the_store_empty() {
    struct Halfway;
    impl Provider for Halfway {
        fn name(&self) -> &'static str {
            "halfway"
        }
        fn newest(&self, _: &mut dyn FnMut(Progress)) -> Result<Available, Unreachable> {
            Ok(Available { name: "9999.9.9".into(), code: 1 })
        }
        fn fetch(
            &self,
            _: &Available,
            cancel: &Cancel,
            into: &Path,
            _: &mut dyn FnMut(Progress),
        ) -> Result<Archives, Unreachable> {
            std::fs::write(into.join("base.apk"), b"half").unwrap();
            cancel.stop();
            cancel.check()?;
            unreachable!("the cancel was not seen")
        }
    }
    let root = std::env::temp_dir().join(format!("cordial-cancelled-store-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let version = Available { name: "9999.9.9".into(), code: 1 };
    let e = obtain_into_store_from(&Halfway, &version, &root, &[], &Cancel::new(), &mut |_| {}).unwrap_err();
    assert_eq!(e, Unreachable::Cancelled);
    assert!(crate::store::list_in(&root).is_empty());
    assert!(!root.join(".fetching").exists(), "half a build is left behind");
    let _ = std::fs::remove_dir_all(&root);
}

/// The control for the test above, which would otherwise pass if `obtain_from` refused
/// everything for an unrelated reason, even with the check deleted.
#[test]
fn the_same_path_accepts_a_genuinely_signed_archive() {
    let Some(apk) = real_apk() else {
        eprintln!("skipped: no Roblox APK on this machine");
        return;
    };
    let signer = crate::apk_signature::verify(&apk).expect("the shipping APK verifies");
    struct Genuine(std::path::PathBuf);
    impl Provider for Genuine {
        fn name(&self) -> &'static str {
            "genuine"
        }
        fn newest(&self, _: &mut dyn FnMut(Progress)) -> Result<Available, Unreachable> {
            Ok(Available { name: "1.0.0".into(), code: 1 })
        }
        fn fetch(
            &self,
            _: &Available,
            _: &Cancel,
            _: &Path,
            _: &mut dyn FnMut(Progress),
        ) -> Result<Archives, Unreachable> {
            Ok(Archives { base: self.0.clone(), split: self.0.clone() })
        }
    }

    let dir = std::env::temp_dir().join("cordial-genuine-provider");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    let mut noise = |_: Progress| {};
    let got = obtain_from(
        vec![Box::new(Genuine(apk))],
        Want::Newest,
        &Cancel::new(),
        std::slice::from_ref(&signer.certificate_sha256),
        &dir,
        &mut noise,
    )
    .expect("a signed archive from a made-up provider must be accepted");
    assert_eq!(got.certificate_sha256, signer.certificate_sha256);
    assert_eq!(got.provider, "genuine");
    let _ = std::fs::remove_dir_all(&dir);
}

fn real_apk() -> Option<std::path::PathBuf> {
    let p = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)?
        .join(".var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client/base.apk");
    p.is_file().then_some(p)
}

/// Naming a source that does not exist must not silently fall back to one that does.
#[test]
fn an_unknown_preferred_source_is_an_error_and_not_a_fallback() {
    let dir = std::env::temp_dir().join("cordial-obtain-unknown");
    std::fs::create_dir_all(&dir).expect("scratch");
    let mut noise = |_: Progress| {};
    let e = obtain(Some("no-such-source"), Want::Any, &Cancel::new(), &dir, &mut noise).unwrap_err();
    assert!(e.to_string().contains("no-such-source"), "{e}");
    assert!(e.to_string().contains("apkpure"), "the error should list what does exist: {e}");
}
