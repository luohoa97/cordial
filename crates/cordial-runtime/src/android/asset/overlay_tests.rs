use super::overlay::{
    build_index, cordial_overlay_resolve, index, invalidate, register_plugin_root, reload, resolve_asset_path,
    resolve_overlay, roots_signature, set_asset_root, start_watcher, unregister_plugin_root, walk_root, watch_enabled,
    watch_tick, OverlayLayer, OverlaySource, PLUGIN_OVERLAYS,
};
use super::report::{
    is_client_version, record, requested, shadow_report, stale, stale_report, unrequested, write_trace, Served,
    REQUESTED,
};
use super::*;
use std::collections::BTreeSet;
use std::ffi::CStr;

/// The overlay stack, index and recorder are process-wide, so every test
/// that touches one takes this first.
static GLOBAL: Mutex<()> = Mutex::new(());

/// Write `contents` at `dir/rel`, creating whatever directories are needed
/// to mirror the APK's own tree structure.
fn write(dir: &Path, rel: &str, contents: &[u8]) {
    let path = dir.join(rel);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cordial-overlay-test-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_link_back_to_a_parent_does_not_walk_for_ever() {
    let dir = scratch("link-loop");
    write(&dir, "content/a.txt", b"a");
    std::os::unix::fs::symlink("..", dir.join("content/back")).unwrap();
    // Nor is anything but a file indexed: opening a pipe can wait for ever.
    let _socket = std::os::unix::net::UnixListener::bind(dir.join("content/socket")).unwrap();
    let (done, walked) = std::sync::mpsc::channel();
    let root = dir.clone();
    std::thread::spawn(move || done.send(walk_root(&root)));
    let found = walked.recv_timeout(std::time::Duration::from_secs(2)).expect("the walk never ended");
    let names: Vec<&str> = found.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, ["content/a.txt"]);
}

// ------------------------------------------------- extraction and the zip

/// A zip with `assets/<name>` entries, in memory, `Stored` so the test does
/// not depend on the crate's compression features.
fn apk_with(entries: &[(&str, &[u8])]) -> Vec<u8> {
    use std::io::Write;
    let mut out = std::io::Cursor::new(Vec::new());
    let mut w = zip::ZipWriter::new(&mut out);
    let opts: zip::write::SimpleFileOptions =
        zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    for (name, bytes) in entries {
        w.start_file(*name, opts).unwrap();
        w.write_all(bytes).unwrap();
    }
    w.finish().unwrap();
    out.into_inner()
}

fn archive_of(bytes: &[u8]) -> zip::ZipArchive<std::io::Cursor<Vec<u8>>> {
    zip::ZipArchive::new(std::io::Cursor::new(bytes.to_vec())).unwrap()
}

/// Stand-in for a real APK on disk, so `cordial_update::cache` has
/// something to stat. Its size and mtime are what the stamp is made of.
fn fake_apk(dir: &Path, name: &str, contents: &[u8]) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, contents).unwrap();
    path
}

#[test]
fn a_directory_listing_is_its_files_only_one_level_deep() {
    let apk = apk_with(&[
        ("assets/openxr/1/manifest.json", b"{}"),
        ("assets/openxr/1/deeper/skip.json", b"{}"),
        ("assets/openxr/other.json", b"{}"),
        ("assets/root.txt", b"x"),
        ("lib/arm64-v8a/libroblox.so", b"not an asset"),
    ]);
    let zip = archive_of(&apk);
    assert_eq!(list_dir(zip.file_names(), "openxr/1"), ["manifest.json"]);
    // Surrounding slashes are the caller's business, not a different dir.
    assert_eq!(list_dir(zip.file_names(), "/openxr/1/"), ["manifest.json"]);
    // `deeper/` is a subdirectory and `1/` is one too; neither is a file.
    assert_eq!(list_dir(zip.file_names(), "openxr"), ["other.json"]);
    assert_eq!(list_dir(zip.file_names(), ""), ["root.txt"]);
    assert!(list_dir(zip.file_names(), "absent").is_empty());
}

// ------------------------------------------------- the C entry points

/// An `AAsset*` holding `bytes`, as `asset_manager_open` would hand out.
fn handle_to(bytes: &'static [u8]) -> *mut c_void {
    into_handle(Asset { bytes })
}

#[test]
fn the_asset_entry_points_answer_a_null_handle_with_their_failure_value() {
    // The engine probes; a null `AAsset*` is the miss it already handles.
    assert!(asset_get_buffer(std::ptr::null_mut()).is_null());
    assert_eq!(asset_get_length(std::ptr::null_mut()), 0);
    assert_eq!(asset_open_file_descriptor(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()), -1);
    asset_close(std::ptr::null_mut());
}

#[test]
fn an_open_asset_reports_its_bytes_and_closes() {
    let a = handle_to(b"hello");
    assert_eq!(asset_get_length(a), 5);
    let p = asset_get_buffer(a);
    // SAFETY: five bytes owned by the asset, which is still open.
    assert_eq!(unsafe { std::slice::from_raw_parts(p as *const u8, 5) }, b"hello");
    asset_close(a);
}

#[test]
fn a_file_descriptor_holds_the_asset_from_its_first_byte() {
    let a = handle_to(b"0123456789");
    let (mut start, mut length) = (-1i64, -1i64);
    let fd = asset_open_file_descriptor(a, &mut start, &mut length);
    assert!(fd >= 0);
    assert_eq!((start, length), (0, 10));
    // SAFETY: a descriptor this call just handed over, owned from here on.
    let mut file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    let mut got = Vec::new();
    file.read_to_end(&mut got).unwrap();
    assert_eq!(got, b"0123456789", "the descriptor must be positioned at the start");
    // Both out-parameters are optional.
    let again = asset_open_file_descriptor(a, std::ptr::null_mut(), std::ptr::null_mut());
    assert!(again >= 0);
    // SAFETY: as above.
    drop(unsafe { OwnedFd::from_raw_fd(again) });
    asset_close(a);
}

#[test]
fn a_large_asset_survives_the_trip_through_a_memfd() {
    // Large enough that a single `write` is allowed to be short, which the
    // first version of this treated as failure and leaked the descriptor.
    let big: Vec<u8> = (0..16 * 1024 * 1024u32).map(|i| (i % 251) as u8).collect();
    let fd = memfd_with(&big).expect("a memfd");
    let mut file = File::from(fd);
    let mut got = Vec::new();
    file.read_to_end(&mut got).unwrap();
    assert!(got == big, "the bytes read back are not the bytes written");
}

#[test]
fn an_overlay_redirect_is_nul_terminated_and_refused_when_it_does_not_fit() {
    let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    isolate("resolve-c");
    let root = scratch("resolve-c-assets");
    std::fs::create_dir_all(root.join("content")).unwrap();
    let overlay = scratch("resolve-c-overlay");
    write(&overlay, "content/a.bin", b"overlay");
    register_plugin_root("resolver", overlay);
    set_asset_root(&root);
    let target = std::ffi::CString::new(root.join("content/a.bin").to_string_lossy().as_bytes()).unwrap();

    let mut buf = vec![0x7fu8; 4096];
    // SAFETY: `target` is NUL-terminated and `buf` is 4096 writable bytes.
    let hit = unsafe { cordial_overlay_resolve(target.as_ptr(), 0, buf.as_mut_ptr() as *mut c_char, buf.len()) };
    assert_eq!(hit, 1);
    let end = buf.iter().position(|b| *b == 0).expect("a NUL terminator");
    assert!(String::from_utf8_lossy(&buf[..end]).ends_with("content/a.bin"));

    // Too small: refused, and not a byte of it written.
    let mut small = vec![0x7fu8; 8];
    // SAFETY: as above with an 8-byte buffer.
    let miss = unsafe { cordial_overlay_resolve(target.as_ptr(), 0, small.as_mut_ptr() as *mut c_char, small.len()) };
    assert_eq!(miss, 0);
    assert_eq!(small, vec![0x7fu8; 8], "a refused answer must not be partly written");

    // A write is not redirected, and the degenerate arguments are no-ops.
    // SAFETY: as above.
    unsafe {
        assert_eq!(cordial_overlay_resolve(target.as_ptr(), 1, buf.as_mut_ptr() as *mut c_char, buf.len()), 0);
        assert_eq!(cordial_overlay_resolve(std::ptr::null(), 0, buf.as_mut_ptr() as *mut c_char, buf.len()), 0);
        assert_eq!(cordial_overlay_resolve(target.as_ptr(), 0, std::ptr::null_mut(), 16), 0);
        assert_eq!(cordial_overlay_resolve(target.as_ptr(), 0, buf.as_mut_ptr() as *mut c_char, 0), 0);
    }
    unregister_plugin_root("resolver");
}

/// The engine's own route: the entries of `cordial_system_symbols`, called the
/// way it calls them.
#[test]
fn the_libc_wrappers_agree_on_the_overlaid_file() {
    type Stat = unsafe extern "C" fn(*const c_char, *mut libc::stat) -> c_int;
    type Open = unsafe extern "C" fn(*const c_char, c_int, ...) -> c_int;
    type Open2 = unsafe extern "C" fn(*const c_char, c_int) -> c_int;
    type Fopen = unsafe extern "C" fn(*const c_char, *const c_char) -> *mut libc::FILE;
    type Access = unsafe extern "C" fn(*const c_char, c_int) -> c_int;
    type Realpath = unsafe extern "C" fn(*const c_char, *mut c_char) -> *mut c_char;

    let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    isolate("wrappers");
    let root = scratch("wrappers-assets");
    let overlay = scratch("wrappers-overlay");
    write(&root, "content/a.bin", b"original");
    write(&overlay, "content/a.bin", b"a longer overlay file");
    write(&overlay, "content/added.bin", b"new");
    register_plugin_root("wrappers", overlay.clone());
    set_asset_root(&root);

    let table: HashMap<_, _> = crate::bionic::system_path_overrides().into_iter().collect();
    // SAFETY: each pointer is cast to the signature system_paths.cpp gives it.
    let (stat, lstat, open, open_2, fopen, access, realpath) = unsafe {
        (
            std::mem::transmute::<*mut c_void, Stat>(table["stat"]),
            std::mem::transmute::<*mut c_void, Stat>(table["lstat"]),
            std::mem::transmute::<*mut c_void, Open>(table["open"]),
            std::mem::transmute::<*mut c_void, Open2>(table["__open_2"]),
            std::mem::transmute::<*mut c_void, Fopen>(table["fopen"]),
            std::mem::transmute::<*mut c_void, Access>(table["access"]),
            std::mem::transmute::<*mut c_void, Realpath>(table["realpath"]),
        )
    };
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_encoded_bytes()).unwrap();
    let size = |f: Stat, p: &Path| {
        // SAFETY: a NUL-terminated path and a zeroed out-struct.
        unsafe {
            let mut st: libc::stat = std::mem::zeroed();
            (f(c(p).as_ptr(), &mut st) == 0).then_some(st.st_size)
        }
    };
    let opened = |p: &Path, flags: c_int| {
        // SAFETY: a NUL-terminated path; the fd is owned by the `File`.
        let fd = unsafe { open(c(p).as_ptr(), flags) };
        assert!(fd >= 0, "open {}", p.display());
        // SAFETY: just opened, checked, and owned by nothing else.
        unsafe { File::from_raw_fd(fd) }
    };
    let fopened = |p: &Path, mode: &CStr| {
        // SAFETY: NUL-terminated arguments; the stream is closed here.
        unsafe {
            let f = fopen(c(p).as_ptr(), mode.as_ptr());
            assert!(!f.is_null());
            let mut buf = [0u8; 64];
            let n = libc::fread(buf.as_mut_ptr().cast(), 1, buf.len(), f);
            libc::fclose(f);
            buf[..n].to_vec()
        }
    };

    let target = root.join("content/a.bin");
    let want = b"a longer overlay file".len() as i64;
    assert_eq!(size(stat, &target), Some(want));
    assert_eq!(size(lstat, &target), Some(want));
    let mut file = opened(&target, libc::O_RDONLY);
    assert_eq!(file.metadata().unwrap().len() as i64, want, "fstat of our own fd");
    let mut got = Vec::new();
    file.read_to_end(&mut got).unwrap();
    assert_eq!(got, b"a longer overlay file");
    assert_eq!(fopened(&target, c"rb"), b"a longer overlay file");
    // The fortified spelling reads the overlay and leaves writes with the original.
    for (flags, len) in [(libc::O_RDONLY, want), (libc::O_WRONLY, b"original".len() as i64)] {
        // SAFETY: a NUL-terminated path; the fd is owned by the `File`.
        let file = unsafe { File::from_raw_fd(open_2(c(&target).as_ptr(), flags)) };
        assert_eq!(file.metadata().unwrap().len() as i64, len, "__open_2 with {flags:#o}");
    }

    // Writes reach the original, through both calls.
    for mode in [c"r+", c"a+"] {
        assert_eq!(fopened(&target, mode), b"original", "{mode:?}");
    }
    opened(&target, libc::O_WRONLY).write_all(b"O").unwrap();
    assert_eq!(std::fs::read(&target).unwrap(), b"Original");
    assert_eq!(std::fs::read(overlay.join("content/a.bin")).unwrap(), b"a longer overlay file");
    // SAFETY: NUL-terminated paths throughout.
    unsafe {
        let added = root.join("content/added.bin");
        assert_eq!(access(c(&added).as_ptr(), libc::R_OK), 0);
        assert_eq!(access(c(&added).as_ptr(), libc::W_OK), -1);

        // `realpath` never names the overlay.
        let mut buf = vec![0 as c_char; libc::PATH_MAX as usize];
        for p in [&target, &added] {
            assert!(!realpath(c(p).as_ptr(), buf.as_mut_ptr()).is_null());
            let answer = CStr::from_ptr(buf.as_ptr()).to_str().unwrap();
            assert!(!answer.contains("wrappers-overlay"), "{answer}");
        }
    }

    // A file asked for as a folder stays the original's answer.
    assert_eq!(size(stat, &root.join("content/added.bin/")), None);

    // A missing name and a path outside the folder are untouched.
    assert_eq!(size(stat, &root.join("content/none.bin")), None);
    let outside = scratch("wrappers-outside");
    write(&outside, "content/a.bin", b"outside");
    assert_eq!(size(stat, &outside.join("content/a.bin")), Some(7));
    unregister_plugin_root("wrappers");
}

#[test]
fn a_vouched_for_apk_is_mapped_and_a_write_to_it_stays_private() {
    let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    isolate("mapped");
    let dir = scratch("mapped-apk");
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let deflated = b"deflated ".repeat(100);
    for (name, bytes, method) in [
        ("assets/stored.bin", b"stored bytes".as_slice(), zip::CompressionMethod::Stored),
        ("assets/deflated.bin", deflated.as_slice(), zip::CompressionMethod::Deflated),
    ] {
        let options = zip::write::SimpleFileOptions::default().compression_method(method);
        zip.start_file(name, options).unwrap();
        zip.write_all(bytes).unwrap();
    }
    let zip = zip.finish().unwrap().into_inner();
    let apk = fake_apk(&dir, "base.apk", &zip);

    // With no signature record it is copied.
    let copying = Manager::new(&apk);
    cordial_update::store::record_signer(&dir, "ab").unwrap();
    let mapping = Manager::new(&apk);
    for name in ["stored.bin", "deflated.bin"] {
        let copied = copying.read(name).expect(name);
        assert_eq!(mapping.read(name), Some(copied), "{name}");
    }
    assert!(copying.mapped.get().is_none());
    let map = mapping.mapped.get().expect("mapped").as_ptr_range();
    let stored = mapping.read("stored.bin").unwrap();
    assert!(map.contains(&stored.as_ptr()));
    assert!(!map.contains(&mapping.read("deflated.bin").unwrap().as_ptr()));

    // The engine was handed a writable heap copy before, so it may write.
    // SAFETY: the mapping is writable, and nothing else reads this byte.
    unsafe { stored.as_ptr().cast_mut().write_volatile(b'S') };
    assert_eq!(std::fs::read(&apk).unwrap(), zip, "the write reached the file");
}

#[test]
fn get_next_file_name_walks_the_listing_once_then_answers_null() {
    let names = ["a.json", "b.json"].iter().map(|n| std::ffi::CString::new(*n).unwrap()).collect();
    let dir = Box::into_raw(Box::new(AssetDir { names, next: 0 })) as *mut c_void;
    let mut seen = Vec::new();
    loop {
        let p = asset_dir_get_next_file_name(dir);
        if p.is_null() {
            break;
        }
        // SAFETY: a pointer into the listing, which is still open.
        seen.push(unsafe { CStr::from_ptr(p) }.to_str().unwrap().to_string());
    }
    assert_eq!(seen, ["a.json", "b.json"]);
    // Exhausted stays exhausted rather than wrapping round.
    assert!(asset_dir_get_next_file_name(dir).is_null());
    asset_dir_close(dir);
    // A null handle is refused rather than dereferenced.
    assert!(asset_dir_get_next_file_name(std::ptr::null_mut()).is_null());
    asset_dir_close(std::ptr::null_mut());
}

#[test]
fn a_clone_of_the_apk_reader_has_its_own_position() {
    // Sharing one parsed central directory is only safe if clones cannot
    // move each other's cursor.
    let dir = scratch("apk-reader");
    let path = fake_apk(&dir, "base.apk", b"0123456789");
    let mut a = ApkReader::open(&path).unwrap();
    let mut b = a.clone();

    let mut first = [0u8; 4];
    a.read_exact(&mut first).unwrap();
    assert_eq!(&first, b"0123");

    // `b` has not moved, even though `a` has.
    let mut second = [0u8; 4];
    b.read_exact(&mut second).unwrap();
    assert_eq!(&second, b"0123");

    // And seeking from the end works, which is how the zip reader finds
    // the end-of-central-directory record in the first place.
    assert_eq!(b.seek(SeekFrom::End(-2)).unwrap(), 8);
    let mut tail = [0u8; 2];
    b.read_exact(&mut tail).unwrap();
    assert_eq!(&tail, b"89");
}

#[test]
fn an_apk_reader_refuses_to_seek_before_the_start() {
    let dir = scratch("apk-reader-underflow");
    let path = fake_apk(&dir, "base.apk", b"abc");
    let mut r = ApkReader::open(&path).unwrap();
    assert!(r.seek(SeekFrom::End(-99)).is_err());
    // The failed seek must not have moved it -- a position quietly
    // clamped to zero would read the wrong entry rather than fail.
    assert_eq!(r.stream_position().unwrap(), 0);
}

#[test]
fn extraction_writes_the_assets_and_stamps_only_at_the_end() {
    let dir = scratch("extract-basic");
    let apk = fake_apk(&dir, "base.apk", b"apk-v1");
    let zip = apk_with(&[
        ("assets/content/a.txt", b"one"),
        ("assets/ssl/cacert.pem", b"pem"),
        // Not under `assets/`, so not ours to extract.
        ("lib/x86_64/libroblox.so", b"elf"),
        ("assets", b"a file with the folder's name"),
    ]);
    let out = dir.join("assets");

    extract_archive_to(&out, &apk, archive_of(&zip)).unwrap();

    assert_eq!(std::fs::read(out.join("content/a.txt")).unwrap(), b"one");
    assert_eq!(std::fs::read(out.join("ssl/cacert.pem")).unwrap(), b"pem");
    assert!(!out.join("lib/x86_64/libroblox.so").exists());
    // The stamp is the completion marker, so it has to be there now.
    assert!(cordial_update::cache::is_current(&out, &apk));
    // And no temporary is left behind.
    let leftovers: Vec<_> = std::fs::read_dir(out.join("content"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("cordial-"))
        .collect();
    assert!(leftovers.is_empty(), "left a temporary behind: {leftovers:?}");
}

#[test]
fn a_new_roblox_build_re_extracts_rather_than_serving_the_old_builds_assets() {
    // A per-file `out.exists()` test would leave every asset from the old build
    // in place, and the engine would run the new build against the old content.
    let dir = scratch("extract-stale");
    let out = dir.join("assets");

    let old_apk = fake_apk(&dir, "old.apk", b"apk-v1");
    extract_archive_to(&out, &old_apk, archive_of(&apk_with(&[("assets/x.txt", b"old")]))).unwrap();
    assert_eq!(std::fs::read(out.join("x.txt")).unwrap(), b"old");

    let new_apk = fake_apk(&dir, "new.apk", b"apk-v2-longer");
    assert!(!cordial_update::cache::is_current(&out, &new_apk));
    extract_archive_to(&out, &new_apk, archive_of(&apk_with(&[("assets/x.txt", b"new")]))).unwrap();
    assert_eq!(std::fs::read(out.join("x.txt")).unwrap(), b"new");
    assert!(cordial_update::cache::is_current(&out, &new_apk));
}

#[test]
fn an_unchanged_apk_is_current_and_needs_no_second_extraction() {
    let dir = scratch("extract-unchanged");
    let out = dir.join("assets");
    let apk = fake_apk(&dir, "base.apk", b"apk-v1");
    extract_archive_to(&out, &apk, archive_of(&apk_with(&[("assets/x.txt", b"one")]))).unwrap();
    // `extract_to`'s early return keys on exactly this, and it is the one
    // thing standing between a launch and re-unpacking ninety megabytes.
    assert!(cordial_update::cache::is_current(&out, &apk));
}

#[test]
fn an_interrupted_extraction_is_not_mistaken_for_a_finished_one() {
    // A partial tree, as an extraction killed part way leaves. The stamp is
    // written last, so it is not current whatever is in it.
    let dir = scratch("extract-partial");
    let out = dir.join("assets");
    let apk = fake_apk(&dir, "base.apk", b"apk-v1");
    write(&out, "content/a.txt", b"half");
    assert!(out.join("content/a.txt").exists());
    assert!(!cordial_update::cache::is_current(&out, &apk));

    extract_archive_to(
        &out,
        &apk,
        archive_of(&apk_with(&[("assets/content/a.txt", b"whole"), ("assets/b.txt", b"b")])),
    )
    .unwrap();
    // The half-written file is replaced rather than skipped.
    assert_eq!(std::fs::read(out.join("content/a.txt")).unwrap(), b"whole");
    assert_eq!(std::fs::read(out.join("b.txt")).unwrap(), b"b");
    assert!(cordial_update::cache::is_current(&out, &apk));
}

#[test]
fn a_full_disk_is_reported_as_one_and_leaves_no_temporary() {
    let dir = scratch("extract-full");
    let out = dir.join("assets");
    let apk = fake_apk(&dir, "base.apk", b"apk-v1");
    std::fs::create_dir_all(&out).unwrap();
    // Every write to /dev/full fails as on a full disk.
    let temporary = out.join(format!("a.cordial-{}", std::process::id()));
    std::os::unix::fs::symlink("/dev/full", &temporary).unwrap();

    let e = extract_archive_to(&out, &apk, archive_of(&apk_with(&[("assets/a.txt", b"a")]))).unwrap_err();
    assert_eq!(e.kind(), std::io::ErrorKind::StorageFull, "{e}");
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0, "neither the file nor its temporary");
}

#[test]
fn an_entry_that_escapes_the_destination_is_not_written() {
    // `enclosed_name` is the whole zip-slip defence and it is easy to
    // delete by accident while editing the loop around it.
    let dir = scratch("extract-slip");
    let out = dir.join("assets");
    let apk = fake_apk(&dir, "base.apk", b"apk-v1");
    extract_archive_to(
        &out,
        &apk,
        archive_of(&apk_with(&[("assets/../../escaped.txt", b"no"), ("assets/kept.txt", b"yes")])),
    )
    .unwrap();
    assert!(out.join("kept.txt").exists());
    assert!(!dir.parent().unwrap().join("escaped.txt").exists());
    assert!(!dir.join("escaped.txt").exists());
}

fn layer(source: OverlaySource, root: &Path) -> OverlayLayer {
    OverlayLayer { source, root: root.to_path_buf() }
}

/// Point the user's root at an empty directory and clear the global state,
/// so a test of the live stack cannot be decided by whatever the developer
/// happens to have in `~/.config/cordial/overlay`.
fn isolate(tag: &str) -> PathBuf {
    let empty = scratch(&format!("{tag}-user"));
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("CORDIAL_OVERLAY", &empty) };
    if let Ok(mut stack) = PLUGIN_OVERLAYS.lock() {
        stack.clear();
    }
    if let Ok(mut held) = REQUESTED.lock() {
        *held = None;
    }
    invalidate();
    empty
}

#[test]
fn the_user_root_beats_a_plugin_root() {
    // The user beats anything installed, the rule flags.rs has for
    // FastFlags.
    let dir = scratch("user-beats-plugin");
    let plugin_dir = dir.join("plugin");
    let user_dir = dir.join("user");
    write(&plugin_dir, "content/textures/wood.png", b"plugin-version");
    write(&user_dir, "content/textures/wood.png", b"user-version");

    let index = build_index(&[
        layer(OverlaySource::Plugin("themer".into()), &plugin_dir),
        layer(OverlaySource::User, &user_dir),
    ]);
    let hit = index.get("content/textures/wood.png").unwrap();
    assert_eq!(hit.source, OverlaySource::User);
    assert_eq!(std::fs::read(&hit.path).unwrap(), b"user-version");
}

#[test]
fn the_last_registered_plugin_wins() {
    // Two plugins wanting one asset are settled by registration order, not
    // directory iteration order.
    let dir = scratch("last-plugin-wins");
    let a = dir.join("a");
    let b = dir.join("b");
    write(&a, "content/sounds/click.ogg", b"a");
    write(&b, "content/sounds/click.ogg", b"b");

    let index =
        build_index(&[layer(OverlaySource::Plugin("a".into()), &a), layer(OverlaySource::Plugin("b".into()), &b)]);
    let hit = index.get("content/sounds/click.ogg").unwrap();
    assert_eq!(hit.source, OverlaySource::Plugin("b".into()));
    assert_eq!(std::fs::read(&hit.path).unwrap(), b"b");
}

#[test]
fn the_loser_of_a_collision_is_named_rather_than_dropped() {
    // The losers only exist at merge time, so the index must record them.
    let dir = scratch("shadow");
    let a = dir.join("retro-ui");
    let b = dir.join("my-fonts");
    write(&a, "content/fonts/SourceSansPro-Regular.ttf", b"retro");
    write(&b, "content/fonts/SourceSansPro-Regular.ttf", b"mine");

    let index = build_index(&[layer(OverlaySource::Plugin("retro-ui".into()), &a), layer(OverlaySource::User, &b)]);
    let shadowing = index.shadowing();
    assert_eq!(shadowing.len(), 1);
    let (name, resolved) = shadowing[0];
    assert_eq!(name, "content/fonts/SourceSansPro-Regular.ttf");
    assert_eq!(resolved.source.describe(), "user");
    assert_eq!(
        resolved.shadowed.iter().map(OverlaySource::describe).collect::<Vec<_>>(),
        vec!["plugin:retro-ui".to_string()]
    );
}

#[test]
fn a_name_nothing_provides_is_absent_from_the_index() {
    // A miss must mean "keep looking", so that `Manager::read` goes on to
    // the zip.
    let dir = scratch("miss");
    write(&dir, "content/textures/other.png", b"unrelated");

    let index = build_index(&[layer(OverlaySource::Plugin("x".into()), &dir)]);
    assert!(index.get("content/textures/wood.png").is_none());
    assert!(index.get("content/textures/other.png").is_some());
}

#[test]
fn a_symlink_leaving_the_root_never_enters_the_index() {
    // A symlinked component escapes without any "..". The entry must be
    // absent from the index, not refused later.
    let dir = scratch("symlink");
    let outside = std::env::temp_dir().join("cordial-overlay-test-symlink-target");
    std::fs::write(&outside, b"outside").unwrap();
    write(&dir, "content/legit.png", b"inside");
    std::os::unix::fs::symlink(&outside, dir.join("content/escape.png")).unwrap();

    let index = build_index(&[layer(OverlaySource::Plugin("x".into()), &dir)]);
    assert!(index.get("content/escape.png").is_none(), "a symlink out of the root must not be indexed");
    assert!(index.get("content/legit.png").is_some(), "the defence is about leaving the root, not refusing everything");
}

#[test]
fn a_root_that_does_not_exist_contributes_nothing_rather_than_failing() {
    // The overwhelmingly common case is a user with no overlay directory
    // at all. It has to be free and silent, not an error path.
    let index = build_index(&[layer(OverlaySource::User, Path::new("/nonexistent/cordial-overlay"))]);
    assert!(index.is_empty());
}

#[test]
fn removing_a_root_restores_the_original_with_no_cleanup_step() {
    // Removing a plugin is just ceasing to consult its directory: the asset
    // underneath was never touched.
    let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    isolate("removal");
    let dir = scratch("removal-plugin");
    write(&dir, "content/fonts/custom.ttf", b"overlay-font");

    register_plugin_root("overlay-removal-test", dir.clone());
    assert_eq!(
        resolve_overlay("content/fonts/custom.ttf").map(|(s, _)| s),
        Some(OverlaySource::Plugin("overlay-removal-test".into()))
    );

    unregister_plugin_root("overlay-removal-test");
    // Nothing else provides it, so this is exactly what a real lookup
    // would see: no overlay hit, fall through to the APK.
    assert!(resolve_overlay("content/fonts/custom.ttf").is_none());
}

#[test]
fn registering_a_root_invalidates_an_index_already_built() {
    // Registration must drop the index, or an installed plugin does nothing.
    let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    isolate("invalidate");
    assert!(index().is_empty(), "isolated: nothing registered yet");

    let dir = scratch("invalidate-plugin");
    write(&dir, "content/textures/new.png", b"new");
    register_plugin_root("late", dir);
    assert!(index().get("content/textures/new.png").is_some(), "the index must have been rebuilt");

    unregister_plugin_root("late");
}

#[test]
fn a_reload_says_how_many_names_it_could_not_affect() {
    // Nothing has been served, so `already_cached` is zero.
    let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    isolate("reload");
    let dir = scratch("reload-plugin");
    write(&dir, "content/textures/a.png", b"a");
    write(&dir, "content/textures/b.png", b"b");
    register_plugin_root("reloadable", dir);

    let report = reload();
    assert_eq!(report.files, 2);
    assert_eq!(report.layers, 2, "the plugin root and the user root");
    assert_eq!(report.already_cached, 0);

    unregister_plugin_root("reloadable");
}

#[test]
fn watching_is_off_unless_asked_for() {
    // Watching a directory tree costs wakeups, and a texture pack nobody
    // is editing must not cost one. Reload is an explicit call by default.
    let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("CORDIAL_OVERLAY_WATCH") };
    assert!(!watch_enabled());
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("CORDIAL_OVERLAY_WATCH", "1") };
    assert!(watch_enabled());
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("CORDIAL_OVERLAY_WATCH", "0") };
    assert!(!watch_enabled(), "an explicit 0 must mean off, not merely 'set'");
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("CORDIAL_OVERLAY_WATCH") };
}

#[test]
fn a_write_is_never_redirected_to_an_overlay() {
    // Reads resolve to the overlay, writes go to the original (ADR-021).
    let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    isolate("write");
    let root = scratch("write-assets");
    std::fs::create_dir_all(root.join("content")).unwrap();
    let overlay = scratch("write-overlay");
    write(&overlay, "content/cache.bin", b"overlay");
    register_plugin_root("writer", overlay);
    set_asset_root(&root);

    let target = root.join("content/cache.bin").to_string_lossy().into_owned();
    assert!(resolve_asset_path(&target, false).is_some(), "a read must find the overlay");
    assert!(resolve_asset_path(&target, true).is_none(), "a write must fall through to the real file");

    unregister_plugin_root("writer");
}

#[test]
fn a_path_outside_the_asset_root_is_left_alone() {
    // Fails closed outside the asset root (ADR-007), `ssl/cacert.pem`
    // included.
    let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    isolate("outside");
    let root = scratch("outside-assets");
    let overlay = scratch("outside-overlay");
    write(&overlay, "content/textures/wood.png", b"overlay");
    register_plugin_root("outsider", overlay);
    set_asset_root(&root);

    assert!(resolve_asset_path("/etc/passwd", false).is_none());
    assert!(resolve_asset_path("content/textures/wood.png", false).is_none(), "a relative path is not under the root");
    assert!(
        resolve_asset_path(&root.join("content/textures/wood.png").to_string_lossy(), false).is_some(),
        "a path genuinely under the asset root still resolves"
    );

    unregister_plugin_root("outsider");
}

#[test]
fn the_recorder_keeps_which_layer_answered_each_name() {
    // A set, so a repeated name is counted once.
    let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    isolate("recorder");
    record("content/textures/wood.png", Served::Overlay(OverlaySource::Plugin("retro-ui".into())));
    record("content/sounds/oof.ogg", Served::Apk);
    record("content/textures/absent.png", Served::Missing);

    let asked = requested();
    assert_eq!(asked.len(), 3);
    assert_eq!(asked["content/textures/wood.png"].describe(), "plugin:retro-ui");
    assert_eq!(asked["content/sounds/oof.ogg"].describe(), "apk");
    assert_eq!(asked["content/textures/absent.png"].describe(), "missing");

    let out = scratch("recorder-out").join("asset-trace.log");
    assert_eq!(write_trace(&out).unwrap(), 3);
    let text = std::fs::read_to_string(&out).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    // Sorted on the way out, so `sort -u` on it is idempotent and two
    // runs diff without preprocessing.
    assert_eq!(lines[0], "content/sounds/oof.ogg\tapk");
    assert_eq!(lines.len(), 3);
}

#[test]
fn a_stale_overlay_file_is_the_one_that_matches_nothing_in_the_build() {
    // The common case: a mod ships `content/sounds/ouch.ogg`, this build
    // reads `oof.ogg`, and the mod silently does nothing.
    let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    isolate("stale");
    let overlay = scratch("stale-overlay");
    write(&overlay, "content/sounds/ouch.ogg", b"classic oof");
    write(&overlay, "content/sounds/oof.ogg", b"the one that lands");
    register_plugin_root("retro-ui", overlay);

    let apk: BTreeSet<String> = ["content/sounds/oof.ogg".to_string()].into_iter().collect();
    let orphans = stale(&apk);
    assert_eq!(orphans.len(), 1);
    assert_eq!(orphans[0].name, "content/sounds/ouch.ogg");
    assert_eq!(orphans[0].source, OverlaySource::Plugin("retro-ui".into()));

    let report = stale_report(&apk, "2.7xx");
    assert_eq!(report, vec!["plugin:retro-ui: 1 file no longer matches anything in client 2.7xx".to_string()]);

    unregister_plugin_root("retro-ui");
}

#[test]
fn unrequested_is_a_different_claim_from_stale() {
    // Stale can never apply; unrequested only did not apply this run.
    let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    isolate("unrequested");
    let overlay = scratch("unrequested-overlay");
    write(&overlay, "content/textures/asked.png", b"a");
    write(&overlay, "content/textures/never.png", b"b");
    write(&overlay, "content/textures/gone.png", b"c");
    register_plugin_root("pack", overlay);

    let apk: BTreeSet<String> =
        ["content/textures/asked.png".to_string(), "content/textures/never.png".to_string()].into_iter().collect();
    assert_eq!(stale(&apk).len(), 1, "gone.png is the only name the build lacks");

    record("content/textures/asked.png", Served::Overlay(OverlaySource::Plugin("pack".into())));
    let quiet = unrequested(&apk);
    assert_eq!(quiet.len(), 1);
    assert_eq!(quiet[0].name, "content/textures/never.png");

    unregister_plugin_root("pack");
}

#[test]
fn the_signature_notices_a_file_appearing() {
    // What the watcher polls: it must tell one state from another.
    let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    isolate("signature");
    let dir = scratch("signature-plugin");
    write(&dir, "content/textures/a.png", b"a");
    register_plugin_root("watched", dir.clone());

    let before = roots_signature();
    write(&dir, "content/textures/b.png", b"b");
    let after = roots_signature();
    assert_ne!(before, after, "a new file must change the signature");
    assert_eq!(after.0, before.0 + 1);

    unregister_plugin_root("watched");
}

#[test]
fn a_tick_reloads_only_when_something_changed() {
    // A tick must reload on a change and only then.
    let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    isolate("tick");
    let dir = scratch("tick-plugin");
    write(&dir, "content/textures/a.png", b"a");
    register_plugin_root("ticker", dir.clone());

    let mut last = roots_signature();
    assert!(watch_tick(&mut last).is_none(), "nothing changed, so nothing to do");

    write(&dir, "content/textures/b.png", b"b");
    let report = watch_tick(&mut last).expect("a new file must trigger a reload");
    assert_eq!(report.files, 2);
    assert!(watch_tick(&mut last).is_none(), "the signature must be carried forward");

    unregister_plugin_root("ticker");
}

#[test]
fn no_watcher_is_started_unless_asked_for() {
    let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("CORDIAL_OVERLAY_WATCH") };
    assert!(!start_watcher(), "a texture pack nobody is editing must not cost a wakeup");
}

#[test]
fn a_version_shaped_token_is_told_from_a_library_version() {
    // The string pool also holds AndroidX library versions, which must not
    // be taken for the client's.
    assert!(is_client_version("2.734.917"));
    assert!(!is_client_version("7.1.1"), "a library version must not be mistaken for the client's");
    assert!(!is_client_version("1.2"));
    assert!(!is_client_version("2.734.917-beta"));
    assert!(!is_client_version(""));
}

#[test]
fn the_shadow_report_names_the_winner_first() {
    // The line a user reads. It has to say who won, because the whole
    // point is answering "why is my file not the one being used".
    let _guard = GLOBAL.lock().unwrap_or_else(|e| e.into_inner());
    let user = isolate("shadow-report");
    write(&user, "content/fonts/x.ttf", b"mine");
    let plugin = scratch("shadow-report-plugin");
    write(&plugin, "content/fonts/x.ttf", b"theirs");
    register_plugin_root("retro-ui", plugin);
    invalidate();

    let report = shadow_report();
    assert_eq!(report, vec!["user wins over plugin:retro-ui   content/fonts/x.ttf".to_string()]);

    unregister_plugin_root("retro-ui");
}
