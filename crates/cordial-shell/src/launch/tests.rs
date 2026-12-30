/// For every test that adds to `STARTED`. [`stop_clients`] ends everything in
/// it, another test's client included, and one test asserts nothing live is left.
static SIGNALS: Mutex<()> = Mutex::new(());

#[test]
fn a_terminating_signal_stops_the_clients_this_process_started() {
    let _serial = SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
    let mut child = Command::new("sleep").arg("30").spawn().expect("sleep starts");
    remember_client(&child, false);
    assert!(stop_clients() >= 1);
    let status = child.wait().expect("sleep is reaped");
    assert_eq!(std::os::unix::process::ExitStatusExt::signal(&status), Some(libc::SIGTERM));
    // Reaped, so its pid is no longer ours to signal.
    assert_eq!(stop_clients(), 0);
}

/// Text a game or a driver prints need not be UTF-8, and a game whose output
/// nobody reads any more ends at its next write.
#[test]
fn a_line_that_is_not_utf_8_does_not_end_the_reading() {
    let tail = Tail::default();
    pump(&b"before\r\ncaf\xe9\nafter\n"[..], tail.clone(), 1, false);
    let lines = || -> Vec<String> {
        let tail = tail.lock().unwrap();
        tail.iter().map(|line| line.split_once(' ').unwrap().1.to_string()).collect()
    };
    for _ in 0..50 {
        if lines().len() == 3 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    assert_eq!(lines(), ["before", "caf\u{fffd}", "after"]);
}

/// A wrapper that keeps the game as its child: `sh` waits on `sleep`, as a
/// script without `exec` waits on `cordial-run`. Signalling the `sh` alone
/// left the `sleep` running; the group reaches it.
#[test]
fn a_wrapper_that_keeps_the_game_as_a_child_does_not_shield_it() {
    let _serial = SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
    use std::io::BufRead;
    let mut command = Command::new("sh");
    command.args(["-c", "sleep 30 & echo $!; wait"]).stdout(Stdio::piped());
    in_own_group(&mut command);
    let mut wrapper = command.spawn().expect("sh starts");
    let mut line = String::new();
    std::io::BufReader::new(wrapper.stdout.take().unwrap()).read_line(&mut line).unwrap();
    let game: u32 = line.trim().parse().expect("sh printed the sleep's pid");
    remember_client(&wrapper, true);
    assert!(stop_clients() >= 1);
    wrapper.wait().expect("sh is reaped");
    let gone = (0..50).any(|_| {
        let alive = std::fs::read_to_string(format!("/proc/{game}/stat"))
            .is_ok_and(|s| !s.rsplit_once(')').is_some_and(|(_, r)| r.trim_start().starts_with('Z')));
        if alive {
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        !alive
    });
    assert!(gone, "the wrapper's child {game} outlived the group signal");
}

#[test]
fn stat_lines_with_awkward_names_still_give_the_parent() {
    assert!(live_child_of("42 (a) b) S 7 42 42 0", 7));
    assert!(!live_child_of("42 (x) Z 7 42 42 0", 7));
    assert!(!live_child_of("42 (x) S 8 42 42 0", 7));
}

/// The layer branch in the install hints has to follow the Flatpak runtime.
/// GNOME 50 loads VulkanLayer 25.08; a runtime bump must revisit both.
#[test]
fn the_vulkan_layer_branch_follows_the_flatpak_runtime() {
    let manifest = include_str!("../../../../packaging/io.github.luohoa97.Cordial.yml");
    assert!(
        manifest.lines().any(|l| l.trim() == "runtime-version: '50'"),
        "the Flatpak runtime changed; update VULKAN_LAYER_BRANCH to the VulkanLayer \
         version it declares (flatpak info --show-metadata org.gnome.Platform//N)"
    );
    assert_eq!(VULKAN_LAYER_BRANCH, "25.08");
    assert!(vkbasalt_install_hint_for(true).ends_with(&format!("//{VULKAN_LAYER_BRANCH}")));
    assert!(mangohud_install_hint_for(true).ends_with(&format!("//{VULKAN_LAYER_BRANCH}")));
}

#[test]
fn a_detailed_log_reaches_the_client_only_while_it_is_on() {
    let filter = || {
        let mut command = Command::new("true");
        apply_detailed_log(&mut command);
        command.get_envs().any(|(k, v)| k == "CORDIAL_LOG" && v == Some(DETAILED_FILTER.as_ref()))
    };
    assert!(!filter());
    set_detailed_log(true);
    let on = filter();
    set_detailed_log(false);
    assert!(on && !filter());
}

#[test]
fn two_games_are_told_apart_and_keep_their_stamp() {
    assert_eq!(
        labelled("2026-12-22T16:40:21.303-05:00  INFO a: b", 2),
        "2026-12-22T16:40:21.303-05:00 [game 2]  INFO a: b"
    );
}

#[test]
fn a_session_line_is_replaced_rather_than_kept_or_dropped() {
    // These carry a signed-in user: they must not reach the crash page's
    // buffer, nor vanish silently.
    for line in [
        "  [cookies] roblox.com: saved 4 domain(s), 900 bytes to /home/x/cookies.json",
        "  [identity] signed in; saved to /home/x/identity.json (username 7 bytes)",
    ] {
        let marker = redact(line).expect(line);
        assert!(marker.contains("left out"), "{marker}");
        assert!(!marker.contains("roblox.com") && !marker.contains("/home/x"), "{marker}");
    }
    // And an ordinary line is untouched, or the page would show nothing
    // useful at all.
    assert!(redact("LOAD FAILED after 80us: dlopen failed").is_none());
}
use super::layers::{
    adb_install_hint_for, ensure_vkbasalt_config, find_mangohud_layer_in, find_vkbasalt_layer_in, host_install_hint,
    mangohud_install_hint_for, vkbasalt_install_hint_for, Distro, Layer, VKBASALT_TOGGLE_KEY, VULKAN_LAYER_BRANCH,
};
use super::rosemary::hand_over;
use super::*;

/// Serialises this file's process-wide environment. `CORDIAL_PROFILE_ROOT`
/// uses the shared `crate::PROFILE_ROOT_ENV` instead: two mutexes over one
/// variable serialise nothing.
static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn a_vpn_required_profile_whose_check_fails_refuses_before_the_loader_is_looked_for() {
    let _env_guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let _root_guard = crate::PROFILE_ROOT_ENV.lock().unwrap_or_else(|e| e.into_inner());

    let root = std::env::temp_dir().join("cordial-launch-gate-test");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("CORDIAL_PROFILE_ROOT", &root) };

    let claim = cordial_shell::profile::acquire("vpn-test").expect("a fresh profile is free");
    cordial_shell::network::save(
        claim.profile_dir(),
        &cordial_shell::network::NetworkConfig {
            mode: cordial_shell::network::Mode::VpnRequired,
            // `false` exits non-zero, so the requirement is unmet and no
            // tool need be installed.
            check: vec!["false".into()],
        },
    )
    .unwrap();

    let build = Build { apk: PathBuf::from("/nonexistent.apk"), lib_dir: PathBuf::from("/nonexistent") };
    let result =
        spawn(&build, claim, LaunchRequest { run_seconds: Some(1), join_url: None, secret_store: None, vr: None });

    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("CORDIAL_PROFILE_ROOT") };
    let _ = std::fs::remove_dir_all(&root);

    // The message names the gap, proving the refusal came before `spawn`
    // looked for `cordial-run`. A `match` because `Instance` has no `Debug`
    // for `expect_err`.
    let err = match result {
        Err(e) => e,
        Ok(_) => panic!("a vpn-required profile whose check fails must refuse to launch"),
    };
    assert!(err.contains("vpn-required"), "{err}");
    assert!(err.contains("check"), "{err}");
}

#[test]
fn the_shell_actually_hands_vkbasalt_env_to_the_client() {
    // The one test that the switch in `shell.json` reaches the client's
    // environment through `spawn`. A stub `cordial-run` on `PATH` stands in
    // for the engine.
    let _serial = SIGNALS.lock().unwrap_or_else(|e| e.into_inner());
    let _env_guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let _root_guard = crate::PROFILE_ROOT_ENV.lock().unwrap_or_else(|e| e.into_inner());

    let root = std::env::temp_dir().join("cordial-vkbasalt-env-test");
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();

    // A fake layer for `vkbasalt_layer()`. `vulkan_implicit_layer_dirs`
    // joins `vulkan/implicit_layer.d` straight onto each `XDG_DATA_DIRS`
    // entry, so no `share/`.
    let layer_dir = root.join("vulkan/implicit_layer.d");
    std::fs::create_dir_all(&layer_dir).unwrap();
    std::fs::write(layer_dir.join("vkBasalt.json"), "{}").unwrap();

    let bin_dir = root.join("bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    let capture = root.join("captured-env");
    std::fs::write(bin_dir.join(LOADER), format!("#!/bin/sh\nenv > {}\n", capture.display())).unwrap();
    std::fs::set_permissions(bin_dir.join(LOADER), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();

    let profile_root = root.join("profiles");
    std::fs::create_dir_all(&profile_root).unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("CORDIAL_PROFILE_ROOT", &profile_root);
        std::env::set_var("XDG_DATA_DIRS", &root);
    }
    let shell_config_path = root.join("shell.json");
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("CORDIAL_SHELL_CONFIG", &shell_config_path) };
    shell_config::save(&shell_config_path, &crate::shell_config::ShellConfig { vkbasalt: true, ..Default::default() })
        .unwrap();

    let old_path = std::env::var_os("PATH").unwrap_or_default();
    let mut dirs = vec![bin_dir.clone()];
    dirs.extend(std::env::split_paths(&old_path));
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("PATH", std::env::join_paths(dirs).unwrap()) };

    let claim = cordial_shell::profile::acquire("vkbasalt-env-test").expect("a fresh profile is free");
    let build = Build { apk: PathBuf::from("/nonexistent.apk"), lib_dir: PathBuf::from("/nonexistent") };
    let result =
        spawn(&build, claim, LaunchRequest { run_seconds: Some(1), join_url: None, secret_store: None, vr: None });

    let mut instance = result.expect("the stub loader must be found and spawned");
    let _ = instance.child.wait();

    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("PATH", &old_path);
        std::env::remove_var("CORDIAL_PROFILE_ROOT");
        std::env::remove_var("CORDIAL_SHELL_CONFIG");
        std::env::remove_var("XDG_DATA_DIRS");
    }

    let captured = std::fs::read_to_string(&capture)
        .unwrap_or_else(|e| panic!("the stub never ran or never wrote {}: {e}", capture.display()));

    assert!(captured.contains("ENABLE_VKBASALT=1"), "{captured}");
    let config_line = captured
        .lines()
        .find(|l| l.starts_with("VKBASALT_CONFIG_FILE="))
        .unwrap_or_else(|| panic!("no VKBASALT_CONFIG_FILE in:\n{captured}"))
        .to_string();
    assert!(config_line.ends_with("vkBasalt.conf"), "{config_line}");
    // The config the client was pointed at exists; checked before `root` is
    // removed.
    let path_str = config_line.trim_start_matches("VKBASALT_CONFIG_FILE=");
    assert!(Path::new(path_str).is_file(), "{path_str} was never written");

    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_loader_is_looked_for_beside_the_launcher_first() {
    // The test binary is in target/debug/deps, so this asserts the shape of
    // the answer, not a hit.
    match loader_path() {
        Ok(p) => assert!(p.ends_with(LOADER), "{}", p.display()),
        Err(e) => assert!(e.contains("broken installation"), "{e}"),
    }
}

fn build(lib_dir: &str, apk: &str) -> Build {
    Build { lib_dir: lib_dir.into(), apk: apk.into() }
}

#[test]
fn the_quoted_command_line_is_one_someone_could_retype() {
    // It is shown when the client dies at once, which is the moment a user
    // most needs to be able to run the same thing in a terminal and read
    // what it printed.
    let line = describe(
        Path::new("/app/bin/cordial-run"),
        &build("/home/a/.cache/cordial/lib/x86_64", "/home/a/my apks/base.apk"),
        "600",
        "alt 2",
        None,
        false,
    );
    assert!(line.contains("--lib-dir /home/a/.cache/cordial/lib/x86_64"), "{line}");
    assert!(line.contains("--apk '/home/a/my apks/base.apk'"), "{line}");
    assert!(line.contains("--run 600 --profile 'alt 2'"), "{line}");
    assert!(!line.contains("--join-url"), "no link means no argument at all: {line}");
}

#[test]
fn a_queued_link_is_passed_as_join_url_and_shows_up_in_the_quoted_command() {
    // The contract with `cordial-runtime`, a string in two crates.
    let line = describe(
        Path::new("/app/bin/cordial-run"),
        &build("/lib/x86_64", "/base.apk"),
        "0",
        "default",
        Some("roblox://experiences/start?placeId=1818&linkCode=S3CRET"),
        false,
    );
    assert!(line.contains("--join-url 'roblox://experiences/start?placeId=1818'"), "{line}");
    assert!(!line.contains("S3CRET"), "{line}");
}

#[test]
fn a_vr_launch_quotes_the_translator_and_the_app_bridge_instead_of_game_activity() {
    let line = describe(
        Path::new("/app/bin/cordial-run"),
        &build("/c/builds/arm64-v8a/2.740.0.927", "/c/builds/arm64-v8a/2.740.0.927/base.apk"),
        "0",
        "default",
        None,
        true,
    );
    assert!(line.contains("--guest-arm64 --app-bridge"), "{line}");
    assert!(!line.contains("--game-activity"), "{line}");
}

#[test]
fn routed_launch_pins_the_backend_selected_during_lookup() {
    // Given commands for auto selections that resolved differently.
    for (store, expected) in [(Store::Keyring, "keyring"), (Store::File, "file")] {
        let mut command = Command::new("cordial-run");

        // When routing pins the selected store for the child.
        pin_secret_store(&mut command, Some(store));

        // Then a fresh runtime cannot make a different automatic choice.
        let value = command
            .get_envs()
            .find(|(name, _)| *name == "CORDIAL_SECRET_STORE")
            .and_then(|(_, value)| value)
            .and_then(|value| value.to_str());
        assert_eq!(value, Some(expected));
    }
}

#[test]
fn a_chosen_graphics_card_is_passed_and_automatic_passes_nothing() {
    let passed = |gpu: Option<&str>, vr| {
        let config = shell_config::ShellConfig { gpu: gpu.map(String::from), ..Default::default() };
        let mut command = Command::new("cordial-run");
        apply_client_settings(&mut command, &config, vr);
        let set: Vec<_> = command
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_string(), v?.to_str()?.to_string())))
            .filter(|(k, _)| ["CORDIAL_GPU", "DRI_PRIME", "MESA_VK_DEVICE_SELECT"].contains(&k.as_str()))
            .collect();
        set
    };
    assert_eq!(passed(None, false), []);
    assert_eq!(
        passed(Some("10de:2882@0000:01:00.0"), false),
        [("CORDIAL_GPU".to_string(), "10de:2882@0000:01:00.0".to_string())]
    );
    // The headset's runtime picks the card in VR.
    assert_eq!(passed(Some("10de:2882@0000:01:00.0"), true), []);
}

#[test]
fn frame_spacing_is_passed_only_when_off_and_never_over_the_users_own_variable() {
    let passed = |frame_spacing| {
        let config = shell_config::ShellConfig { frame_spacing, ..Default::default() };
        let mut command = Command::new("cordial-run");
        apply_client_settings(&mut command, &config, false);
        command.get_envs().find(|(k, _)| *k == "CORDIAL_FRAME_SPACING").and_then(|(_, v)| v.map(|v| v.to_owned()))
    };
    // SAFETY: no other test in this crate reads or writes this variable.
    unsafe { std::env::remove_var("CORDIAL_FRAME_SPACING") };
    assert_eq!(passed(true), None);
    assert_eq!(passed(false), Some("0".into()));
    // SAFETY: as above.
    unsafe { std::env::set_var("CORDIAL_FRAME_SPACING", "4") };
    assert_eq!(passed(false), None, "the inherited value is left to reach the client");
    // SAFETY: as above.
    unsafe { std::env::remove_var("CORDIAL_FRAME_SPACING") };
}

#[test]
fn a_launch_from_the_shell_carries_no_timer() {
    // Not to be "fixed" with a sensible number: a timer ends sessions
    // mid-game and leaves windowless clients. `cordial-run` reads zero as
    // no timer.
    assert_eq!(DEFAULT_RUN_SECONDS, 0, "the launcher must not impose a session length");
}

#[test]
fn the_mangohud_hint_names_one_package_and_it_matches_how_cordial_was_installed() {
    // The two installs cannot see each other's layer, so the hint must name
    // only one.
    let hint = mangohud_install_hint_for(true);
    assert!(hint.contains("flatpak install"), "{hint}");
    assert!(!hint.contains("dnf install"), "{hint}");
    let fedora = Distro::parse("ID=fedora\nVARIANT_ID=workstation\n");
    let hint = host_install_hint(&fedora, Layer::MangoHud);
    {
        assert!(hint.contains("dnf install"), "{hint}");
        // Naming neither route is safe; offering the wrong one is the
        // failure.
        assert!(!hint.contains("flatpak install"), "{hint}");
    }
}

#[test]
fn the_mangohud_layer_is_found_by_prefix_and_not_by_an_exact_filename() {
    // Upstream's file name varies by version and architecture, so it is
    // matched by prefix.
    let root = std::env::temp_dir().join("cordial-mangohud-detect/implicit_layer.d");
    let _ = std::fs::remove_dir_all(root.parent().expect("has a parent"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("VkLayer_MESA_device_select.json"), "{}").unwrap();

    assert!(
        find_mangohud_layer_in(std::slice::from_ref(&root)).is_none(),
        "an unrelated implicit layer must not read as MangoHUD"
    );

    std::fs::write(root.join("MangoHud.x86_64.json"), "{}").unwrap();
    let found = find_mangohud_layer_in(std::slice::from_ref(&root)).expect("the layer is there now");
    assert!(found.ends_with("MangoHud.x86_64.json"), "{}", found.display());

    // A directory that does not exist is the ordinary case rather than an
    // error: most of the Vulkan loader's search path is absent on any given
    // machine, and one missing entry must not stop the scan.
    let missing = root.join("nowhere");
    assert!(find_mangohud_layer_in(&[missing, root.clone()]).is_some());

    let _ = std::fs::remove_dir_all(root.parent().expect("has a parent"));
}

#[test]
fn the_vkbasalt_hint_names_one_package_and_it_matches_how_cordial_was_installed() {
    // Same failure mode `the_mangohud_hint_names_one_package...` guards
    // against, for the same two packages that cannot see each other.
    let hint = vkbasalt_install_hint_for(true);
    assert!(hint.contains("flatpak install"), "{hint}");
    assert!(!hint.contains("dnf install"), "{hint}");
    let fedora = Distro::parse("ID=fedora\nVARIANT_ID=workstation\n");
    let hint = host_install_hint(&fedora, Layer::VkBasalt);
    assert!(hint.contains("dnf install vkBasalt"), "{hint}");
    assert!(!hint.contains("flatpak install"), "{hint}");
}

#[test]
fn the_host_hint_follows_the_distribution() {
    let cases = [
        ("ID=arch\n", "pacman -S vkbasalt"),
        ("ID=cachyos\nID_LIKE=arch\n", "pacman -S vkbasalt"),
        ("ID=ubuntu\nID_LIKE=debian\n", "apt install vkbasalt"),
        ("ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n", "apt install vkbasalt"),
        ("ID=\"opensuse-tumbleweed\"\nID_LIKE=\"opensuse suse\"\n", "zypper install vkbasalt"),
        ("ID=nixos\n", "pkgs.vkbasalt"),
        ("ID=bluefin\nID_LIKE=\"fedora\"\nVARIANT_ID=bluefin-dx\n", "rpm-ostree install vkBasalt"),
        ("ID=fedora\nVARIANT_ID=silverblue\n", "rpm-ostree install vkBasalt"),
        ("ID=gentoo\n", "from your distribution"),
        ("", "from your distribution"),
    ];
    for (os_release, want) in cases {
        let hint = host_install_hint(&Distro::parse(os_release), Layer::VkBasalt);
        assert!(hint.contains(want), "{os_release:?} gave {hint:?}, wanted {want:?}");
    }
}

#[test]
fn the_vkbasalt_layer_is_found_by_prefix_and_not_by_an_exact_filename() {
    // Fedora installs `vkBasalt.json`; the prefix match must hold across
    // distributions.
    let root = std::env::temp_dir().join("cordial-vkbasalt-detect/implicit_layer.d");
    let _ = std::fs::remove_dir_all(root.parent().expect("has a parent"));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("VkLayer_MESA_device_select.json"), "{}").unwrap();

    assert!(
        find_vkbasalt_layer_in(std::slice::from_ref(&root)).is_none(),
        "an unrelated implicit layer must not read as vkBasalt"
    );

    std::fs::write(root.join("vkBasalt.json"), "{}").unwrap();
    let found = find_vkbasalt_layer_in(std::slice::from_ref(&root)).expect("the layer is there now");
    assert!(found.ends_with("vkBasalt.json"), "{}", found.display());

    let missing = root.join("nowhere");
    assert!(find_vkbasalt_layer_in(&[missing, root.clone()]).is_some());

    let _ = std::fs::remove_dir_all(root.parent().expect("has a parent"));
}

#[test]
fn vkbasalt_toggle_key_is_not_a_key_roblox_chat_uses() {
    // `Home`, upstream's default, is a Roblox chat key and vkBasalt polls
    // the keyboard globally, so typing in chat would toggle the effect.
    assert_ne!(VKBASALT_TOGGLE_KEY, "Home");
    assert_eq!(VKBASALT_TOGGLE_KEY, "Scroll_Lock");
}

#[test]
fn the_generated_vkbasalt_config_is_never_overwritten() {
    // The whole point of `ensure_vkbasalt_config`: a user who has edited
    // their config must not have it silently replaced the next time the
    // switch happens to be read at launch.
    let dir = std::env::temp_dir().join("cordial-vkbasalt-config-test");
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("vkBasalt.conf");

    ensure_vkbasalt_config(&path).expect("first write succeeds");
    let generated = std::fs::read_to_string(&path).unwrap();
    assert!(generated.contains("effects = cas:smaa"));
    assert!(generated.contains(VKBASALT_TOGGLE_KEY));

    std::fs::write(&path, "# a user's own config\neffects = fxaa\n").unwrap();
    ensure_vkbasalt_config(&path).expect("second call must not fail");
    let after = std::fs::read_to_string(&path).unwrap();
    assert_eq!(after, "# a user's own config\neffects = fxaa\n", "the user's edit must survive");

    let _ = std::fs::remove_dir_all(&dir);
}

/// Everything Play does, minus the click. `#[ignore]` because it starts the
/// real engine; it skips when there is no Roblox build.
///
///     cargo test --release --bin cordial-shell -- --ignored --nocapture
#[test]
#[ignore = "starts the real engine; needs a Roblox build"]
fn a_launch_really_starts_the_client() {
    use crate::install;
    use cordial_shell::profile;

    // The test binary is not beside `cordial-run`, so reach it through the
    // `PATH` fallback rather than teaching the lookup about test layouts.
    if let Ok(exe) = std::env::current_exe()
        && let Some(release) = exe.parent().and_then(|p| p.parent())
    {
        let path = std::env::var_os("PATH").unwrap_or_default();
        let mut dirs = vec![release.to_path_buf()];
        dirs.extend(std::env::split_paths(&path));
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::set_var("PATH", std::env::join_paths(dirs).unwrap()) };
    }

    // The cache, not `temp_dir`: the engine writes hundreds of megabytes
    // into the profile and `/tmp` may be tmpfs.
    let root = std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        .join("cordial-shell-launch-e2e");
    let _ = std::fs::remove_dir_all(&root);
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("CORDIAL_PROFILE_ROOT", &root) };

    let build = match profile::dir("e2e").map_err(install::NotFound::Unusable).and_then(|d| install::resolve(&d)) {
        Ok(build) => build,
        Err(e) => {
            println!("no Roblox build on this machine, nothing to prove: {e:?}");
            return;
        }
    };
    println!("build: {} + {}", build.apk.display(), build.lib_dir.display());

    let claim = profile::acquire("e2e").expect("a fresh profile is free");
    let profile_dir = claim.profile_dir().to_path_buf();
    let mut instance =
        spawn(&build, claim, LaunchRequest { run_seconds: Some(40), join_url: None, secret_store: None, vr: None })
            .expect("the client starts");

    // The lock has to have moved to the child. Checked while it is running,
    // because that is the only moment the answer can be wrong.
    std::thread::sleep(std::time::Duration::from_secs(2));
    assert!(profile::acquire("e2e").is_err(), "the spawned instance must hold the profile the launcher claimed");

    // Long enough for the engine to load and log, which shows
    // `CORDIAL_FILES_DIR` took and it is not writing into the shared
    // default.
    std::thread::sleep(std::time::Duration::from_secs(25));
    // `try_wait` directly: there is no GLib child watch here, so this is
    // the only reaper (see `Instance::pid`).
    assert!(
        instance.child.try_wait().expect("waiting on the client works").is_none(),
        "the client must still be up after 27 seconds"
    );

    let logs = profile_dir.join("data/files/appData/logs");
    let wrote = std::fs::read_dir(&logs).map(|d| d.count()).unwrap_or(0);
    assert!(wrote > 0, "the engine wrote nothing to {}", logs.display());
    println!("engine wrote {wrote} log file(s) into {}", logs.display());

    instance.child.kill().ok();
    instance.child.wait().ok();
    let _ = std::fs::remove_dir_all(&root);
}

/// The launcher can quit while the game runs, so the game must hold the
/// macOS build itself.
#[test]
fn a_macos_build_stays_in_use_until_the_game_that_was_handed_it_ends() {
    use cordial_update::mac::install;
    let root = std::env::temp_dir().join(format!("cordial-macos-in-use-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let upload = "version-aaaaaaaaaaaaaaaa";
    let app = root.join(upload).join("RobloxPlayer.app");
    std::fs::create_dir_all(&app).unwrap();

    let held = install::hold_in_use(&app).unwrap();
    let mut game = Command::new("sleep");
    game.arg("60");
    hand_over(&mut game, &held);
    let mut game = game.spawn().unwrap();
    drop(held);
    let refused = install::remove(&root, upload);
    game.kill().unwrap();
    game.wait().unwrap();
    assert_eq!(refused.unwrap_err().kind(), std::io::ErrorKind::WouldBlock);

    // Another test starting a process holds a copy until that one execs.
    let freed = (0..100).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(20));
        install::remove(&root, upload).is_ok()
    });
    assert!(freed, "the build is free once the game has ended");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_adb_hint_names_each_distributions_package() {
    for (release, want) in [
        ("ID=fedora\n", "dnf install android-tools"),
        ("ID=kinoite\nID_LIKE=fedora\n", "rpm-ostree install android-tools"),
        ("ID=arch\n", "pacman -S android-tools"),
        ("ID=ubuntu\nID_LIKE=debian\n", "apt install adb"),
        ("ID=\"opensuse-tumbleweed\"\nID_LIKE=\"opensuse suse\"\n", "zypper install android-tools"),
    ] {
        let hint = adb_install_hint_for(&Distro::parse(release));
        assert!(hint.contains(want), "{release:?}: {hint}");
    }
}
