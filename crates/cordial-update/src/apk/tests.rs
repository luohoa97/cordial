use super::*;
use crate::scratch;
use std::io::Cursor;
use zip::write::SimpleFileOptions;

/// An ordinary, honest APK-shaped archive.
fn good_apk() -> Vec<u8> {
    build(|w| {
        w.start_file("AndroidManifest.xml", SimpleFileOptions::default().unix_permissions(0o644)).unwrap();
        w.write_all(b"not really a manifest").unwrap();
        w.start_file(LIBRARY_IN_APK, SimpleFileOptions::default().unix_permissions(0o644)).unwrap();
        w.write_all(b"\x7fELF pretend this is the engine").unwrap();
    })
}

fn build(f: impl FnOnce(&mut zip::ZipWriter<Cursor<Vec<u8>>>)) -> Vec<u8> {
    let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
    f(&mut w);
    w.finish().unwrap().into_inner()
}

/// Overwrite the first central-directory record's external attributes (offset 38, mode in the
/// high half). The zip writer masks modes to `0o777` and ORs in `S_IFREG`, so a fixture built
/// through it could never fail.
fn set_first_mode(zip: &mut [u8], mode: u32) {
    const CENTRAL: [u8; 4] = [0x50, 0x4b, 0x01, 0x02];
    let at =
        zip.windows(CENTRAL.len()).position(|w| w == CENTRAL).expect("the fixture has no central directory record");
    zip[at + 38..at + 42].copy_from_slice(&(mode << 16).to_le_bytes());
}

/// One entry whose mode is whatever the test needs it to be.
fn archive_with_mode(name: &str, mode: u32) -> Vec<u8> {
    // Written with a real mode first so the "version made by" byte says
    // Unix; without that the reader ignores the external attributes
    // entirely and the patch above would be invisible.
    let mut bytes = build(|w| {
        w.start_file(name, SimpleFileOptions::default().unix_permissions(0o644)).unwrap();
        w.write_all(b"x").unwrap();
    });
    set_first_mode(&mut bytes, mode);
    bytes
}

fn written(tag: &str, bytes: &[u8]) -> PathBuf {
    let dir = scratch(tag);
    let path = dir.join("base.apk");
    std::fs::write(&path, bytes).unwrap();
    path
}

/// /dev/null takes every write and cannot be synced, so this fails if the sync goes.
#[test]
fn an_engine_that_cannot_be_synced_is_not_put_in_place() {
    let apk = written("unsynced", &good_apk());
    let into = apk.parent().unwrap().join("lib");
    std::fs::create_dir_all(&into).unwrap();
    std::os::unix::fs::symlink("/dev/null", into.join("libroblox.so.partial")).unwrap();
    assert!(matches!(extract(&apk, LIBRARY_IN_APK, &into), Err(Refusal::Io { .. })));
    assert_eq!(std::fs::read_dir(&into).unwrap().count(), 0, "neither the engine nor the partial is left");
}

#[test]
fn an_ordinary_archive_gives_up_the_engine() {
    // The control for every refusal below: the same shape of archive with
    // nothing wrong with it has to land on disk.
    let apk = written("good", &good_apk());
    let into = apk.parent().unwrap().join("lib/x86_64");
    let out = extract(&apk, LIBRARY_IN_APK, &into).unwrap();
    assert_eq!(out, into.join("libroblox.so"));
    assert_eq!(std::fs::read(&out).unwrap(), b"\x7fELF pretend this is the engine");
    assert!(!into.join("libroblox.so.partial").exists());
    use std::os::unix::fs::PermissionsExt;
    // A restrictive umask may remove read access for other users; that is
    // not an extraction failure. What matters here is that the engine is
    // readable by its owner, never executable, and never writable by others.
    let mode = std::fs::metadata(&out).unwrap().permissions().mode();
    assert_ne!(mode & 0o400, 0, "the engine must be readable by its owner");
    assert_eq!(mode & 0o111, 0, "nothing executes the engine as a program");
    assert_eq!(mode & 0o022, 0, "other users cannot modify the engine");
}

#[test]
fn a_symlink_is_refused_even_pointing_inside() {
    // `a -> .` followed by `a/b` escapes using two entries neither of which
    // looks wrong on its own, so no link is allowed at all.
    let apk = written(
        "symlink",
        &build(|w| {
            w.add_symlink("lib/x86_64/libroblox.so", "AndroidManifest.xml", SimpleFileOptions::default()).unwrap();
        }),
    );
    assert!(matches!(inspect(&apk, Limits::default()), Err(Refusal::Symlink(_))));
}

#[test]
fn a_parent_traversal_anywhere_in_the_archive_is_refused() {
    // Refused even though Cordial writes to a path of its own choosing and
    // could not be made to follow this one. An archive built to escape
    // somebody's extractor is not an archive to take one file out of.
    let apk = written(
        "dotdot",
        &build(|w| {
            w.start_file("../../etc/cron.d/evil", SimpleFileOptions::default()).unwrap();
            w.write_all(b"x").unwrap();
        }),
    );
    assert!(matches!(inspect(&apk, Limits::default()), Err(Refusal::ParentTraversal(_))));
}

#[test]
fn an_absolute_path_is_refused() {
    let apk = written(
        "absolute",
        &build(|w| {
            w.start_file("/etc/passwd", SimpleFileOptions::default()).unwrap();
            w.write_all(b"x").unwrap();
        }),
    );
    assert!(matches!(inspect(&apk, Limits::default()), Err(Refusal::AbsolutePath(_))));
}

#[test]
fn a_windows_separator_does_not_smuggle_a_traversal_past_the_check() {
    // `..\..\x` has one component on Unix and is a traversal on the system
    // that wrote it. Checking components alone would let this through.
    assert!(matches!(check_path(r"..\..\evil"), Err(Refusal::ParentTraversal(_))));
    assert!(matches!(check_path(r"lib\x86_64\libroblox.so"), Ok(())));
}

#[test]
fn a_device_node_a_fifo_and_a_socket_are_refused() {
    for (tag, bits, expect) in [
        ("chr", S_IFCHR, "device"),
        ("blk", S_IFBLK, "device"),
        ("fifo", S_IFIFO, "FIFO"),
        ("sock", S_IFSOCK, "socket"),
    ] {
        let apk = written(tag, &archive_with_mode(LIBRARY_IN_APK, bits | 0o644));
        let e = inspect(&apk, Limits::default()).unwrap_err();
        assert!(e.to_string().contains(expect), "{tag}: {e}");
    }
}

#[test]
fn a_setuid_bit_is_refused_rather_than_stripped() {
    // Stripping it would extract the archive anyway. An archive asking for
    // setuid is saying something about itself worth stopping for.
    for bits in [0o4755u32, 0o2755] {
        let apk = written("setuid", &archive_with_mode("helper", S_IFREG | bits));
        assert!(matches!(inspect(&apk, Limits::default()), Err(Refusal::SetuidBit { .. })), "{bits:o}");
    }
}

#[test]
fn an_entry_with_no_unix_mode_is_a_file() {
    // Refusing a mode-less entry would refuse most real APKs. A test, because it is the one
    // place this is weaker than the tar unpacker.
    assert!(check_mode("classes.dex", None).is_ok());
    assert!(check_mode("classes.dex", Some(0o644)).is_ok());
}

#[test]
fn too_many_entries_are_refused() {
    let apk = written(
        "entries",
        &build(|w| {
            for i in 0..40 {
                w.start_file(format!("f{i}"), SimpleFileOptions::default()).unwrap();
                w.write_all(b"x").unwrap();
            }
        }),
    );
    let limits = Limits { max_entries: 8, ..Limits::default() };
    assert_eq!(inspect(&apk, limits), Err(Refusal::TooManyEntries { limit: 8 }));
}

#[test]
fn a_compressed_bomb_is_refused_on_its_uncompressed_size() {
    // Four megabytes of zeroes deflate to a few kilobytes, which is the
    // whole problem: the size of what was downloaded says nothing about the
    // size of what is being written.
    let payload = vec![0u8; 4 * 1024 * 1024];
    let bytes = build(|w| {
        w.start_file("big.bin", SimpleFileOptions::default()).unwrap();
        w.write_all(&payload).unwrap();
    });
    assert!(bytes.len() < 64 * 1024, "the fixture is only interesting if it compresses well");
    let apk = written("bomb", &bytes);
    let limits = Limits { max_total_bytes: 1024 * 1024, ..Limits::default() };
    assert_eq!(inspect(&apk, limits), Err(Refusal::TooLarge { limit: 1024 * 1024 }));
}

#[test]
fn an_archive_without_the_engine_says_how_many_entries_it_looked_at() {
    let apk = written(
        "noengine",
        &build(|w| {
            w.start_file("AndroidManifest.xml", SimpleFileOptions::default()).unwrap();
            w.write_all(b"x").unwrap();
        }),
    );
    let into = apk.parent().unwrap().join("out");
    match extract(&apk, LIBRARY_IN_APK, &into) {
        Err(Refusal::NoSuchEntry { wanted, entries, .. }) => {
            assert_eq!(wanted, LIBRARY_IN_APK);
            assert_eq!(entries, 1);
        }
        other => panic!("expected NoSuchEntry, got {other:?}"),
    }
    assert!(!into.join("libroblox.so").exists());
}

#[test]
fn a_file_that_is_not_a_zip_is_refused_by_name() {
    let apk = written("notazip", b"this is not a zip");
    assert!(matches!(inspect(&apk, Limits::default()), Err(Refusal::NotAZip { .. })));
}

#[test]
fn a_hostile_entry_elsewhere_stops_the_engine_being_taken_out() {
    // A good engine and a symlink: fails if `extract` stops calling `inspect`.
    let apk = written(
        "mixed",
        &build(|w| {
            w.start_file(LIBRARY_IN_APK, SimpleFileOptions::default().unix_permissions(0o644)).unwrap();
            w.write_all(b"\x7fELF").unwrap();
            w.add_symlink("shortcut", "AndroidManifest.xml", SimpleFileOptions::default()).unwrap();
        }),
    );
    let into = apk.parent().unwrap().join("out");
    assert!(matches!(extract(&apk, LIBRARY_IN_APK, &into), Err(Refusal::Symlink(_))));
    assert!(!into.join("libroblox.so").exists(), "and nothing was written");
}

#[test]
fn within_refuses_a_path_that_climbs_out() {
    assert!(within(Path::new(""), Path::new("lib/x86_64/libroblox.so")));
    assert!(within(Path::new(""), Path::new("lib/../libroblox.so")));
    assert!(!within(Path::new(""), Path::new("../libroblox.so")));
    assert!(!within(Path::new(""), Path::new("lib/../../elsewhere")));
}
