use super::start_game::{
    activate_roblox, exit_presentation, start_attempt, Attempt, ExitPresentation, LaunchLifecycle, Outcome,
};
use super::*;
use crate::install;
use std::cell::Cell;
use std::os::unix::fs::PermissionsExt;

static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Draw every visible window and hide it, before a test that opened one returns.
/// GTK rasterises icons on unjoined worker threads, and exiting under one
/// segfaults after "ok" (#205). Hidden, because Weston sends no frames to a
/// covered window and "Set up Roblox" can open under its larger parent: waiting
/// for it there, as `gtk::test_widget_wait_for_draw` does, never ended (#542).
pub(super) fn draw_windows() {
    let context = glib::MainContext::default();
    // Or the last wait below could sleep past its limit.
    let wake = glib::timeout_add_local(Duration::from_millis(100), || glib::ControlFlow::Continue);
    let limit = std::time::Instant::now() + Duration::from_secs(20);
    let mut waiting: Vec<_> = gtk::Window::list_toplevels()
        .into_iter()
        .map(|window| {
            let drawn = Rc::new(Cell::new(false));
            window.add_tick_callback({
                let drawn = drawn.clone();
                move |_, _| {
                    drawn.set(true);
                    glib::ControlFlow::Break
                }
            });
            (window, drawn)
        })
        .collect();
    loop {
        waiting.retain(|(window, drawn)| {
            if drawn.get() {
                window.set_visible(false);
            }
            window.is_visible()
        });
        if waiting.is_empty() {
            break;
        }
        assert!(std::time::Instant::now() < limit, "not drawn in 20 s: {waiting:?}");
        context.iteration(true);
    }
    wake.remove();
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn a_window_under_another_is_drawn_too() {
    // Given a moving window that another one covers, so that its next frame never comes.
    adw::init().unwrap();
    let wait = |ms| glib::MainContext::default().block_on(glib::timeout_future(Duration::from_millis(ms)));
    let covered = gtk::Window::new();
    covered.add_tick_callback(|window, _| {
        window.queue_draw();
        glib::ControlFlow::Continue
    });
    covered.present();
    wait(500);
    let cover = gtk::Window::new();
    cover.fullscreen();
    cover.present();
    wait(500);
    // When the windows are drawn, then that ends.
    draw_windows();
}

#[test]
#[ignore = "requires a GTK display; run alone"]
fn a_window_closed_before_it_is_drawn_is_not_waited_for() {
    // Given a window that closes before its next frame, as a progress window can.
    adw::init().unwrap();
    let window = gtk::Window::new();
    window.present();
    let closing = window.clone();
    glib::idle_add_local_full(glib::Priority::HIGH, move || {
        closing.close();
        glib::ControlFlow::Break
    });
    // When the windows are drawn, then that ends.
    draw_windows();
    assert!(!window.is_visible());
}

/// A build a launch accepts: complete, in a store under `root` and recorded as
/// signed by a trusted certificate. Without it every launch ends at "no Roblox
/// build" and a test expecting no client passes vacuously.
fn file_a_build(root: &std::path::Path) {
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("XDG_DATA_HOME", root.join("data")) };
    let entry = cordial_update::store::entry_dir("2.700.0.1").unwrap();
    std::fs::create_dir_all(&entry).unwrap();
    std::fs::write(entry.join(install::LIBRARY), []).unwrap();
    std::fs::write(entry.join(cordial_update::install::BASE_APK), []).unwrap();
    let trusted = cordial_update::apk_signature::pinned();
    cordial_update::store::record_signer(&entry, &trusted[0]).unwrap();
}

#[test]
fn exit_ui_preserves_crashes_visible_picker_other_clients_and_pending_lookup() {
    // Given every reason the shell must remain available after a child exits.
    let cases = [
        (true, 0, false, false, ExitPresentation::Crash),
        (false, 0, true, false, ExitPresentation::Keep),
        (false, 1, false, false, ExitPresentation::Keep),
        (false, 0, false, true, ExitPresentation::Keep),
    ];

    // When the exit presentation is selected.
    for (crashed, remaining, visible, pending, expected) in cases {
        // Then each reason prevents hidden-launcher teardown.
        assert_eq!(exit_presentation(crashed, remaining, visible, pending), expected);
    }
    assert_eq!(exit_presentation(false, 0, false, false), ExitPresentation::Close);
}

#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn automatic_browser_launch_starts_and_last_clean_client_closes_hidden_launcher() {
    // Given a hidden production shell and a real child watched by GLib.
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let _profile_root = crate::PROFILE_ROOT_ENV.lock().unwrap_or_else(|e| e.into_inner());
    adw::init().unwrap();
    let root = tempfile::tempdir().unwrap();
    let loader = root.path().join("cordial-run");
    let launched_args = root.path().join("launched-args");
    std::fs::write(&loader, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\nexit 0\n", launched_args.display()))
        .unwrap();
    std::fs::set_permissions(&loader, std::fs::Permissions::from_mode(0o755)).unwrap();
    file_a_build(root.path());

    let old_path = std::env::var_os("PATH");
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("PATH", root.path());
        std::env::set_var("CORDIAL_PROFILE_ROOT", root.path().join("profiles"));
    }

    let app = adw::Application::builder()
        .application_id("org.cordial.BrowserLifecycleTest")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    let shell_config = ShellConfig {
        // The filed build is older than any real one, so the shell would look online.
        automatic_updates: cordial_update::settings::Automatic::Manual,
        profile: "clean-exit".into(),
        ..Default::default()
    };
    let config = Rc::new(RefCell::new(shell_config));
    let config_path = Rc::new(root.path().join("shell.json"));
    let requested = "roblox-player:1+launchmode:play+placelauncherurl:x";

    let started = Rc::new(Cell::new(false));
    {
        let config = config.clone();
        let config_path = config_path.clone();
        let started = started.clone();
        app.connect_activate(move |app| {
            let shell = build(app, config.clone(), config_path.clone(), false);
            shell.join.queue(requested.into());
            started.set(WidgetExt::activate_action(&shell.window, "win.launch", None).is_ok());
        });
    }
    let timed_out = Rc::new(Cell::new(false));
    let timeout = {
        let app = app.clone();
        let timed_out = timed_out.clone();
        glib::timeout_add_local_once(Duration::from_secs(3), move || {
            timed_out.set(true);
            app.quit();
        })
    };

    // When automatic account selection invokes the normal launch action.
    app.run_with_args(&["cordial-browser-lifecycle-test"]);

    if !timed_out.get() {
        timeout.remove();
    }
    match old_path {
        // SAFETY: test only, see ADR-036.
        Some(path) => unsafe { std::env::set_var("PATH", path) },
        // SAFETY: test only, see ADR-036.
        None => unsafe { std::env::remove_var("PATH") },
    }
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("CORDIAL_PROFILE_ROOT") };

    // Then the join reached the child and its clean exit did not strand the shell.
    assert!(started.get());
    assert!(!timed_out.get(), "clean child exit left its hidden launcher registered");
    let args = std::fs::read_to_string(launched_args).unwrap();
    assert!(args.lines().any(|line| line == "--join-url"), "{args}");
    assert!(args.lines().any(|line| line == requested), "{args}");
}

/// The first widget under `from`, or `from` itself, that is `wanted`.
fn find(from: &gtk::Widget, wanted: &dyn Fn(&gtk::Widget) -> bool) -> Option<gtk::Widget> {
    if wanted(from) {
        return Some(from.clone());
    }
    let children = std::iter::successors(from.first_child(), |child| child.next_sibling());
    children.into_iter().find_map(|child| find(&child, wanted))
}

#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn a_waiting_link_is_joined_by_play_and_left_waiting_by_home() {
    // Given the shell in a layout where Play is for the game on the page.
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let _profile_root = crate::PROFILE_ROOT_ENV.lock().unwrap_or_else(|e| e.into_inner());
    // To read back what a screen reader is told.
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("GTK_A11Y", "test") };
    adw::init().unwrap();
    let root = tempfile::tempdir().unwrap();
    let loader = root.path().join("cordial-run");
    let launched_args = root.path().join("launched-args");
    std::fs::write(&loader, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > {}\nexit 0\n", launched_args.display()))
        .unwrap();
    std::fs::set_permissions(&loader, std::fs::Permissions::from_mode(0o755)).unwrap();
    file_a_build(root.path());
    let old_path = std::env::var_os("PATH");
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("PATH", root.path());
        std::env::set_var("CORDIAL_PROFILE_ROOT", root.path().join("profiles"));
    }
    let dir = profile::dir("layouts").unwrap();
    std::fs::create_dir_all(&dir).unwrap();
    // The check passes only during a press, which launches, so that nothing is ever
    // asked of Roblox.
    let vpn_up = root.path().join("vpn-up");
    let refuses = cordial_shell::network::NetworkConfig {
        mode: cordial_shell::network::Mode::VpnRequired,
        check: vec!["/usr/bin/test".into(), "-e".into(), vpn_up.display().to_string()],
    };
    cordial_shell::network::save(&dir, &refuses).unwrap();
    let played = cordial_host_core::play_history::Played { universe: 1, place: 111, ..Default::default() };
    cordial_host_core::play_history::add(&dir, played).unwrap();
    let app = adw::Application::builder()
        .application_id("org.cordial.WaitingLinkTest")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gtk::gio::Cancellable>).unwrap();
    let mut shell_config = ShellConfig::default();
    shell_config.automatic_updates = cordial_update::settings::Automatic::Manual;
    shell_config.profile = "layouts".into();
    shell_config.launcher_layout = crate::shell_config::LauncherLayout::Sidebar;
    let config = Rc::new(RefCell::new(shell_config));
    let shell = build(&app, config, Rc::new(root.path().join("shell.json")), false);
    shell.present();
    let wait = |ms| glib::MainContext::default().block_on(glib::timeout_future(Duration::from_millis(ms)));
    wait(700);
    let page = find(shell.window.upcast_ref(), &|w| w.is::<crate::landing::Page>())
        .and_downcast::<crate::landing::Page>()
        .unwrap();
    let home = find(page.upcast_ref(), &|w| w.has_css_class("landing-home")).and_downcast::<gtk::Button>().unwrap();
    assert!(home.is_mapped(), "not in the sidebar layout");
    let described = || gtk::test_accessible_has_relation(page.first_focus(), gtk::AccessibleRelation::DescribedBy);
    let launched = || {
        for _ in 0..50 {
            wait(100);
            if launched_args.exists() {
                break;
            }
        }
        // And gone again, with the profile free.
        wait(500);
        let args = std::fs::read_to_string(&launched_args).expect("nothing was launched");
        std::fs::remove_file(&launched_args).unwrap();
        args
    };
    let press = |button: &gtk::Button| {
        std::fs::write(&vpn_up, "").unwrap();
        button.emit_clicked();
        std::fs::remove_file(&vpn_up).unwrap();
    };
    let requested = "roblox-player:1+launchmode:play+placelauncherurl:x";
    assert!(described());

    // When a link waits and Play is pressed, then the link is what starts.
    shell.join.queue(requested.into());
    assert!(!described(), "Play still names the game on the page");
    press(page.first_focus());
    let args = launched();
    assert!(args.lines().any(|line| line == requested), "{args}");
    assert!(described());

    // When a link waits and Home is pressed, then Roblox starts without it.
    shell.join.queue(requested.into());
    press(&home);
    let args = launched();
    assert!(!args.lines().any(|line| line == "--join-url"), "{args}");
    assert_eq!(shell.join.peek().as_deref(), Some(requested));

    // When another layout is chosen, then the page has it with Settings still open.
    WidgetExt::activate_action(&shell.window, "win.settings", Some(&"general".to_variant())).unwrap();
    wait(700);
    let row = find(shell.window.upcast_ref(), &|w| w.widget_name() == "launcher_layout");
    let row = row.and_downcast::<adw::ComboRow>().expect("Settings did not open");
    assert!(home.is_mapped());
    row.set_selected(0);
    wait(300);
    assert!(row.is_mapped(), "Settings closed");
    assert!(!home.is_mapped(), "still in the sidebar layout");

    match old_path {
        // SAFETY: test only, see ADR-036.
        Some(path) => unsafe { std::env::set_var("PATH", path) },
        // SAFETY: test only, see ADR-036.
        None => unsafe { std::env::remove_var("PATH") },
    }
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("CORDIAL_PROFILE_ROOT") };
    draw_windows();
    shell.window.close();
}

#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn manual_launch_entry_invalidates_lookup_without_consuming_join() {
    // Given a hidden shell with a browser lookup represented by its checking banner.
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let _profile_root = crate::PROFILE_ROOT_ENV.lock().unwrap_or_else(|e| e.into_inner());
    adw::init().unwrap();
    let root = tempfile::tempdir().unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("CORDIAL_PROFILE_ROOT", root.path().join("profiles")) };
    let app = adw::Application::builder()
        .application_id("org.cordial.ManualLaunchLifecycleTest")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gtk::gio::Cancellable>).unwrap();
    let config = Rc::new(RefCell::new(ShellConfig::default()));
    config.borrow_mut().profile = "last-used".into();
    config.borrow_mut().roblox.apk = Some(root.path().join("missing.apk"));
    for action in ["win.launch", "win.launch-vr"] {
        config.borrow_mut().profile = "last-used".into();
        let shell = build(&app, config.clone(), Rc::new(root.path().join("shell.json")), false);
        let requested = "roblox-player:1+launchmode:play+gameinfo:FAKE+placelauncherurl:x";
        let task = shell.queue_with_lookup(requested.into(), |_| Some("browser-account".into())).unwrap();

        // When manual launch is requested and fails before spawning a child.
        WidgetExt::activate_action(&shell.window, action, None).unwrap();
        let limit = Duration::from_secs(20);
        let done = glib::MainContext::default().block_on(glib::future_with_timeout(limit, task));
        done.expect("the lookup did not end").unwrap();

        // Then its late lookup cannot select or launch, while retry data remains.
        assert_eq!(shell.config.borrow().profile, "last-used");
        assert_eq!(shell.join.peek().as_deref(), Some("roblox-player:1+launchmode:play+placelauncherurl:x"));
        draw_windows();
        shell.window.close();
    }
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("CORDIAL_PROFILE_ROOT") };
}

#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn changed_profile_after_account_resolution_falls_back_before_spawn() {
    // Given account B matched exact files before its old client exits.
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let _profile_root = crate::PROFILE_ROOT_ENV.lock().unwrap_or_else(|e| e.into_inner());
    adw::init().unwrap();
    let root = tempfile::tempdir().unwrap();
    let browser = root.path().join("profiles/browser");
    std::fs::create_dir_all(&browser).unwrap();
    std::fs::write(browser.join("identity"), r#"{"schema":1,"userId":34}"#).unwrap();
    std::fs::write(browser.join("cookies"), ".roblox.com\t.ROBLOSECURITY=SESSION-B\n").unwrap();
    let matched =
        crate::browser_account::ProfileMatch::read("browser", &browser, cordial_shell::secrets::Store::File).unwrap();

    let loader = root.path().join("cordial-run");
    std::fs::write(&loader, "#!/bin/sh\n/usr/bin/sleep 2\n").unwrap();
    std::fs::set_permissions(&loader, std::fs::Permissions::from_mode(0o755)).unwrap();
    file_a_build(root.path());
    let old_path = std::env::var_os("PATH");
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("PATH", root.path());
        std::env::set_var("CORDIAL_PROFILE_ROOT", root.path().join("profiles"));
    }

    let app = adw::Application::builder()
        .application_id("org.cordial.ProfileSnapshotTest")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gtk::gio::Cancellable>).unwrap();
    let window = adw::Window::new();
    window.set_application(Some(&app));
    let toasts = adw::ToastOverlay::new();
    let join = PendingJoin::new();
    window.set_content(Some(join.banner()));
    let shell_config = ShellConfig {
        // The filed build is older than any real one, so the shell would look online.
        automatic_updates: cordial_update::settings::Automatic::Manual,
        profile: "last-used".into(),
        ..Default::default()
    };
    let config = Rc::new(RefCell::new(shell_config));
    let lifecycle = LaunchLifecycle::default();
    let actions = gtk::gio::SimpleActionGroup::new();
    let launch = gtk::gio::SimpleAction::new("launch", None);
    {
        let window = window.clone();
        let toasts = toasts.clone();
        let config = config.clone();
        let join = join.clone();
        launch.connect_activate(move |_, _| {
            join.invalidate_lookup(&config.borrow().profile);
            activate_roblox(&window.clone().upcast(), &toasts, &config, &join, &lifecycle, Mode::Phone);
        });
    }
    actions.add_action(&launch);
    window.insert_action_group("win", Some(&actions));
    let shell = Shell {
        window: window.clone(),
        join: join.clone(),
        config: config.clone(),
        config_path: Rc::new(root.path().join("shell.json")),
        refresh_profiles: Rc::new({
            let browser = browser.clone();
            move || {
                std::fs::write(browser.join("identity"), r#"{"schema":1,"userId":12}"#).unwrap();
                std::fs::write(browser.join("cookies"), ".roblox.com\t.ROBLOSECURITY=SESSION-A\n").unwrap();
            }
        }),
    };

    // When selection succeeds, then account A replaces B before the action claims it.
    let task = shell
        .queue_with_lookup("roblox-player:1+launchmode:play+gameinfo:FAKE+placelauncherurl:x".into(), |_| {
            Some(matched.into())
        })
        .unwrap();
    glib::MainContext::default().block_on(task).unwrap();

    // Then no stale automatic launch inherited the profile lock or consumed the join.
    assert!(cordial_shell::profile::acquire("browser").is_ok());
    assert!(window.is_visible());
    assert_eq!(join.peek().as_deref(), Some("roblox-player:1+launchmode:play+placelauncherurl:x"));
    window.close();
    match old_path {
        // SAFETY: test only, see ADR-036.
        Some(path) => unsafe { std::env::set_var("PATH", path) },
        // SAFETY: test only, see ADR-036.
        None => unsafe { std::env::remove_var("PATH") },
    }
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("CORDIAL_PROFILE_ROOT") };
}

#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn a_launcher_reopened_during_a_game_outlives_that_game() {
    // Given a game started from a launcher whose window is then closed.
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let _profile_root = crate::PROFILE_ROOT_ENV.lock().unwrap_or_else(|e| e.into_inner());
    adw::init().unwrap();
    let root = tempfile::tempdir().unwrap();
    let loader = root.path().join("cordial-run");
    std::fs::write(&loader, "#!/bin/sh\n/usr/bin/sleep 1\n").unwrap();
    std::fs::set_permissions(&loader, std::fs::Permissions::from_mode(0o755)).unwrap();
    file_a_build(root.path());
    let old_path = std::env::var_os("PATH");
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("PATH", root.path());
        std::env::set_var("CORDIAL_PROFILE_ROOT", root.path().join("profiles"));
    }
    let app = adw::Application::builder()
        .application_id("org.cordial.ReopenLifecycleTest")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    let shell_config = ShellConfig {
        automatic_updates: cordial_update::settings::Automatic::Manual,
        profile: "reopened".into(),
        ..Default::default()
    };
    let config = Rc::new(RefCell::new(shell_config));
    let config_path = Rc::new(root.path().join("shell.json"));

    // When it is opened again, as a second invocation does, and the game ends.
    let kept = Rc::new(Cell::new(None));
    {
        let kept = kept.clone();
        app.connect_activate(move |app| {
            let shell = Rc::new(build(app, config.clone(), config_path.clone(), false));
            shell.present();
            WidgetExt::activate_action(&shell.window, "win.launch", None).unwrap();
            let reopen = shell.clone();
            glib::timeout_add_local_once(Duration::from_millis(300), move || {
                reopen.window.close();
                reopen.present();
            });
            let (app, kept) = (app.clone(), kept.clone());
            glib::timeout_add_local_once(Duration::from_millis(2500), move || {
                kept.set(Some(shell.window.is_visible() && shell.window.application().is_some()));
                shell.window.close();
                app.quit();
            });
        });
    }
    app.run_with_args(&["cordial-reopen-lifecycle-test"]);
    match old_path {
        // SAFETY: test only, see ADR-036.
        Some(path) => unsafe { std::env::set_var("PATH", path) },
        // SAFETY: test only, see ADR-036.
        None => unsafe { std::env::remove_var("PATH") },
    }
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("CORDIAL_PROFILE_ROOT") };

    // Then the window is still the application's own, and still up.
    assert_eq!(kept.get(), Some(true), "None means the launcher quit with the reopened window on screen");
}

#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn play_during_close_it_and_launch_asks_nothing_and_the_old_client_is_no_crash() {
    // Given a client that takes a moment to stop and then fails, as a killed one does.
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let _profile_root = crate::PROFILE_ROOT_ENV.lock().unwrap_or_else(|e| e.into_inner());
    adw::init().unwrap();
    let root = tempfile::tempdir().unwrap();
    let (loader, starts) = (root.path().join("cordial-run"), root.path().join("starts"));
    let script = format!(
        "#!/bin/sh\necho start >> {0}\n[ $(/usr/bin/wc -l < {0}) = 1 ] || exit 0\n\
         trap '/usr/bin/sleep 1; exit 1' TERM\nwhile :; do /usr/bin/sleep .1; done\n",
        starts.display()
    );
    std::fs::write(&loader, script).unwrap();
    std::fs::set_permissions(&loader, std::fs::Permissions::from_mode(0o755)).unwrap();
    file_a_build(root.path());
    let old_path = std::env::var_os("PATH");
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("PATH", root.path());
        std::env::set_var("CORDIAL_PROFILE_ROOT", root.path().join("profiles"));
    }
    let app = adw::Application::builder()
        .application_id("org.cordial.CloseAndLaunchTest")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    app.register(None::<&gtk::gio::Cancellable>).unwrap();
    let shell_config = ShellConfig {
        automatic_updates: cordial_update::settings::Automatic::Manual,
        profile: "closing".into(),
        ..Default::default()
    };
    let shell = build(&app, Rc::new(RefCell::new(shell_config)), Rc::new(root.path().join("shell.json")), false);
    shell.present();
    let started = || std::fs::read_to_string(&starts).map_or(0, |s| s.lines().count());
    let wait = |what: &str, done: &dyn Fn() -> bool| {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
            glib::MainContext::default().iteration(false);
            std::thread::sleep(Duration::from_millis(1));
        }
    };
    let play = || WidgetExt::activate_action(&shell.window, "win.launch", None).unwrap();
    play();
    wait("the first client", &|| started() == 1);
    play();
    let dialog = shell.window.visible_dialog().expect("the profile is in use");

    // When it is asked to close, and Play is pressed again while it does.
    dialog.downcast_ref::<adw::AlertDialog>().unwrap().emit_by_name::<()>("response", &[&"stop"]);
    dialog.force_close();
    wait("the dialog to go", &|| shell.window.visible_dialog().is_none());
    play();
    assert!(shell.window.visible_dialog().is_none(), "a second question about a client already closing");

    // Then one new client starts, with no crash page about the old one.
    wait("the second client", &|| started() == 2);
    let settled = std::time::Instant::now() + Duration::from_millis(700);
    wait("anything more", &|| std::time::Instant::now() > settled);
    assert_eq!(started(), 2);
    assert!(shell.window.visible_dialog().is_none());
    let titles: Vec<_> =
        gtk::Window::list_toplevels().into_iter().filter_map(|w| w.downcast::<gtk::Window>().ok()?.title()).collect();
    assert!(!titles.iter().any(|t| t == "Roblox stopped"), "{titles:?}");
    draw_windows();
    shell.window.close();
    match old_path {
        // SAFETY: test only, see ADR-036.
        Some(path) => unsafe { std::env::set_var("PATH", path) },
        // SAFETY: test only, see ADR-036.
        None => unsafe { std::env::remove_var("PATH") },
    }
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("CORDIAL_PROFILE_ROOT") };
}

#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn a_link_looked_up_outlives_a_game_started_from_home() {
    // Given a game started from Home, which carries no link, and its launcher closed.
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let _profile_root = crate::PROFILE_ROOT_ENV.lock().unwrap_or_else(|e| e.into_inner());
    adw::init().unwrap();
    let root = tempfile::tempdir().unwrap();
    let (loader, starts) = (root.path().join("cordial-run"), root.path().join("starts"));
    std::fs::write(&loader, format!("#!/bin/sh\necho \"$*\" >> {}\n/usr/bin/sleep 1\n", starts.display())).unwrap();
    std::fs::set_permissions(&loader, std::fs::Permissions::from_mode(0o755)).unwrap();
    file_a_build(root.path());
    let old_path = std::env::var_os("PATH");
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("PATH", root.path());
        std::env::set_var("CORDIAL_PROFILE_ROOT", root.path().join("profiles"));
    }
    let app = adw::Application::builder()
        .application_id("org.cordial.HomeLinkLifecycleTest")
        .flags(gtk::gio::ApplicationFlags::NON_UNIQUE)
        .build();
    let shell_config = ShellConfig {
        automatic_updates: cordial_update::settings::Automatic::Manual,
        profile: "from-home".into(),
        ..Default::default()
    };
    let config = Rc::new(RefCell::new(shell_config));
    let config_path = Rc::new(root.path().join("shell.json"));

    // When a browser link arrives and the game ends before the account is known.
    app.connect_activate(move |app| {
        let shell = Rc::new(build(app, config.clone(), config_path.clone(), false));
        shell.present();
        WidgetExt::activate_action(&shell.window, "win.home", None).unwrap();
        glib::timeout_add_local_once(Duration::from_millis(300), move || {
            shell.window.close();
            let _lookup = shell.queue_with_lookup(
                "roblox-player:1+launchmode:play+gameinfo:FAKE+placelauncherurl:x".into(),
                |_| {
                    std::thread::sleep(Duration::from_secs(2));
                    Some("from-home".into())
                },
            );
        });
    });
    let timeout = {
        let app = app.clone();
        glib::timeout_add_local_once(Duration::from_secs(8), move || app.quit())
    };
    app.run_with_args(&["cordial-home-link-lifecycle-test"]);
    // Still pending unless the run ended on it.
    if glib::MainContext::default().find_source_by_id(&timeout).is_some() {
        timeout.remove();
    }
    match old_path {
        // SAFETY: test only, see ADR-036.
        Some(path) => unsafe { std::env::set_var("PATH", path) },
        // SAFETY: test only, see ADR-036.
        None => unsafe { std::env::remove_var("PATH") },
    }
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("CORDIAL_PROFILE_ROOT") };

    // Then the launcher stayed for the answer and started the link.
    let starts = std::fs::read_to_string(starts).unwrap();
    assert!(starts.lines().count() == 2 && starts.contains("--join-url"), "the link was dropped: {starts:?}");
}

#[test]
#[ignore = "requires a GTK display; run alone with isolated XDG directories"]
fn a_restart_after_a_freeze_leaves_a_newer_link_waiting() {
    let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
    let _profile_root = crate::PROFILE_ROOT_ENV.lock().unwrap_or_else(|e| e.into_inner());
    adw::init().unwrap();
    let root = tempfile::tempdir().unwrap();
    let loader = root.path().join("cordial-run");
    std::fs::write(&loader, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&loader, std::fs::Permissions::from_mode(0o755)).unwrap();
    let old_path = std::env::var_os("PATH");
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::set_var("PATH", root.path());
        std::env::set_var("CORDIAL_PROFILE_ROOT", root.path().join("profiles"));
    }
    let build = install::Build { apk: root.path().join("base.apk"), lib_dir: root.path().to_path_buf() };

    // Given a link clicked while the stuck client was still being stopped.
    let join = PendingJoin::new();
    join.queue("roblox-player:1+launchmode:play+placelauncherurl:newer".into());

    // When the launch it replaces is started again with what that one carried.
    let restart = Attempt { restarts: 1, carried: Some((None, None)) };
    let outcome =
        start_attempt(&gtk::Window::new(), &join, &LaunchLifecycle::default(), "restart", build, None, restart);

    match old_path {
        // SAFETY: test only, see ADR-036.
        Some(path) => unsafe { std::env::set_var("PATH", path) },
        // SAFETY: test only, see ADR-036.
        None => unsafe { std::env::remove_var("PATH") },
    }
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("CORDIAL_PROFILE_ROOT") };
    // Then the newer one is still there.
    assert!(matches!(outcome, Outcome::Started));
    assert!(join.peek().is_some(), "the restart threw the newer link away");
}
