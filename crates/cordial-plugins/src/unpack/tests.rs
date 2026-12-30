use super::*;
use crate::capability::Capability;
use crate::registry::Index;
use crate::scratch;

/// Compress a tar somebody built with [`tar::Builder`].
fn compress(tar: Vec<u8>) -> Vec<u8> {
    zstd::stream::encode_all(io::Cursor::new(tar), 3).unwrap()
}

/// An ordinary, honest archive of a plugin directory.
fn good_archive(manifest: &str) -> Vec<u8> {
    let mut b = tar::Builder::new(Vec::new());
    append_file(&mut b, "plugin.json", manifest.as_bytes(), 0o644);
    append_file(&mut b, "main.ts", b"console.log('hello');\n", 0o644);
    compress(b.into_inner().unwrap())
}

/// **The archive `plugins/README.md` tells an author to make installs.**
/// `tar --zstd -cf x.tar.zst -C dir .` writes a `./` entry for the root
/// before the files, and that entry used to be refused as having no path.
#[test]
fn an_archive_made_with_tar_dash_c_dot_installs() {
    let mut b = tar::Builder::new(Vec::new());
    append_dir(&mut b, "./");
    append_file(&mut b, "./plugin.json", MANIFEST.as_bytes(), 0o644);
    append_file(&mut b, "./main.ts", b"console.log('hello');\n", 0o644);
    let archive = compress(b.into_inner().unwrap());
    let root = scratch("install-dot-root");
    let (plugin, dir) = install_local(&archive, &root).expect("the documented packaging must install");
    assert_eq!(plugin.manifest.id, "demo");
    assert!(dir.join("main.ts").is_file());
}

#[test]
fn a_file_with_no_path_is_still_refused() {
    let archive = archive_of(tar::EntryType::Regular, "./", 0o644);
    assert!(extract_into(&archive, &scratch("file-no-path"), Limits::default()).is_err());
}

fn append_dir(b: &mut tar::Builder<Vec<u8>>, path: &str) {
    let mut h = tar::Header::new_gnu();
    h.set_size(0);
    h.set_mode(0o755);
    h.set_entry_type(tar::EntryType::Directory);
    h.set_cksum();
    b.append_data(&mut h, path, io::empty()).unwrap();
}

fn append_file(b: &mut tar::Builder<Vec<u8>>, path: &str, data: &[u8], mode: u32) {
    let mut h = tar::Header::new_gnu();
    h.set_size(data.len() as u64);
    h.set_mode(mode);
    h.set_entry_type(tar::EntryType::Regular);
    h.set_cksum();
    b.append_data(&mut h, path, data).unwrap();
}

/// One entry, built by hand so it can be as unpleasant as the test needs.
fn archive_of(kind: tar::EntryType, path: &str, mode: u32) -> Vec<u8> {
    let mut h = tar::Header::new_gnu();
    h.set_size(0);
    h.set_mode(mode);
    h.set_entry_type(kind);
    if kind.is_symlink() || kind.is_hard_link() {
        // Deliberately a target inside the plugin directory: the refusal
        // must not depend on the link looking dangerous.
        h.set_link_name("main.ts").unwrap();
    }
    h.set_path("placeholder").unwrap();
    h.set_cksum();
    let mut b = tar::Builder::new(Vec::new());
    b.append(&h, io::empty()).unwrap();
    let mut tar = b.into_inner().unwrap();
    rewrite_first_path(&mut tar, path);
    compress(tar)
}

/// Overwrite the first entry's stored path, checksum and all.
///
/// `tar::Header::set_path` refuses `..` and a leading `/`, so a fixture built through it could
/// never fail. Patching the name field is what a hostile producer does.
fn rewrite_first_path(tar: &mut [u8], path: &str) {
    assert!(path.len() < 100, "the fixture writes into the old-style name field");
    tar[0..100].fill(0);
    tar[..path.len()].copy_from_slice(path.as_bytes());
    // The checksum is computed with its own eight bytes read as spaces.
    tar[148..156].fill(b' ');
    let sum: u32 = tar[0..512].iter().map(|b| *b as u32).sum();
    tar[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
}

fn extract(tag: &str, archive: &[u8]) -> Result<PathBuf, Refusal> {
    let dir = scratch(tag);
    extract_into(archive, &dir, Limits::default())?;
    Ok(dir)
}

const MANIFEST: &str = r#"{"id":"demo","name":"Demo","version":"1.0.0",
        "entry":"main.ts","capabilities":["log"]}"#;

fn entry_for(archive: &[u8]) -> crate::registry::Entry {
    let text = format!(
        r#"{{"format":1,"plugins":[{{"id":"demo","name":"Demo","version":"1.0.0",
               "capabilities":["log"],"dependencies":{{}},
               "url":"https://x.invalid/demo-1.0.0.tar.zst","hash":"{}"}}]}}"#,
        ContentHash::of(archive)
    );
    Index::parse_unverified(&text).unwrap().entries.remove(0)
}

#[test]
fn an_ordinary_archive_unpacks() {
    // The control for every refusal below: the same shape of archive, with
    // nothing wrong with it, has to arrive on disk.
    let dir = extract("good", &good_archive(MANIFEST)).unwrap();
    assert!(dir.join("plugin.json").is_file());
    assert_eq!(std::fs::read_to_string(dir.join("main.ts")).unwrap().trim(), "console.log('hello');");
    let mode = std::fs::metadata(dir.join("main.ts")).unwrap().permissions().mode();
    // The host umask may remove group/other read bits (for example 0077),
    // but no archive may add execute bits or make a plugin file writable
    // by another user. Those are the properties the unpacker promises.
    assert_eq!(mode & 0o111, 0, "nothing in a plugin is ever executed directly");
    assert_eq!(mode & 0o022, 0, "plugin files must not be writable by others");
    assert_ne!(mode & 0o400, 0, "the installing user must be able to read the file");
}

#[test]
fn a_parent_traversal_is_refused() {
    assert_eq!(
        extract("dotdot", &archive_of(tar::EntryType::Regular, "../evil.ts", 0o644)),
        Err(Refusal::ParentTraversal("../evil.ts".into()))
    );
}

#[test]
fn a_path_that_escapes_only_after_normalisation_is_refused() {
    // Every prefix of this looks like it stays inside. The refusal has to
    // be about the components, not about how the string begins.
    let a = archive_of(tar::EntryType::Regular, "a/b/../../../etc/passwd", 0o644);
    assert!(matches!(extract("normalised", &a), Err(Refusal::ParentTraversal(_))));
}

#[test]
fn an_absolute_path_is_refused() {
    let a = archive_of(tar::EntryType::Regular, "/etc/cron.d/evil", 0o644);
    assert!(matches!(extract("absolute", &a), Err(Refusal::AbsolutePath(_))));
}

#[test]
fn a_symlink_is_refused_even_pointing_inside() {
    // `a -> .` followed by `a/b` escapes using two entries neither of which
    // looks wrong on its own, so no link is allowed at all.
    let a = archive_of(tar::EntryType::Symlink, "link.ts", 0o644);
    assert!(matches!(extract("symlink", &a), Err(Refusal::Symlink(_))));
}

#[test]
fn a_hard_link_is_refused() {
    let a = archive_of(tar::EntryType::Link, "hard.ts", 0o644);
    assert!(matches!(extract("hardlink", &a), Err(Refusal::HardLink(_))));
}

#[test]
fn a_device_node_is_refused() {
    for kind in [tar::EntryType::Char, tar::EntryType::Block] {
        let a = archive_of(kind, "dev/null", 0o644);
        assert!(matches!(extract("device", &a), Err(Refusal::DeviceNode(_))));
    }
}

#[test]
fn a_fifo_is_refused() {
    let a = archive_of(tar::EntryType::Fifo, "pipe", 0o644);
    assert!(matches!(extract("fifo", &a), Err(Refusal::Fifo(_))));
}

#[test]
fn a_setuid_bit_is_refused_rather_than_stripped() {
    // Stripping it would install the archive anyway. An archive asking for
    // setuid is saying something about itself worth stopping for.
    let a = archive_of(tar::EntryType::Regular, "helper", 0o4755);
    assert!(matches!(extract("setuid", &a), Err(Refusal::SetuidBit { .. })));
    let a = archive_of(tar::EntryType::Regular, "helper", 0o2755);
    assert!(matches!(extract("setgid", &a), Err(Refusal::SetuidBit { .. })));
}

#[test]
fn too_many_entries_are_refused() {
    let mut b = tar::Builder::new(Vec::new());
    for i in 0..40 {
        append_file(&mut b, &format!("f{i}.ts"), b"x", 0o644);
    }
    let archive = compress(b.into_inner().unwrap());
    let dir = scratch("entries");
    let limits = Limits { max_entries: 8, ..Limits::default() };
    assert_eq!(extract_into(&archive, &dir, limits), Err(Refusal::TooManyEntries { limit: 8 }));
}

#[test]
fn a_compressed_bomb_is_refused_on_its_uncompressed_size() {
    // Four megabytes of zeroes compress to a few hundred bytes, which is
    // the whole problem: nothing about the download says how much will be
    // written.
    let payload = vec![0u8; 4 * 1024 * 1024];
    let mut b = tar::Builder::new(Vec::new());
    append_file(&mut b, "big.bin", &payload, 0o644);
    let archive = compress(b.into_inner().unwrap());
    assert!(
        archive.len() < 4096,
        "the fixture is only interesting if it compresses well; it is {} bytes",
        archive.len()
    );
    let dir = scratch("bomb");
    let limits = Limits { max_total_bytes: 1024 * 1024, ..Limits::default() };
    assert_eq!(extract_into(&archive, &dir, limits), Err(Refusal::TooLarge { limit: 1024 * 1024 }));
    assert!(!dir.join("big.bin").exists(), "the refusal has to come before the bytes land");
}

#[test]
fn within_refuses_a_path_that_climbs_out() {
    // `extract_into` cannot reach this past `safe_relative`, so it is tested directly.
    let root = Path::new("/plugins/demo");
    assert!(within(root, Path::new("/plugins/demo/main.ts")));
    assert!(within(root, Path::new("/plugins/demo/a/../main.ts")));
    assert!(!within(root, Path::new("/plugins/demo/../other/main.ts")));
    assert!(!within(root, Path::new("/plugins/demo/a/../../other")));
    assert!(!within(root, Path::new("/etc/passwd")));
}

#[test]
fn a_tampered_download_is_refused_before_anything_is_written() {
    // Must name `HashMismatch`: without the hash check zstd still refuses this as
    // `Malformed`, so accepting any refusal would pass with the check gone.
    let good = good_archive(MANIFEST);
    let entry = entry_for(&good);
    let mut tampered = good.clone();
    *tampered.last_mut().unwrap() ^= 0xff;

    let root = scratch("hash");
    let e = install(&tampered, &entry, &root).unwrap_err();
    assert!(matches!(e, Refusal::HashMismatch { .. }), "{e}");
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0, "not even a staging directory should exist");
}

#[test]
fn an_install_lands_at_the_plugin_id_and_is_discoverable() {
    let good = good_archive(MANIFEST);
    let entry = entry_for(&good);
    let root = scratch("install");
    let dir = install(&good, &entry, &root).unwrap();
    assert_eq!(dir, root.join("demo"));
    let found = manifest::discover(&root);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].manifest.id, "demo");
}

#[test]
fn an_archive_asking_for_more_than_the_index_published_is_refused() {
    // The index is what the user was shown and approved. If the archive
    // could request something else, the approval was for a different
    // plugin than the one that ends up on disk.
    let sneaky = good_archive(
        r#"{"id":"demo","name":"Demo","version":"1.0.0","entry":"main.ts",
                "capabilities":["log","assets.override"]}"#,
    );
    let mut entry = entry_for(&sneaky);
    entry.hash = ContentHash::of(&sneaky);
    let root = scratch("mismatch");
    let e = install(&sneaky, &entry, &root).unwrap_err();
    assert!(matches!(e, Refusal::ManifestMismatch(_)), "{e}");
    assert!(!root.join("demo").exists());
    assert!(manifest::discover(&root).is_empty(), "and nothing is left for discovery");
}

#[test]
fn a_crash_mid_install_leaves_nothing_discovery_can_find() {
    // A killed process clears no staging directory, and only the dot prefix stops the next
    // launch loading half a plugin.
    let root = scratch("crashed");
    let staged = staging_path(&root, "demo");
    std::fs::create_dir_all(&staged).unwrap();
    std::fs::write(staged.join("plugin.json"), MANIFEST).unwrap();
    // No main.ts: this is what an interrupted extraction looks like.
    assert!(manifest::discover(&root).is_empty(), "a staging directory must not be loadable as a plugin");
}

#[test]
fn a_refused_install_leaves_nothing_behind_at_all() {
    // The reason extraction is staged at all. A half-written plugin that
    // discovery loads is worse than no plugin, because it looks installed.
    let mut b = tar::Builder::new(Vec::new());
    append_file(&mut b, "plugin.json", MANIFEST.as_bytes(), 0o644);
    let mut h = tar::Header::new_gnu();
    h.set_size(0);
    h.set_mode(0o644);
    h.set_entry_type(tar::EntryType::Symlink);
    h.set_link_name("main.ts").unwrap();
    h.set_path("shortcut.ts").unwrap();
    h.set_cksum();
    b.append(&h, io::empty()).unwrap();
    let archive = compress(b.into_inner().unwrap());

    let mut entry = entry_for(&archive);
    entry.hash = ContentHash::of(&archive);
    let root = scratch("staged");
    assert!(matches!(install(&archive, &entry, &root), Err(Refusal::Symlink(_))));
    assert!(manifest::discover(&root).is_empty());
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
}

#[test]
fn an_upgrade_replaces_the_old_directory_whole() {
    let root = scratch("upgrade");
    let first = good_archive(MANIFEST);
    install(&first, &entry_for(&first), &root).unwrap();
    std::fs::write(root.join("demo/leftover.ts"), "stale").unwrap();

    let next_manifest = MANIFEST.replace("1.0.0", "1.1.0");
    let next = good_archive(&next_manifest);
    let mut entry = entry_for(&next);
    entry.version = semver::Version::new(1, 1, 0);
    entry.hash = ContentHash::of(&next);
    install(&next, &entry, &root).unwrap();

    assert!(
        !root.join("demo/leftover.ts").exists(),
        "an upgrade must not leave the previous version's files behind"
    );
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1, "and no staging left over");
}

#[test]
fn a_single_wrapper_directory_is_stripped() {
    // `tar -czf x.tar.zst fps-flex/` and every GitHub tag tarball look like this.
    let mut b = tar::Builder::new(Vec::new());
    append_dir(&mut b, "fps-flex/");
    append_file(&mut b, "fps-flex/plugin.json", MANIFEST.as_bytes(), 0o644);
    append_file(&mut b, "fps-flex/main.ts", b"export default {}", 0o644);
    let archive = compress(b.into_inner().unwrap());

    let root = scratch("wrapper-stripped");
    let (_manifest, dir) = install_local(&archive, &root).expect("one wrapper is stripped");
    assert!(dir.join("plugin.json").is_file(), "the manifest lands at the root");
    assert!(dir.join("main.ts").is_file(), "and so does everything beside it");
    assert!(!dir.join("fps-flex").exists(), "the wrapper itself is gone");
}

/// The entry `git archive` writes ahead of a commit's files: the commit id, and no file.
fn append_global_header(b: &mut tar::Builder<Vec<u8>>) {
    let comment = b"52 comment=0123456789012345678901234567890123456789\n";
    let mut h = tar::Header::new_ustar();
    h.set_size(comment.len() as u64);
    h.set_mode(0o666);
    h.set_entry_type(tar::EntryType::XGlobalHeader);
    h.set_cksum();
    b.append_data(&mut h, "pax_global_header", &comment[..]).unwrap();
}

#[test]
fn an_archive_made_by_git_archive_installs() {
    // Bare, and with the `--prefix=demo/` that a tag tarball has.
    for prefix in ["", "demo/"] {
        let mut b = tar::Builder::new(Vec::new());
        append_global_header(&mut b);
        append_file(&mut b, &format!("{prefix}plugin.json"), MANIFEST.as_bytes(), 0o644);
        append_file(&mut b, &format!("{prefix}main.ts"), b"export default {}", 0o644);
        let archive = compress(b.into_inner().unwrap());

        let root = scratch("git-archive");
        let (_plugin, dir) = install_local(&archive, &root).unwrap_or_else(|e| panic!("prefix {prefix:?}: {e}"));
        assert!(dir.join("main.ts").is_file(), "prefix {prefix:?}");
        assert!(!dir.join("pax_global_header").exists(), "it is not one of the plugin's files");
    }
}

#[test]
fn a_wrapper_directory_behind_a_root_entry_is_stripped() {
    // `tar -C parent .` where `parent` holds only the plugin's folder.
    let mut b = tar::Builder::new(Vec::new());
    append_dir(&mut b, "./");
    append_dir(&mut b, "./fps-flex/");
    append_file(&mut b, "./fps-flex/plugin.json", MANIFEST.as_bytes(), 0o644);
    append_file(&mut b, "./fps-flex/main.ts", b"export default {}", 0o644);
    let archive = compress(b.into_inner().unwrap());

    let root = scratch("wrapper-behind-root");
    let (_plugin, dir) = install_local(&archive, &root).unwrap_or_else(|e| panic!("{e}"));
    assert!(dir.join("main.ts").is_file());
}

#[test]
fn a_root_manifest_is_never_second_guessed() {
    // The guard that keeps this change from touching any archive that
    // already worked: a root plugin.json means no stripping is considered
    // at all, even where a sibling directory shares the only other name.
    let mut b = tar::Builder::new(Vec::new());
    append_file(&mut b, "plugin.json", MANIFEST.as_bytes(), 0o644);
    append_file(&mut b, "vendor/thing.ts", b"export default {}", 0o644);
    let archive = compress(b.into_inner().unwrap());

    let root = scratch("root-manifest-untouched");
    let (_m, dir) = install_local(&archive, &root).expect("installs as before");
    assert!(dir.join("plugin.json").is_file());
    assert!(dir.join("vendor/thing.ts").is_file(), "the subdirectory survives intact");
}

#[test]
fn two_top_level_names_are_not_merged() {
    // Stripping here would silently fuse two trees, and a file from one
    // could take the path of a file from the other. Refuse instead.
    let mut b = tar::Builder::new(Vec::new());
    append_file(&mut b, "one/plugin.json", MANIFEST.as_bytes(), 0o644);
    append_file(&mut b, "two/main.ts", b"export default {}", 0o644);
    let archive = compress(b.into_inner().unwrap());

    let root = scratch("two-tops");
    assert!(matches!(install_local(&archive, &root), Err(Refusal::NoManifest)));
}

#[test]
fn burrowing_further_than_one_level_is_refused() {
    // One wrapper, not "keep going until a manifest turns up".
    let mut b = tar::Builder::new(Vec::new());
    append_file(&mut b, "a/b/plugin.json", MANIFEST.as_bytes(), 0o644);
    let archive = compress(b.into_inner().unwrap());

    let root = scratch("too-deep");
    assert!(matches!(install_local(&archive, &root), Err(Refusal::NoManifest)));
}

#[test]
fn a_wrapper_does_not_smuggle_a_hostile_entry_past_the_checks() {
    // The refusals run on the declared path, before any stripping, so a
    // wrapper cannot be used to launder one.
    let mut b = tar::Builder::new(Vec::new());
    append_file(&mut b, "fps-flex/plugin.json", MANIFEST.as_bytes(), 0o644);
    let mut h = tar::Header::new_gnu();
    h.set_size(0);
    h.set_mode(0o644);
    h.set_entry_type(tar::EntryType::Symlink);
    h.set_link_name("/etc/passwd").unwrap();
    b.append_data(&mut h, "fps-flex/sneaky.ts", std::io::empty()).unwrap();
    let archive = compress(b.into_inner().unwrap());

    let root = scratch("wrapper-symlink");
    assert!(matches!(install_local(&archive, &root), Err(Refusal::Symlink(_))));
}

#[test]
fn install_local_lands_at_the_plugin_id_with_no_index_involved() {
    let good = good_archive(MANIFEST);
    let root = scratch("install-local");
    let (plugin, dir) = install_local(&good, &root).unwrap();
    assert_eq!(dir, root.join("demo"));
    assert_eq!(plugin.manifest.id, "demo");
    assert_eq!(plugin.requested, [Capability::Log].into_iter().collect());
    // The returned manifest resolves against its real, permanent
    // directory rather than the staging one — a caller building the
    // entry path from it must not be handed somewhere already deleted.
    assert_eq!(plugin.entry_path().unwrap(), root.join("demo/main.ts"));

    let found = manifest::discover(&root);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].manifest.id, "demo");
}

#[test]
fn install_local_still_refuses_a_hostile_archive() {
    // No index entry to check does not mean no checking at all —
    // `extract_into`'s own defences apply exactly as they do to `install`.
    let mut b = tar::Builder::new(Vec::new());
    append_file(&mut b, "plugin.json", MANIFEST.as_bytes(), 0o644);
    let mut h = tar::Header::new_gnu();
    h.set_size(0);
    h.set_mode(0o644);
    h.set_entry_type(tar::EntryType::Symlink);
    h.set_link_name("main.ts").unwrap();
    h.set_path("shortcut.ts").unwrap();
    h.set_cksum();
    b.append(&h, io::empty()).unwrap();
    let archive = compress(b.into_inner().unwrap());

    let root = scratch("install-local-hostile");
    assert!(matches!(install_local(&archive, &root), Err(Refusal::Symlink(_))));
    assert!(manifest::discover(&root).is_empty());
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0, "nothing staged should be left behind");
}

#[test]
fn install_local_refuses_an_archive_with_no_manifest_at_all() {
    let mut b = tar::Builder::new(Vec::new());
    append_file(&mut b, "main.ts", b"console.log('hi');", 0o644);
    let archive = compress(b.into_inner().unwrap());

    let root = scratch("install-local-no-manifest");
    assert!(matches!(install_local(&archive, &root), Err(Refusal::NoManifest)));
    assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
}

#[test]
fn uninstalling_removes_the_directory_and_nothing_else_in_root() {
    let root = scratch("uninstall");
    let good = good_archive(MANIFEST);
    install(&good, &entry_for(&good), &root).unwrap();
    std::fs::create_dir_all(root.join("other-plugin")).unwrap();
    std::fs::write(root.join("other-plugin/plugin.json"), r#"{"id":"other-plugin","entry":"m.ts"}"#).unwrap();

    uninstall(&root, "demo").unwrap();

    assert!(!root.join("demo").exists());
    assert!(root.join("other-plugin").exists(), "uninstall must not touch a plugin it was not asked about");
    assert!(manifest::discover(&root).iter().all(|p| p.manifest.id != "demo"));
}

#[test]
fn uninstalling_a_plugin_that_is_already_gone_is_not_an_error() {
    let root = scratch("uninstall-missing");
    assert!(uninstall(&root, "never-installed").is_ok());
}

#[test]
fn uninstalling_refuses_an_id_that_is_not_a_usable_plugin_id() {
    // `root.join(id)` is exactly the join `settings.rs` warns about
    // trusting on an unchecked id — refused here for the same reason,
    // before it ever reaches `remove_dir_all`.
    let root = scratch("uninstall-bad-id");
    for bad in ["..", "../../etc", "a/b", "/etc"] {
        assert!(uninstall(&root, bad).is_err(), "{bad:?} should be refused");
    }
}
