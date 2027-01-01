use super::*;

#[test]
fn an_old_processor_is_named_and_only_one_that_cannot_start_roblox_fails() {
    assert_eq!(processor(true, true).level, Level::Ok);
    // A Core 2 Quad Q8400: SSE4.1, but neither of the other two.
    let emulated = processor(true, false);
    assert_eq!(emulated.level, Level::Warn);
    assert!(emulated.what.contains("POPCNT"));
    assert_eq!(processor(false, false).level, Level::Fail);
}

fn wayland_env() -> Env {
    Env {
        wayland_display: Some("wayland-1".into()),
        runtime_dir: Some(PathBuf::from("/nonexistent-runtime")),
        ..Env::default()
    }
}

#[test]
fn a_failure_outranks_a_warning_and_the_exit_code_follows_failures_only() {
    assert!(Level::Fail > Level::Warn && Level::Warn > Level::Info && Level::Info > Level::Ok);
    let warn_only = [check(Level::Warn, "w", "fix")];
    assert_eq!(exit_status(&warn_only), 0);
    assert_eq!(exit_status(&[check(Level::Fail, "f", "fix")]), 1);
}

#[test]
fn the_home_directory_is_never_printed() {
    assert_eq!(
        private_with("cordial-run is at /home/a/.local/bin/cordial-run", "/home/a"),
        "cordial-run is at ~/.local/bin/cordial-run"
    );
    assert_eq!(private_with("/home/a is home", "/home/a/"), "~ is home");
}

/// The fork replaced the bare string, so `/home/ab/x` became `~b/x` for a
/// user called `a`: wrong for both of them.
#[test]
fn a_neighbouring_path_that_only_starts_the_same_is_left_alone() {
    assert_eq!(private_with("/home/ab/x and /home/a/y", "/home/a"), "/home/ab/x and ~/y");
    assert_eq!(private_with("/srv/home/a/x", "/home/a"), "/srv/home/a/x");
    assert_eq!(private_with("nothing here", "/home/a"), "nothing here");
    assert_eq!(private_with("anything", "/"), "anything", "a root home has no name to hide");
}

#[test]
fn a_missing_library_is_not_loadable_and_libc_is() {
    assert!(!loadable("libcordial-there-is-no-such-library.so.9"));
    assert!(loadable("libc.so.6"));
}

#[test]
fn driver_files_named_by_the_environment_win() {
    let dir = tempfile::tempdir().unwrap();
    let icd = dir.path().join("test_icd.json");
    std::fs::write(&icd, "{}").unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("VK_DRIVER_FILES", &icd) };
    let found = vulkan_drivers();
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("VK_DRIVER_FILES") };
    assert_eq!(found, vec!["test_icd.json".to_string()]);
}

#[test]
fn nixos_driver_directory_is_searched() {
    let dirs = vulkan_icd_dirs(Some(PathBuf::from("/home/a/.local/share")), "/usr/local/share:/usr/share");
    assert!(dirs.contains(&PathBuf::from("/run/opengl-driver/share/vulkan/icd.d")));
    assert_eq!(dirs[0], PathBuf::from("/home/a/.local/share/vulkan/icd.d"), "the user's own directory is read first");
}

#[test]
fn the_loader_and_gtk_backends_are_told_apart() {
    assert!(!uses_x11(false, true), "a Wayland session with nothing forced");
    assert!(uses_x11(true, true), "CORDIAL_X11 forces X11 over a compositor");
    assert!(uses_x11(false, false), "no compositor leaves X11");
    assert!(uses_x11(true, false), "forcing X11 with no compositor is still X11");
}

#[test]
fn the_build_origin_is_a_note_and_never_a_warning() {
    use crate::version::Origin;
    let official = build_origin(&Origin::Official);
    assert_eq!((official.level, official.what.as_str()), (Level::Ok, "Official build"));
    let fork = build_origin(&Origin::Unofficial { remote: Some("https://github.com/a/b".into()) });
    assert_eq!(fork.level, Level::Info);
    assert_eq!(fork.what, "Unofficial build from https://github.com/a/b");
    assert!(fork.fix.contains("Say so"));
}

#[test]
fn a_session_with_no_display_fails() {
    let c = session(&Env::default());
    assert_eq!(c.level, Level::Fail);
    assert!(!c.fix.is_empty());
}

#[test]
fn a_wayland_display_whose_socket_is_missing_fails_and_names_it() {
    let c = session(&wayland_env());
    assert_eq!(c.level, Level::Fail);
    assert!(c.what.contains("wayland-1"), "{}", c.what);
}

#[test]
fn a_dead_wayland_display_beside_an_x_display_is_a_warning_and_x11() {
    let env = Env { display: Some(":0".into()), ..wayland_env() };
    let c = session(&env);
    assert_eq!(c.level, Level::Warn);
    assert!(c.what.contains("wayland-1") && c.what.contains("X11"), "{c:?}");
}

#[test]
fn wayland_is_ok_and_x11_is_a_warning_with_a_reason() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("wayland-1"), "").unwrap();
    let wayland = Env { runtime_dir: Some(dir.path().to_path_buf()), ..wayland_env() };
    assert_eq!(session(&wayland).level, Level::Ok);

    // Forced on a Wayland session: the fix is to unset the variable.
    let forced = Env { cordial_x11: true, ..wayland.clone() };
    let c = session(&forced);
    assert_eq!(c.level, Level::Warn);
    assert!(c.what.contains("CORDIAL_X11") && c.fix.contains("Unset CORDIAL_X11"), "{c:?}");

    // A plain X11 session.
    let x11 = Env { display: Some(":0".into()), ..Env::default() };
    let c = session(&x11);
    assert_eq!(c.level, Level::Warn);
    assert!(c.fix.contains("Wayland"), "{c:?}");

    // A Wayland session that lost its socket variable is a different fix.
    let dropped = Env { display: Some(":0".into()), session_type: Some("wayland".into()), ..Env::default() };
    assert!(session(&dropped).what.contains("WAYLAND_DISPLAY is not set"));
}

#[test]
fn inside_gamescope_the_game_is_x11_whichever_way_wayland_display_is_set() {
    // Without --expose-wayland: set, and empty.
    let blank = Env {
        wayland_display: None,
        display: Some(":2".into()),
        session_type: Some("x11".into()),
        gamescope: Some("gamescope-0".into()),
        ..Env::default()
    };
    let c = session(&blank);
    assert_eq!(c.level, Level::Warn);
    assert!(c.what.contains("gamescope"), "{c:?}");

    // With it: a real socket that cannot host the subsurface.
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("gamescope-0"), "").unwrap();
    let exposed = Env {
        wayland_display: Some("gamescope-0".into()),
        runtime_dir: Some(dir.path().to_path_buf()),
        session_type: Some("wayland".into()),
        ..blank.clone()
    };
    let c = session(&exposed);
    assert_eq!(c.level, Level::Warn);
    assert!(c.what.contains("gamescope") && !c.what.contains("lost"), "{c:?}");
    assert!(NvidiaHost::read_with(&exposed, Path::new("/nonexistent"), Path::new("/nonexistent")).uses_x11);
}

#[test]
fn a_launcher_on_xwayland_does_not_make_the_game_x11() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("wayland-1"), "").unwrap();
    let env = Env { runtime_dir: Some(dir.path().to_path_buf()), gdk_backend: Some("x11".into()), ..wayland_env() };
    let c = session(&env);
    assert_eq!(c.level, Level::Ok, "{c:?}");
    assert!(c.what.contains("GDK_BACKEND=x11"), "{c:?}");
}

fn device(kind: Kind, vendor: u32, name: &str) -> Device {
    Device {
        vendor_id: vendor,
        device_id: 1,
        kind,
        name: name.into(),
        driver_name: Some("driver".into()),
        driver_info: None,
        driver_version: 1 << 22,
        api_version: (1 << 22) | (3 << 12),
        pci: None,
    }
}

#[test]
fn a_working_gpu_is_named_with_its_vendor_and_driver() {
    let devices = Ok(vec![device(Kind::Discrete, 0x10de, "RTX")]);
    let checks = vulkan_devices(Some(&devices), &[0x10de], false, &FlatpakGl::NotFlatpak);
    assert_eq!(checks.len(), 1);
    assert_eq!(checks[0].level, Level::Ok);
    assert!(checks[0].what.contains("RTX") && checks[0].what.contains("NVIDIA"), "{:?}", checks[0]);
}

/// The point of the probe: Vulkan "works" and it is the CPU.
#[test]
fn a_cpu_only_vulkan_is_a_warning_that_says_the_gpu_is_unused() {
    let devices = Ok(vec![device(Kind::Cpu, 0x10005, "llvmpipe (LLVM 19.1, 256 bits)")]);
    let with_gpu = vulkan_devices(Some(&devices), &[0x10de], false, &FlatpakGl::NotFlatpak);
    assert_eq!(with_gpu.len(), 1);
    assert_eq!(with_gpu[0].level, Level::Warn);
    assert!(with_gpu[0].what.contains("llvmpipe"), "{:?}", with_gpu[0]);
    assert!(with_gpu[0].fix.contains("NVIDIA GPU") && with_gpu[0].fix.contains("not being used"), "{:?}", with_gpu[0]);
    // Roblox does not render on the CPU Vulkan device (it logs "is emulated,
    // skipping" and takes OpenGL ES), so the line must not say it does.
    assert!(
        with_gpu[0].fix.contains("OpenGL ES") && !with_gpu[0].fix.contains("render in software"),
        "{:?}",
        with_gpu[0]
    );

    // With no GPU seen by the kernel, it does not claim one.
    let without = vulkan_devices(Some(&devices), &[], false, &FlatpakGl::NotFlatpak);
    assert!(!without[0].fix.contains("kernel reports"), "{:?}", without[0]);
}

#[test]
fn a_cpu_renderer_beside_a_real_gpu_is_only_a_note() {
    let devices =
        Ok(vec![device(Kind::Integrated, 0x8086, "Intel(R) Graphics"), device(Kind::Cpu, 0x10005, "llvmpipe")]);
    let checks = vulkan_devices(Some(&devices), &[0x8086], false, &FlatpakGl::NotFlatpak);
    assert!(checks.iter().all(|c| c.level != Level::Warn), "{checks:?}");
    assert!(checks.iter().any(|c| c.what.contains("Intel")));
}

#[test]
fn every_way_the_probe_can_fail_is_a_warning_with_a_fix() {
    for failure in [
        Failure::Instance(-9),
        Failure::Instance(-3),
        Failure::NoDevices,
        Failure::TimedOut,
        Failure::Crashed("the probe ended with signal: 11 (SIGSEGV)".into()),
    ] {
        let checks = vulkan_devices(Some(&Err(failure.clone())), &[], false, &FlatpakGl::NotFlatpak);
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].level, Level::Warn, "{failure:?}");
        assert!(!checks[0].fix.trim().is_empty(), "{failure:?} has no fix");
    }
    // No loader was already reported by the file check; here it is a note.
    let none = vulkan_devices(Some(&Err(Failure::NoLoader)), &[], false, &FlatpakGl::NotFlatpak);
    assert_eq!(none[0].level, Level::Info);
}

#[test]
fn a_flatpak_is_told_about_the_gl_extension_and_not_a_distro_package() {
    let checks = vulkan_devices(Some(&Err(Failure::Instance(-9))), &[], true, &FlatpakGl::NotFlatpak);
    assert!(checks[0].fix.contains("org.freedesktop.Platform.GL"), "{:?}", checks[0]);
    assert!(!checks[0].fix.contains("apt"), "{:?}", checks[0]);
}

fn nvidia_device(major: u32, minor: u32) -> Device {
    Device { driver_version: (major << 22) | (minor << 14), ..device(Kind::Discrete, 0x10de, "RTX") }
}

/// A Wayland session on a machine whose module is 580.82.09, in a Flatpak
/// that carries the matching extension and has modeset on: everything
/// passes. Each test spoils one thing.
fn good_host() -> NvidiaHost {
    NvidiaHost {
        in_flatpak: true,
        uses_x11: false,
        kernel_module: Some("580.82.09".into()),
        sandbox_extensions: vec!["580.82.09".into()],
        modeset: Some("Y\n".into()),
        forced: None,
    }
}

fn run(host: &NvidiaHost) -> Vec<Check> {
    nvidia_checks(&[nvidia_device(580, 82)], host)
}

#[test]
fn a_healthy_nvidia_machine_passes_every_line() {
    let checks = run(&good_host());
    assert_eq!(checks.len(), 3, "{checks:?}");
    assert!(checks.iter().all(|c| c.level == Level::Ok && c.fix.is_empty()), "{checks:?}");
}

#[test]
fn nothing_is_said_unless_a_device_is_nvidia() {
    let mut host = good_host();
    host.modeset = Some("N".into());
    host.sandbox_extensions.clear();
    assert!(nvidia_checks(&[device(Kind::Discrete, 0x1002, "Radeon")], &host).is_empty());
    assert!(nvidia_checks(&[device(Kind::Integrated, 0x8086, "Intel")], &host).is_empty());
    assert!(nvidia_checks(&[], &host).is_empty());
    // A CPU renderer carrying NVIDIA's vendor id is not an NVIDIA GPU.
    assert!(nvidia_checks(&[device(Kind::Cpu, 0x10de, "llvmpipe")], &host).is_empty());
    // The module being loaded is not the gate: a hybrid laptop on Intel.
    assert!(host.kernel_module.is_some());
    assert!(nvidia_checks(&[device(Kind::Integrated, 0x8086, "Intel")], &host).is_empty());
}

#[test]
fn the_reported_driver_series_warn_and_the_others_do_not() {
    for major in [535, 550] {
        let checks = nvidia_checks(&[nvidia_device(major, 1)], &good_host());
        assert_eq!(checks[0].level, Level::Warn, "{major}");
        assert!(checks[0].what.contains(&format!("series {major}")), "{:?}", checks[0]);
        assert!(checks[0].fix.contains("580") && checks[0].fix.contains("OpenGL ES"), "{:?}", checks[0]);
        assert!(checks[0].fix.contains("not been tried"), "must say it is untested: {:?}", checks[0]);
    }
    for major in [470, 545, 555, 570, 580, 595] {
        let checks = nvidia_checks(&[nvidia_device(major, 1)], &good_host());
        assert_eq!(checks[0].level, Level::Ok, "{major}: {:?}", checks[0]);
    }
    // A driver that reports no version is not read as a series.
    let none = nvidia_checks(&[nvidia_device(0, 0)], &good_host());
    assert_eq!(none[0].level, Level::Info, "{:?}", none[0]);
}

/// The minor wraps at 256 (535.309.01), so the line keys on the major and
/// never prints a packed minor it cannot trust.
#[test]
fn the_series_line_does_not_print_the_untrustworthy_packed_minor() {
    let checks = nvidia_checks(&[nvidia_device(535, 309 & 0xff)], &good_host());
    assert!(!checks[0].what.contains(&format!("535.{}", 309 & 0xff)), "{:?}", checks[0]);
}

#[test]
fn the_test_override_gates_any_gpu_as_nvidia_and_says_so() {
    let mut host = good_host();
    host.forced = nvidia::parse_override("0x10de@550.163.01");
    let intel = [Device { driver_version: 0, ..device(Kind::Integrated, 0x8086, "Intel") }];
    let checks = nvidia_checks(&intel, &host);
    assert_eq!(checks.len(), 3, "{checks:?}");
    assert_eq!(checks[0].level, Level::Warn, "{:?}", checks[0]);
    assert!(checks[0].what.contains("series 550") && checks[0].what.contains("test only"), "{:?}", checks[0]);
    // A CPU renderer is still not an NVIDIA GPU, forced or not.
    assert!(nvidia_checks(&[device(Kind::Cpu, 0x10005, "llvmpipe")], &host).is_empty());
}

#[test]
fn the_flatpak_extension_is_compared_with_the_host_and_says_what_it_could_not_see() {
    let line = |host: &NvidiaHost| run(host).remove(1);

    let mut host = good_host();
    host.sandbox_extensions = vec![];
    let c = line(&host);
    assert_eq!(c.level, Level::Warn);
    assert!(c.what.contains("580.82.09") && c.what.contains("no NVIDIA GL extension"), "{c:?}");
    assert!(c.fix.contains("flatpak update") && c.fix.contains("GL.nvidia-580-82-09"), "{c:?}");

    host.sandbox_extensions = vec!["550.163.01".into(), "535.183.01".into()];
    let c = line(&host);
    assert_eq!(c.level, Level::Warn);
    assert!(c.what.contains("550.163.01, 535.183.01"), "{c:?}");
    assert!(c.fix.contains("flatpak update"), "{c:?}");

    // Dashes or dots, it is the same version.
    host.sandbox_extensions = vec!["580.82.09".into()];
    assert_eq!(line(&host).level, Level::Ok);

    // In a sandbox that cannot see the module: unknown, not a mismatch.
    host.kernel_module = None;
    host.sandbox_extensions = vec![];
    let c = line(&host);
    assert_eq!(c.level, Level::Info);
    assert!(c.what.contains("not visible"), "{c:?}");

    // Outside a Flatpak there is no second copy to disagree.
    host.in_flatpak = false;
    let c = line(&host);
    assert_eq!(c.level, Level::Info);
    assert!(c.what.contains("not a Flatpak"), "{c:?}");
}

#[test]
fn modeset_warns_only_when_it_is_off_on_wayland_and_says_when_it_cannot_see() {
    let line = |host: &NvidiaHost| run(host).remove(2);
    let mut host = good_host();

    for off in ["N\n", "0"] {
        host.modeset = Some(off.into());
        let c = line(&host);
        assert_eq!(c.level, Level::Warn, "{off:?}");
        assert!(c.fix.contains("nvidia-drm.modeset=1") && c.fix.contains("595"), "{c:?}");
    }

    // On X11 it does not matter, so it is a note.
    host.uses_x11 = true;
    let c = line(&host);
    assert_eq!(c.level, Level::Info);
    assert!(c.fix.is_empty(), "{c:?}");
    host.uses_x11 = false;

    for on in ["Y\n", "1"] {
        host.modeset = Some(on.into());
        assert_eq!(line(&host).level, Level::Ok, "{on:?}");
    }

    // Unreadable (a Flatpak sandbox, or no nvidia_drm): not guessed at.
    host.modeset = None;
    let c = line(&host);
    assert_eq!(c.level, Level::Info);
    assert!(c.what.contains("not visible from here"), "{c:?}");

    host.modeset = Some("maybe".into());
    assert_eq!(line(&host).level, Level::Info);
}

/// The sysfs and sandbox reads, against directories a test made.
#[test]
fn the_host_is_read_from_the_paths_it_is_given() {
    let dir = tempfile::tempdir().unwrap();
    let gl = dir.path().join("GL");
    for name in ["default", "nvidia-580-82-09"] {
        std::fs::create_dir_all(gl.join(name)).unwrap();
    }
    let modeset = dir.path().join("modeset");
    std::fs::write(&modeset, "N\n").unwrap();
    let env = Env { in_flatpak: true, wayland_display: Some("wayland-0".into()), ..Env::default() };
    let host = NvidiaHost::read_with(&env, &gl, &modeset);
    assert_eq!(host.sandbox_extensions, vec!["580.82.09".to_string()]);
    assert_eq!(host.modeset.as_deref(), Some("N\n"));
    assert!(host.in_flatpak && !host.uses_x11);

    let gone = NvidiaHost::read_with(&env, &dir.path().join("none"), &dir.path().join("nope"));
    assert!(gone.sandbox_extensions.is_empty() && gone.modeset.is_none());
}

/// An NVIDIA GPU the kernel sees and Vulkan does not is where a Flatpak's
/// missing extension shows up, and no NVIDIA device exists to run the
/// NVIDIA checks on, so the CPU-only line carries the finding.
#[test]
fn a_cpu_only_vulkan_beside_an_nvidia_gpu_carries_the_extension_finding() {
    let devices = Ok(vec![device(Kind::Cpu, 0x10005, "llvmpipe")]);
    let mismatch = FlatpakGl::Missing { host: "580.82.09".into() };
    let c = vulkan_devices(Some(&devices), &[0x10de], true, &mismatch);
    assert!(c[0].fix.contains("flatpak update") && c[0].fix.contains("580.82.09"), "{:?}", c[0]);

    // A matching extension is not a cause, so it is not offered as one.
    let c = vulkan_devices(Some(&devices), &[0x10de], true, &FlatpakGl::Matches("580.82.09".into()));
    assert!(!c[0].fix.contains("flatpak update"), "{:?}", c[0]);
    assert!(c[0].fix.contains("docs/nvidia.md"), "{:?}", c[0]);

    // And nothing NVIDIA-shaped for a machine whose kernel GPU is not.
    let c = vulkan_devices(Some(&devices), &[0x8086], true, &mismatch);
    assert!(!c[0].fix.contains("flatpak update") && !c[0].fix.contains("nvidia.md"), "{:?}", c[0]);
}

#[test]
fn the_kernel_gpu_ids_are_read_as_hex() {
    assert_eq!(parse_hex("0x10de"), Some(0x10de));
    assert_eq!(parse_hex("8086"), Some(0x8086));
    assert_eq!(parse_hex("nonsense"), None);
}

#[test]
fn profile_locks_count_and_never_name() {
    let names: Vec<String> = ["alice", "bob", "carol"].map(String::from).to_vec();
    let none = profile_locks(&names, |_| false);
    assert_eq!(none.level, Level::Ok);
    let one = profile_locks(&names, |n| n == "bob");
    assert_eq!(one.level, Level::Info);
    assert!(one.what.starts_with("1 of 3"), "{}", one.what);
    let two = profile_locks(&names, |n| n != "carol");
    assert!(two.what.starts_with("2 of 3"), "{}", two.what);
    for c in [&none, &one, &two] {
        assert!(
            !["alice", "bob", "carol"].iter().any(|n| c.what.contains(n) || c.fix.contains(n)),
            "a profile name reached the output: {c:?}"
        );
    }
    assert_eq!(profile_locks(&[], |_| true).level, Level::Info);
}

#[test]
fn the_play_button_handler_is_read_from_the_default_section_only() {
    let text = "[Added Associations]\nx-scheme-handler/roblox-player=a.desktop\n\
                [Default Applications]\nx-scheme-handler/roblox-player=b.desktop;c.desktop;\n";
    assert_eq!(default_in(text, "x-scheme-handler/roblox-player").as_deref(), Some("b.desktop"));
    assert_eq!(default_in(text, "x-scheme-handler/roblox"), None);

    assert_eq!(handler_check(false, Some(DESKTOP_ID)).level, Level::Ok);
    let other = handler_check(false, Some("org.vinegarhq.Sober.desktop"));
    assert_eq!(other.level, Level::Warn);
    assert!(other.what.contains("Sober"), "{other:?}");
    assert_eq!(handler_check(false, None).level, Level::Warn);
    assert_eq!(handler_check(false, Some("")).level, Level::Warn);
}

#[test]
fn a_flatpak_is_not_told_that_nothing_opens_the_play_button() {
    let c = handler_check(true, None);
    assert_eq!(c.level, Level::Info, "{c:?}");
    assert!(c.fix.contains("xdg-mime default io.github.luohoa97.Cordial.desktop"), "{c:?}");
}

#[test]
fn a_locked_keyring_is_a_warning_that_names_the_file() {
    let locked = || Err("the desktop keyring is locked".to_string());
    let c = keyring_check("", locked);
    assert_eq!(c.level, Level::Warn, "{c:?}");
    assert!(c.what.contains("locked") && c.fix.contains("0600 file"), "{c:?}");
    let strict = keyring_check("keyring", locked);
    assert!(strict.fix.contains("not saved") && !strict.fix.contains("0600"), "{strict:?}");
    assert_eq!(keyring_check("auto", || Ok(())).level, Level::Ok);
    // Asked for the file: say so, and do not ask the bus anything.
    let file = keyring_check("file", || panic!("probed"));
    assert_eq!(file.level, Level::Info);
    // Either can have asked for it, so neither is blamed alone.
    for said in [&file.what, &strict.fix] {
        assert!(said.contains("Settings") && said.contains("CORDIAL_SECRET_STORE"), "{said}");
    }
}

#[test]
fn a_shared_filesystem_gets_one_disk_line() {
    let dir = tempfile::tempdir().unwrap();
    assert!(device_of(dir.path()).is_some());
    assert_eq!(device_of(&dir.path().join("a/b")), device_of(dir.path()));
    assert!(free_bytes(dir.path()).is_some());
}

#[test]
fn a_refused_web_sandbox_is_a_warning_that_says_what_to_use() {
    let refused = web_windows(true);
    assert_eq!(refused.level, Level::Warn);
    assert!(refused.fix.contains("Flatpak") && refused.fix.contains("Quick Sign-in"));
    assert_eq!(web_windows(false).level, Level::Ok);
}

#[test]
fn deno_is_never_worse_than_a_note() {
    // Whichever way this machine answers.
    assert!(matches!(deno().level, Level::Ok | Level::Info));
}

#[test]
fn the_verdict_counts_and_the_render_indents_the_fix() {
    let checks = [check(Level::Ok, "fine", ""), check(Level::Warn, "odd", "do this\nthen that")];
    let text = render(&checks);
    assert!(text.contains("ok    fine\n"), "{text}");
    assert!(text.contains("      do this\n      then that\n"), "{text}");
    assert!(text.trim_end().ends_with("1 warning; Roblox should still start."), "{text}");
    assert!(verdict(&[check(Level::Fail, "f", "x")]).contains("1 problem will stop"));
    assert!(verdict(&[]).starts_with("Nothing found"));
}

/// The whole list, on whatever machine runs the tests, with the child
/// process left out. Every warning and failure must say what to do.
#[test]
fn every_check_that_warns_or_fails_says_what_to_do() {
    let inputs = Inputs { gamemode: true, probe_vulkan: false };
    for c in machine(&inputs) {
        if matches!(c.level, Level::Warn | Level::Fail) {
            assert!(!c.fix.trim().is_empty(), "{:?} has no fix", c.what);
        }
    }
}

#[test]
fn vr_is_one_info_line_until_somebody_sets_it_up() {
    use crate::vr::{Chosen, Readiness, Runtime};
    let never =
        Readiness { quest_build: None, runtime: Chosen::Missing("none".into()), wivrn_server: None, sandboxed: false };
    let lines = vr(&never, false);
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].level, Level::Info);

    let wivrn = Runtime { id: "io.github.wivrn.wivrn".into(), name: "WiVRn".into(), manifest: "/x.json".into() };
    let entry = cordial_update::store::Entry {
        version: "2.740.0.927".into(),
        dir: "/b".into(),
        loaded_by: None,
        bytes: 0,
        complete: true,
        content_hash: None,
        signer: None,
        provenance: None,
        version_code: None,
        known_broken: false,
    };
    let set_up = Readiness {
        quest_build: Some(entry),
        runtime: Chosen::Manifest(wivrn),
        wivrn_server: Some(false),
        sandboxed: false,
    };
    let lines = vr(&set_up, true);
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert!(lines.iter().all(|c| c.level <= Level::Info), "VR is optional and must not fail the doctor");

    let gone =
        Readiness { quest_build: None, runtime: Chosen::Missing("gone".into()), wivrn_server: None, sandboxed: false };
    assert!(vr(&gone, true).iter().any(|c| c.level == Level::Warn));
}
