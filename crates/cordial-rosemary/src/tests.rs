use super::*;
use cordial_protocol::conformance::{run_against_runtime, Link, RuntimeOpts};
use std::sync::Arc;
use std::time::Duration;

#[test]
fn every_setting_is_declared_unsupported_and_none_applies() {
    let r = Rosemary::default();
    use cordial_runtime_core::Backend;
    assert!(r.declared().values().all(|a| *a == Applies::Unsupported));
    assert_eq!(r.declared().len(), cordial_protocol::settings::KEYS.len());
    assert!(r.current().is_empty());
}

#[test]
fn the_command_line_is_run_bundle_and_the_environment_names_the_prefix() {
    let args = run_arguments(Path::new("/x/RobloxPlayer.app"), None);
    assert_eq!(args, vec![OsString::from("run"), OsString::from("/x/RobloxPlayer.app")]);
    let env = run_environment(Path::new("/p"));
    assert_eq!(env[0], ("ROSEMARY_PREFIX", OsString::from("/p")));
    // Never the dialog: either the user chose a setup mode or it is `download`.
    assert!(
        std::env::var_os("ROSEMARY_PREFIX_SETUP").is_some()
            || env.contains(&("ROSEMARY_PREFIX_SETUP", "download".into()))
    );
}

#[test]
fn a_staged_update_is_forgotten_and_nothing_else_is() {
    let prefix = std::env::temp_dir().join(format!("cordial-rose-staged-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&prefix);
    forget_staged_update(&prefix);
    let roblox = prefix.join("root/Users/someone/Library/Roblox");
    for file in [
        "RobloxPlayerInstaller/InstallerInfo.log",
        "UnzippedBundle/RobloxPlayer.app/x",
        "RobloxPlayer.zip",
        "LocalStorage/appStorage.json",
    ] {
        std::fs::create_dir_all(roblox.join(file).parent().unwrap()).unwrap();
        std::fs::write(roblox.join(file), b"x").unwrap();
    }
    forget_staged_update(&prefix);
    assert!(!roblox.join("RobloxPlayerInstaller/InstallerInfo.log").exists());
    assert!(!roblox.join("UnzippedBundle").exists());
    assert!(!roblox.join("RobloxPlayer.zip").exists());
    assert!(roblox.join("LocalStorage/appStorage.json").exists(), "the player's own data stays");
    let _ = std::fs::remove_dir_all(&prefix);
}

#[test]
fn a_join_link_follows_the_bundle_and_only_a_roblox_link_is_accepted() {
    let url = "roblox-player:1+launchmode:play+placeId:1818";
    let args = run_arguments(Path::new("/x/RobloxPlayer.app"), Some(url));
    assert_eq!(args.len(), 3);
    assert_eq!(args[2], OsString::from(url));
    assert!(acceptable_join_url(url));
    assert!(acceptable_join_url("roblox://experiences/start?placeId=1"));
    for bad in ["--flag", "https://example.com", "roblox-player:1 --x", "roblox-player:1\n", ""] {
        assert!(!acceptable_join_url(bad), "{bad:?}");
    }
}

fn runnable(file: &Path) {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(file, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[test]
fn rosemary_is_found_on_path_or_by_override_and_not_otherwise() {
    let dir = std::env::temp_dir().join(format!("cordial-rose-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let exe = dir.join("rosemary");
    std::fs::write(&exe, b"").unwrap();
    assert_eq!(find_rosemary(Some(&exe), Some(&exe), Some(&dir.clone().into_os_string())), None, "cannot be run");
    assert_eq!(find_rosemary(None, Some(&exe), Some(&dir.clone().into_os_string())), None, "cannot be run");
    runnable(&exe);
    assert_eq!(find_rosemary(None, None, Some(&dir.clone().into_os_string())), Some(exe.clone()));
    assert_eq!(find_rosemary(Some(&exe), None, None), Some(exe.clone()));
    assert_eq!(find_rosemary(Some(&dir.join("missing")), None, Some(&dir.clone().into_os_string())), None);
    assert_eq!(find_rosemary(None, None, None), None);
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_order_is_explicit_then_the_managed_copy_then_path() {
    let dir = std::env::temp_dir().join(format!("cordial-rose-order-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let (bin, other) = (dir.join("bin"), dir.join("other"));
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&other).unwrap();
    let (on_path, managed, explicit) = (bin.join("rosemary"), other.join("managed"), other.join("explicit"));
    for f in [&on_path, &managed, &explicit] {
        std::fs::write(f, b"").unwrap();
        runnable(f);
    }
    let path = bin.clone().into_os_string();
    assert_eq!(find_rosemary(None, Some(&managed), Some(&path)), Some(managed.clone()), "managed beats PATH");
    assert_eq!(
        find_rosemary(Some(&explicit), Some(&managed), Some(&path)),
        Some(explicit.clone()),
        "explicit beats managed"
    );
    assert_eq!(
        find_rosemary(None, Some(&other.join("gone")), Some(&path)),
        Some(on_path.clone()),
        "a dangling managed path falls through"
    );
    assert_eq!(
        find_rosemary(Some(&other.join("gone")), Some(&managed), Some(&path)),
        None,
        "a wrong explicit path is not replaced"
    );
    assert_eq!(find_rosemary(None, None, Some(&path)), Some(on_path));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_managed_pointer_is_a_version_and_never_a_path() {
    let dir = std::env::temp_dir().join(format!("cordial-rose-ptr-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join("0.1.0")).unwrap();
    std::fs::write(dir.join("0.1.0").join("Rosemary.AppImage"), b"").unwrap();
    std::fs::write(dir.join("evil"), b"").unwrap();
    for (pointer, found) in [
        ("0.1.0\n", true),
        ("../evil", false),
        ("/etc/passwd", false),
        (".hidden", false),
        ("0.2.0", false),
        ("", false),
    ] {
        std::fs::write(dir.join("current"), pointer).unwrap();
        assert_eq!(managed_appimage(&dir).is_some(), found, "{pointer:?}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_appimage_without_fuse_runs_from_its_unpacked_tree() {
    let dir = std::env::temp_dir().join(format!("cordial-rose-unpack-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(dir.join(UNPACKED)).unwrap();
    let ai = dir.join("Rosemary.AppImage");
    // Valid AppImage magic, but not executable, so unpacking it must fail.
    std::fs::write(&ai, b"\x7fELF\x02\x01\x01\0AI\x02\0").unwrap();
    let no_fuse: &dyn Fn(&Path) -> bool = &|_| false;
    // No unpacked tree yet and the image cannot unpack: the AppImage itself.
    assert_eq!(launch_target(&ai, no_fuse), ai);
    // A tree newer than the image may be from the image before it.
    let app_run = dir.canonicalize().unwrap().join(UNPACKED).join("AppRun");
    std::fs::write(&app_run, b"").unwrap();
    let date = std::fs::metadata(&ai).unwrap().modified().unwrap();
    let dated = |date| std::fs::File::open(&app_run).unwrap().set_modified(date).unwrap();
    dated(date + std::time::Duration::from_secs(60));
    assert_eq!(launch_target(&ai, no_fuse), ai);
    // One with the image's own date is used without running anything.
    dated(date);
    assert_eq!(launch_target(&ai, no_fuse), app_run);
    // With working FUSE the AppImage mounts itself and is left alone.
    let with_fuse: &dyn Fn(&Path) -> bool =
        &|p| p.ends_with("fuse") || p.ends_with("libfuse.so.2") && p.starts_with("/usr/lib");
    if !Path::new("/.flatpak-info").exists() {
        assert_eq!(launch_target(&ai, with_fuse), ai);
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn two_starts_at_once_unpack_once() {
    use std::os::unix::fs::PermissionsExt;
    let dir = std::env::temp_dir().join(format!("cordial-rose-race-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let ai = dir.join("Rosemary.AppImage");
    let script =
        "#!/bin/sh\necho >> \"${0%/*}/unpacked\"\nsleep 0.2\nmkdir squashfs-root\n: > squashfs-root/AppRun\n";
    std::fs::write(&ai, script).unwrap();
    std::fs::set_permissions(&ai, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::thread::scope(|s| {
        let starts = [(); 2].map(|()| s.spawn(|| unpack_once(&ai).unwrap()));
        for start in starts {
            assert!(start.join().unwrap().is_file());
        }
    });
    assert_eq!(std::fs::read_to_string(dir.join("unpacked")).unwrap(), "\n", "unpacked more than once");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_flatpak_adds_its_extension_directories_after_the_users_own() {
    let dir = std::env::temp_dir().join(format!("cordial-rose-ld-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    // Outside a sandbox there is no such directory, and nothing is set.
    assert_eq!(flatpak_library_path(&dir, Some(OsStr::new("/mine"))), None);
    std::fs::create_dir_all(&dir).unwrap();
    assert_eq!(flatpak_library_path(&dir, None), None);
    std::fs::write(dir.join("runtime-002-GL.nvidia.conf"), "/usr/lib/GL/nvidia/lib\n").unwrap();
    std::fs::write(dir.join("runtime-001-GL.default.conf"), "/usr/lib/GL/default/lib\n\n").unwrap();
    std::fs::write(dir.join("runtime-003-again.conf"), "/usr/lib/GL/default/lib\n").unwrap();
    std::fs::write(dir.join("notes.txt"), "/ignored\n").unwrap();
    assert_eq!(
        flatpak_library_path(&dir, Some(OsStr::new("/mine:"))),
        Some("/mine:/usr/lib/GL/default/lib:/usr/lib/GL/nvidia/lib".into())
    );
    assert_eq!(flatpak_library_path(&dir, None), Some("/usr/lib/GL/default/lib:/usr/lib/GL/nvidia/lib".into()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_managed_layout_is_the_one_cordial_update_writes() {
    use cordial_update::rosemary as fetch;
    assert_eq!(managed_root(), fetch::root());
    let root = std::env::temp_dir().join(format!("cordial-rose-layout-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("0.3.0")).unwrap();
    std::fs::write(root.join("0.3.0").join(fetch::APPIMAGE), b"").unwrap();
    // The writer is covered in cordial-update; here the two readers must agree.
    std::fs::write(root.join("current"), "0.3.0\n").unwrap();
    assert_eq!(managed_appimage(&root), fetch::current_appimage(&root));
    assert!(managed_appimage(&root).is_some());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn an_appimage_without_fuse_runs_extracted_and_one_with_fuse_does_not() {
    let dir = std::env::temp_dir().join(format!("cordial-rose-ai-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let mut image = vec![0u8; 64];
    image[..4].copy_from_slice(b"\x7fELF");
    image[8..11].copy_from_slice(b"AI\x02");
    let ai = dir.join("renamed");
    std::fs::write(&ai, &image).unwrap();
    let plain = dir.join("plain");
    std::fs::write(&plain, b"#!/bin/sh\n").unwrap();
    assert!(is_appimage(&ai) && !is_appimage(&plain) && !is_appimage(&dir.join("absent")));

    let with_fuse = |p: &Path| p == Path::new("/dev/fuse") || p == Path::new("/usr/lib64/libfuse.so.2");
    let no_device = |p: &Path| p == Path::new("/usr/lib64/libfuse.so.2");
    let no_lib = |p: &Path| p == Path::new("/dev/fuse");
    let sandboxed = |p: &Path| with_fuse(p) || p == Path::new("/.flatpak-info");
    if std::env::var_os("APPIMAGE_EXTRACT_AND_RUN").is_none() {
        assert!(appimage_environment(&ai, &with_fuse).is_empty());
        for missing in [&no_device as &dyn Fn(&Path) -> bool, &no_lib, &sandboxed] {
            assert_eq!(appimage_environment(&ai, missing), vec![("APPIMAGE_EXTRACT_AND_RUN", OsString::from("1"))]);
        }
        // Not an AppImage: nothing added whatever the host has.
        assert!(appimage_environment(&plain, &no_device).is_empty());
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_shipped_manifest_parses_and_names_this_runtime() {
    let m = cordial_protocol::manifest::Manifest::parse(include_str!(
        "../../../packaging/runtimes/rosemary/runtime.json"
    ))
    .expect("the manifest parses");
    assert_eq!(m.id, RUNTIME_ID);
    assert!(m.speaks());
    assert_eq!(m.version, env!("CARGO_PKG_VERSION"), "bump the manifest with the workspace version");
}

#[test]
fn it_passes_the_conformance_harness_and_stop_reaches_the_flag() {
    let root = std::env::temp_dir().join(format!("cordial-rose-c-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let dir = root.join("runtime").join(cordial_protocol::socket::session_id());
    let backend = Arc::new(Rosemary::default());
    let _server = cordial_runtime_core::serve_in(&dir, backend.clone()).unwrap();
    let mut connect = || -> std::io::Result<Link> {
        Link::unix(cordial_protocol::socket::connect(&dir)?, Duration::from_secs(5))
    };
    let opts = RuntimeOpts { manifest_id: Some(RUNTIME_ID.into()), test_stop: true, ..RuntimeOpts::default() };
    let report = run_against_runtime(&mut connect, &opts);
    assert!(report.ok(), "{report}");
    assert!(backend.stop_requested());
    let _ = std::fs::remove_dir_all(&root);
}
