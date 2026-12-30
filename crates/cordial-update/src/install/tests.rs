use super::*;
use crate::{engine_bytes, scratch};
use std::io::Write;

/// A zip holding whatever entries are named. Not an APK and not a Roblox
/// byte: the entry path is what this code acts on, and the contents are
/// whatever this test wrote.
fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, body) in entries {
        w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all(body).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn filing() -> store::Filing {
    store::Filing { source: store::Source::Mirror, signer: "ab".repeat(32), version_code: Some(7) }
}

/// A `Cancel` nobody has stopped, for tests that are not about stopping.
fn no_cancel() -> crate::provider::Cancel {
    crate::provider::Cancel::new()
}

/// An engine that scans as `version` and differs from `engine_bytes`
/// by a salt: the same version, other bytes.
fn engine_with(version: &str, salt: &[u8]) -> Vec<u8> {
    let mut v = engine_bytes(version);
    v.extend_from_slice(salt);
    v
}

fn stage(root: &Path, name: &str, engine: &[u8], extra: &[u8]) -> PathBuf {
    let staging = root.join(crate::store::FETCHING);
    std::fs::create_dir_all(&staging).unwrap();
    let path = staging.join(name);
    std::fs::write(&path, zip_of(&[("assets/x.json", extra), (apk::LIBRARY_IN_APK, engine)])).unwrap();
    path
}

/// A build filed beside the one already kept: it comes out whole, the one
/// kept is byte for byte as it was, and no gathering directory is left.
#[test]
fn filing_a_build_keeps_it_beside_the_one_in_use_and_touches_nothing_else() {
    let dir = scratch("file-into-store");
    let root = dir.join("builds");
    let staging = root.join(crate::store::FETCHING);
    std::fs::create_dir_all(&staging).unwrap();
    let in_use = root.join("2.738.0.1397");
    std::fs::create_dir_all(&in_use).unwrap();
    std::fs::write(in_use.join(engine::LIBRARY), b"the build in use").unwrap();

    let base = staging.join("candidate-0.apk");
    let engine = engine_bytes("2.730.0.790");
    std::fs::write(&base, zip_of(&[("assets/x.json", b"{}" as &[u8]), (apk::LIBRARY_IN_APK, engine.as_slice())]))
        .unwrap();

    let version = file_into_store(&[(BASE_APK, base.clone())], &root, &filing(), &no_cancel()).expect("filed");
    assert_eq!(version, "2.730.0.790");
    let entries = store::list_in(&root);
    let names: Vec<&str> = entries.iter().map(|e| e.version.as_str()).collect();
    assert_eq!(names, ["2.738.0.1397", "2.730.0.790"]);
    assert!(entries[1].complete, "kept with its APK, so it can be chosen");
    assert_eq!(std::fs::read(in_use.join(engine::LIBRARY)).unwrap(), b"the build in use");
    assert!(!base.exists(), "moved out of staging rather than copied");
    let stray =
        std::fs::read_dir(&root).unwrap().flatten().any(|e| e.file_name().to_string_lossy().starts_with(".filing"));
    assert!(!stray, "the gathering directory is not left behind");
}

/// Every filing route writes the proof; this is the mirror's.
#[test]
fn a_filed_entry_proves_who_signed_it_and_how_it_arrived() {
    let dir = scratch("file-records");
    let root = dir.join("builds");
    let base = stage(&root, "a.apk", &engine_bytes("2.730.0.790"), b"{}");
    file_into_store(&[(BASE_APK, base)], &root, &filing(), &no_cancel()).unwrap();
    let entry = &store::list_in(&root)[0];
    assert_eq!(entry.signer.as_deref(), Some("ab".repeat(32).as_str()));
    assert_eq!(entry.provenance.map(|p| p.source), Some(store::Source::Mirror));
    assert_eq!(entry.version_code, Some(7));
    assert!(entry.launchable());
    assert!(entry.content_hash.is_some());
}

/// The control is the next test: the same engine in another container is
/// fine, so this refusal is about the bytes and not about the version.
#[test]
fn a_second_engine_under_one_version_is_refused_by_name_and_the_first_is_kept() {
    let dir = scratch("file-conflict");
    let root = dir.join("builds");
    let first = stage(&root, "a.apk", &engine_bytes("2.730.0.790"), b"{}");
    file_into_store(&[(BASE_APK, first)], &root, &filing(), &no_cancel()).unwrap();
    let before = store::list_in(&root)[0].content_hash;

    let other = stage(&root, "b.apk", &engine_with("2.730.0.790", b"tampered"), b"{}");
    let refused = file_into_store(&[(BASE_APK, other)], &root, &filing(), &no_cancel()).unwrap_err();
    assert!(matches!(&refused, Failed::Conflict { version } if version == "2.730.0.790"), "{refused:?}");
    assert!(refused.to_string().contains("2.730.0.790"));
    let after = store::list_in(&root);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].content_hash, before, "the kept engine is untouched");
}

#[test]
fn the_same_engine_in_another_container_is_the_same_entry() {
    let dir = scratch("file-same");
    let root = dir.join("builds");
    let engine = engine_bytes("2.730.0.790");
    let first = stage(&root, "a.apk", &engine, b"{}");
    file_into_store(&[(BASE_APK, first)], &root, &filing(), &no_cancel()).unwrap();
    let signer = store::list_in(&root)[0].signer.clone();

    // A monolithic archive from another distributor: other bytes outside
    // the engine, the identical engine inside.
    let second = stage(&root, "b.apk", &engine, b"{\"another\": \"container\"}");
    let mut other = filing();
    other.signer = "cd".repeat(32);
    assert_eq!(file_into_store(&[(BASE_APK, second)], &root, &other, &no_cancel()).unwrap(), "2.730.0.790");
    let entries = store::list_in(&root);
    assert_eq!(entries.len(), 1, "linked, not duplicated");
    assert_eq!(entries[0].signer, signer, "an entry that holds its own archive is not re-vouched for");
}

/// The recorded hash still names the build, so only reading the file tells
/// a damaged engine from a good one.
#[test]
fn a_damaged_engine_is_replaced_by_the_same_build_downloaded_again() {
    let dir = scratch("file-repair-engine");
    let root = dir.join("builds");
    let good = engine_bytes("2.730.0.790");
    let first = stage(&root, "a.apk", &good, b"{}");
    file_into_store(&[(BASE_APK, first)], &root, &filing(), &no_cancel()).unwrap();
    let library = root.join("2.730.0.790").join(engine::LIBRARY);
    std::fs::write(&library, &good[..good.len() / 2]).unwrap();

    let again = stage(&root, "b.apk", &good, b"{}");
    assert_eq!(file_into_store(&[(BASE_APK, again)], &root, &filing(), &no_cancel()).unwrap(), "2.730.0.790");
    assert_eq!(std::fs::read(&library).unwrap(), good);
}

/// The launcher refuses such an entry and says to download Roblox again,
/// which used to keep the damaged archive because one was there.
#[test]
fn an_archive_nothing_vouches_for_is_replaced_by_the_one_just_checked() {
    let dir = scratch("file-repair-archive");
    let root = dir.join("builds");
    let good = engine_bytes("2.730.0.790");
    let first = stage(&root, "a.apk", &good, b"{}");
    file_into_store(&[(BASE_APK, first)], &root, &filing(), &no_cancel()).unwrap();
    let entry = root.join("2.730.0.790");
    std::fs::write(entry.join(BASE_APK), b"cut short").unwrap();
    std::fs::write(entry.join(SPLIT_APK), b"from another download").unwrap();
    assert!(!store::list_in(&root)[0].launchable(), "the damage is seen");

    let again = stage(&root, "b.apk", &good, b"{}");
    let sound = std::fs::read(&again).unwrap();
    file_into_store(&[(BASE_APK, again)], &root, &filing(), &no_cancel()).unwrap();
    assert!(store::list_in(&root)[0].launchable());
    assert_eq!(std::fs::read(entry.join(BASE_APK)).unwrap(), sound);
    assert!(!entry.join(SPLIT_APK).exists(), "a half of another download is not kept beside it");
}

/// The mistake this module exists to make impossible. `base.apk` alone
/// downloads perfectly, verifies perfectly, and has no engine in it.
#[test]
fn filing_only_base_apk_is_refused_and_the_refusal_names_the_split() {
    let dir = scratch("halfway");
    let root = dir.join("builds");
    let base = stage_without_engine(&root);
    let e = file_into_store(&[(BASE_APK, base)], &root, &filing(), &no_cancel()).unwrap_err();
    assert!(matches!(e, Failed::NoEngine { .. }), "{e}");
    assert!(e.to_string().contains(SPLIT_APK), "{e}");
    assert!(store::list_in(&root).is_empty());
}

fn stage_without_engine(root: &Path) -> PathBuf {
    let staging = root.join(crate::store::FETCHING);
    std::fs::create_dir_all(&staging).unwrap();
    let path = staging.join("base.apk");
    std::fs::write(&path, zip_of(&[("assets/content/fonts/x.json", b"{}")])).unwrap();
    path
}

/// A split build files both halves, the engine out of the split.
#[test]
fn a_split_build_files_both_halves_and_reads_the_engine_out_of_the_split() {
    let dir = scratch("split");
    let root = dir.join("builds");
    let staging = root.join(crate::store::FETCHING);
    std::fs::create_dir_all(&staging).unwrap();
    let base = staging.join("base.apk");
    let split = staging.join("split.apk");
    std::fs::write(&base, zip_of(&[("assets/content/fonts/x.json", b"{}")])).unwrap();
    std::fs::write(&split, zip_of(&[(apk::LIBRARY_IN_APK, &engine_bytes("2.734.0.917"))])).unwrap();

    let version = file_into_store(&[(BASE_APK, base), (SPLIT_APK, split)], &root, &filing(), &no_cancel()).unwrap();
    assert_eq!(version, "2.734.0.917");
    let entry = root.join("2.734.0.917");
    assert!(entry.join(BASE_APK).is_file());
    assert!(entry.join(SPLIT_APK).is_file());
    assert!(entry.join(engine::LIBRARY).is_file());
}

#[test]
fn an_archive_that_breaks_adr_014_is_refused_before_anything_is_filed() {
    let dir = scratch("hostile");
    let root = dir.join("builds");
    let staging = root.join(crate::store::FETCHING);
    std::fs::create_dir_all(&staging).unwrap();
    let hostile = staging.join("base.apk");
    std::fs::write(&hostile, zip_of(&[("../../.bashrc", b"pwned")])).unwrap();
    let e = file_into_store(&[(BASE_APK, hostile)], &root, &filing(), &no_cancel()).unwrap_err();
    assert!(matches!(e, Failed::Archive(apk::Refusal::ParentTraversal(_))), "{e}");
    assert!(store::list_in(&root).is_empty(), "nothing reached the store");
}

/// A cancel asked for before any work starts is honoured before anything
/// is touched, and the source is left where it was.
#[test]
fn a_cancel_already_asked_for_is_honoured_before_anything_is_touched() {
    let dir = scratch("cancelled");
    let root = dir.join("builds");
    let elsewhere = dir.join("someone-elses");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let external = elsewhere.join("base.apk");
    std::fs::write(&external, zip_of(&[(apk::LIBRARY_IN_APK, &engine_bytes("2.734.0.917"))])).unwrap();

    let cancel = crate::provider::Cancel::new();
    cancel.stop();
    let err = file_into_store(&[(BASE_APK, external.clone())], &root, &filing(), &cancel)
        .expect_err("a cancel asked for up front must be honoured, not raced past");
    assert!(matches!(err, Failed::Cancelled), "{err:?}");
    assert!(!root.exists(), "nothing was created for a cancel this early");
    assert!(external.is_file(), "the source is untouched");
}

/// **A source outside the store is copied and left alone.** The import's
/// archives are Sober's or the user's; filing one must not take the file
/// out from under whoever else is using it.
#[test]
fn filing_a_build_from_elsewhere_copies_it_and_leaves_the_original() {
    let dir = scratch("elsewhere");
    let root = dir.join("builds");
    let elsewhere = dir.join("sober/packages");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let theirs = elsewhere.join("base.apk");
    std::fs::write(&theirs, zip_of(&[(apk::LIBRARY_IN_APK, &engine_bytes("2.734.0.917"))])).unwrap();
    let before = std::fs::read(&theirs).unwrap();

    file_into_store(&[(BASE_APK, theirs.clone())], &root, &filing(), &no_cancel()).unwrap();
    assert_eq!(std::fs::read(&theirs).unwrap(), before, "bytes unchanged");
    assert!(theirs.is_file(), "not moved");
    assert_eq!(std::fs::read(root.join("2.734.0.917").join(BASE_APK)).unwrap(), before);
    assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 1, "nothing was added beside it");
}

#[test]
fn the_old_slot_and_the_old_build_directory_share_the_cache_root() {
    assert!(build_dir().starts_with(cache_root()));
    assert!(engine_dir().starts_with(cache_root()));
}
