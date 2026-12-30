use super::*;

fn scratch(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!("cordial-shell-vr-test-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&p);
    std::fs::create_dir_all(&p).unwrap();
    p
}

fn manifest(path: &Path, name: &str, library: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        path,
        format!(r#"{{"file_format_version":"1.0.0","runtime":{{"name":"{name}","library_path":"{library}"}}}}"#),
    )
    .unwrap();
}

fn library(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"").unwrap();
}

fn places(root: &Path) -> Places {
    Places {
        home: Some(root.join("home")),
        config_home: Some(root.join("home/.config")),
        config_dirs: vec![root.join("etc/xdg")],
        data_home: Some(root.join("home/.local/share")),
        data_dirs: vec![root.join("usr/share")],
        wivrn_flatpak: None,
        sandboxed: false,
        runtime_dir: None,
    }
}

#[test]
fn a_symlinked_active_runtime_resolves_relative_library_paths_against_the_target() {
    let root = scratch("symlink-runtime");
    let p = places(&root);
    // The real manifest lives under /usr/share, like a distro-packaged
    // runtime, and names its library with a relative path.
    manifest(&root.join("usr/share/openxr/1/openxr_wivrn.json"), "WiVRn", "../../../lib/wivrn/libopenxr_wivrn.so");
    library(&root.join("usr/lib/wivrn/libopenxr_wivrn.so"));
    // The user's active runtime is a symlink to that manifest, which is how
    // WiVRn and others register themselves in ~/.config/openxr/1.
    let link = root.join("home/.config/openxr/1/active_runtime.json");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(root.join("usr/share/openxr/1/openxr_wivrn.json"), &link).unwrap();

    match resolve(None, &p) {
        Chosen::System(r) => {
            assert_eq!(r.name, "WiVRn");
            assert_eq!(r.manifest, link);
        }
        other => panic!("{other:?}"),
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_users_active_runtime_wins_over_the_systems() {
    let root = scratch("active");
    let p = places(&root);
    library(&root.join("lib/a.so"));
    manifest(
        &root.join("etc/xdg/openxr/1/active_runtime.json"),
        "SystemWide",
        &root.join("lib/a.so").display().to_string(),
    );
    assert_eq!(system_active(&p).unwrap().name, "SystemWide");
    manifest(
        &root.join("home/.config/openxr/1/active_runtime.json"),
        "Mine",
        &root.join("lib/a.so").display().to_string(),
    );
    assert_eq!(system_active(&p).unwrap().name, "Mine");
    match resolve(None, &p) {
        Chosen::System(r) => assert_eq!(r.name, "Mine"),
        other => panic!("{other:?}"),
    }
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn wivrn_steamvr_and_packaged_runtimes_are_found_and_resolve_by_id() {
    let root = scratch("detect");
    let mut p = places(&root);
    let flatpak = root.join("flatpak/wivrn/x86_64/stable/abc");
    manifest(
        &flatpak.join("files/share/openxr/1/openxr_wivrn.json"),
        "WiVRn",
        "../../../lib/wivrn/libopenxr_wivrn.so",
    );
    library(&flatpak.join("files/lib/wivrn/libopenxr_wivrn.so"));
    p.wivrn_flatpak = Some(flatpak.clone());
    manifest(&root.join("home/.local/share/Steam").join(STEAMVR_MANIFEST), "SteamVR", "/nonexistent/vrclient.so");
    manifest(&root.join("usr/share/openxr/1/openxr_monado.json"), "Monado", "/x/libopenxr_monado.so");
    // Not a runtime manifest: an API layer's. Must not be offered.
    std::fs::write(root.join("usr/share/openxr/1/layer.json"), r#"{"api_layer":{}}"#).unwrap();

    let ids: Vec<_> = detect(&p).into_iter().map(|r| r.id).collect();
    assert_eq!(ids, [WIVRN_FLATPAK, "steamvr", "openxr_monado"]);

    // A relative library path resolves against the manifest, as the loader does it.
    match resolve(Some(WIVRN_FLATPAK), &p) {
        Chosen::Manifest(r) => assert!(is_wivrn(&r)),
        other => panic!("{other:?}"),
    }
    // A runtime whose library is gone is reported, not offered as ready.
    assert!(matches!(resolve(Some("steamvr"), &p), Chosen::Missing(m) if m.contains("does not exist")));
    assert!(matches!(resolve(Some("gone"), &p), Chosen::Missing(_)));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn nothing_is_written_while_detecting() {
    let root = scratch("readonly");
    let p = places(&root);
    let before = walk(&root);
    let _ = detect(&p);
    let _ = resolve(None, &p);
    assert_eq!(walk(&root), before);
    assert!(matches!(resolve(None, &p), Chosen::Missing(_)));
    let _ = std::fs::remove_dir_all(&root);
}

fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(entries) = std::fs::read_dir(dir) {
        for e in entries.flatten() {
            out.push(e.path());
            out.extend(walk(&e.path()));
        }
    }
    out.sort();
    out
}

#[test]
fn readiness_names_each_missing_piece_and_the_wivrn_server() {
    let root = scratch("ready");
    let mut p = places(&root);
    let flatpak = root.join("fp");
    manifest(
        &flatpak.join("files/share/openxr/1/openxr_wivrn.json"),
        "WiVRn",
        "../../../lib/wivrn/libopenxr_wivrn.so",
    );
    library(&flatpak.join("files/lib/wivrn/libopenxr_wivrn.so"));
    p.wivrn_flatpak = Some(flatpak);

    let none = Readiness::gather_in(None, &p, None, || true);
    assert_eq!(none.missing().len(), 2, "{:?}", none.missing());
    assert!(!none.ready());

    let entry = cordial_update::store::Entry {
        version: "2.740.0.927".into(),
        dir: root.join("b"),
        loaded_by: None,
        bytes: 0,
        complete: true,
        content_hash: None,
        signer: None,
        provenance: None,
        version_code: None,
    };
    let stopped = Readiness::gather_in(Some(WIVRN_FLATPAK), &p, Some(entry.clone()), || false);
    assert_eq!(stopped.wivrn_server, Some(false));
    assert!(stopped.missing()[0].contains("WiVRn server"));
    let up = Readiness::gather_in(Some(WIVRN_FLATPAK), &p, Some(entry), || true);
    assert!(up.ready());
    assert!(up.manifest_for_launch().unwrap().ends_with("openxr_wivrn.json"));
    assert!(up.summary().contains("WiVRn server running"), "{}", up.summary());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn inside_the_flatpak_the_users_config_and_the_socket_are_read_and_the_choice_is_passed() {
    let root = scratch("sandbox");
    let mut p = places(&root);
    // The app's own XDG_CONFIG_HOME, which has no OpenXR config, and the
    // user's ~/.config beside it, which does.
    p.config_home = Some(root.join("home/.var/app/io.github.luohoa97.Cordial/config"));
    library(&root.join("lib/w.so"));
    manifest(
        &root.join("home/.config/openxr/1/active_runtime.json"),
        "WiVRn",
        &root.join("lib/w.so").to_string_lossy(),
    );
    let users = root.join("home/.config/openxr/1/active_runtime.json");
    assert_ne!(
        system_active(&p).map(|r| r.manifest),
        Some(users.clone()),
        "outside a sandbox ~/.config is XDG_CONFIG_HOME's business, not a second place to look"
    );

    p.sandboxed = true;
    let entry = cordial_update::store::Entry {
        version: "2.740.0.927".into(),
        dir: root.join("b"),
        loaded_by: None,
        bytes: 0,
        complete: true,
        content_hash: None,
        signer: None,
        provenance: None,
        version_code: None,
    };
    let r = Readiness::gather_in(None, &p, Some(entry), || true);
    assert!(matches!(r.runtime, Chosen::System(_)), "{:?}", r.runtime);
    assert_eq!(
        r.manifest_for_launch().as_deref(),
        Some(users.as_path()),
        "the sandbox's loader would not find the system's choice by itself"
    );

    assert!(!p.wivrn_running(), "no runtime directory");
    p.runtime_dir = Some(root.join("run"));
    assert!(!p.wivrn_running());
    std::fs::create_dir_all(root.join("run/wivrn")).unwrap();
    std::fs::write(root.join("run/wivrn/comp_ipc"), b"").unwrap();
    assert!(p.wivrn_running(), "the socket is the evidence in the sandbox");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_flatpak_install_is_found_on_disk_user_first() {
    let root = scratch("fpdisk");
    let home = root.join("home");
    let system = root.join("var/lib/flatpak");
    assert_eq!(flatpak_install_on_disk(Some(&home), &system, WIVRN_FLATPAK), None);
    let sys = system.join("app").join(WIVRN_FLATPAK).join("current/active");
    std::fs::create_dir_all(sys.join("files")).unwrap();
    assert_eq!(flatpak_install_on_disk(Some(&home), &system, WIVRN_FLATPAK), Some(sys));
    let user = home.join(".local/share/flatpak/app").join(WIVRN_FLATPAK).join("current/active");
    std::fs::create_dir_all(user.join("files")).unwrap();
    assert_eq!(flatpak_install_on_disk(Some(&home), &system, WIVRN_FLATPAK), Some(user));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_process_is_found_by_its_comm_and_nothing_else() {
    let root = scratch("proc");
    for (pid, comm) in [("12", "bash\n"), ("40", "wivrn-server\n"), ("self", "wivrn-server\n")] {
        std::fs::create_dir_all(root.join(pid)).unwrap();
        std::fs::write(root.join(pid).join("comm"), comm).unwrap();
    }
    assert!(process_running_in(&root, "wivrn-server"));
    std::fs::remove_dir_all(root.join("40")).unwrap();
    assert!(!process_running_in(&root, "wivrn-server"), "a non-numeric entry is not a process");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn only_a_vr_run_gets_the_update_hint() {
    assert!(crash_hint(
        "/x/cordial-run --lib-dir /b --apk /b/base.apk --host-libc --guest-arm64 --app-bridge --run 0"
    )
    .is_some());
    assert!(
        crash_hint("/x/cordial-run --lib-dir /b --apk /b/base.apk --host-libc --game-activity --run 0").is_none()
    );
}
