use super::*;
use cordial_protocol::settings::KEYS;
use cordial_shell::settings_table::SETTINGS;
use std::path::PathBuf;

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cordial-live-shell-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn every_config_field_has_an_entry_and_the_live_ones_are_exactly_the_wire_keys() {
    // Every field changed, so that an optional one is not skipped as unset.
    let changed = shell_config::every_setting_changed();
    let config = serde_json::to_value(&changed).unwrap();
    let mut fields: Vec<_> = config.as_object().unwrap().keys().map(String::as_str).collect();
    let mut keys: Vec<_> = SETTINGS.iter().map(|s| s.key).collect();
    fields.sort_unstable();
    keys.sort_unstable();
    assert_eq!(keys, fields, "SETTINGS on the left, ShellConfig on the right");

    let mut live: Vec<_> = SETTINGS.iter().filter(|s| s.applies == Applies::Live).map(|s| s.key).collect();
    let mut wire = KEYS.to_vec();
    assert_eq!(live_updates(&changed).iter().map(Update::key).collect::<Vec<_>>(), wire);
    live.sort_unstable();
    wire.sort_unstable();
    assert_eq!(live, wire, "a live key with no wire message applies to nothing");
}

#[test]
fn a_config_maps_onto_the_wire_and_only_moved_keys_are_reported() {
    let mut a = ShellConfig::default();
    let before = live_updates(&a);
    assert!(changed(&before, &live_updates(&a)).is_empty());
    a.pointer_acceleration = shell_config::PointerAcceleration::UnlockedCursor;
    a.close_on_leave = true;
    let moved = changed(&before, &live_updates(&a));
    assert_eq!(moved, vec![Update::PointerAcceleration(Accel::Unlocked), Update::CloseOnLeave(true)]);
}

#[test]
fn a_torn_or_missing_file_reads_as_nothing_rather_than_as_defaults() {
    let dir = scratch("strict");
    let p = dir.join("shell.json");
    assert!(read_strict(&p).is_none(), "missing");
    std::fs::write(&p, br#"{"pointer_acceleration":"unloc"#).unwrap();
    assert!(read_strict(&p).is_none(), "cut off mid-write");
    std::fs::write(&p, br#"{"pointer_acceleration":"unlockedcursor"}"#).unwrap();
    let c = read_strict(&p).expect("a valid partial file fills the rest from defaults");
    assert_eq!(c.pointer_acceleration, shell_config::PointerAcceleration::UnlockedCursor);
    std::fs::write(&p, br#"{"pointer_acceleration":"unlockedcursor","appearance":"sepia"}"#).unwrap();
    let c = read_strict(&p).expect("one unknown value does not cost the file");
    assert_eq!(c.pointer_acceleration, shell_config::PointerAcceleration::UnlockedCursor);
    let _ = std::fs::remove_dir_all(&dir);
}

fn session(tag: &str) -> SessionDir {
    SessionDir { dir: PathBuf::from(format!("/nonexistent/{tag}")), id: "abcd1234".into() }
}

#[test]
fn a_new_client_is_only_sent_what_differs_from_its_launch_environment() {
    let mut s = State::default();
    let launched = vec![Update::Throttle(Throttle::Visible), Update::CloseOnLeave(false)];
    s.register(7, session("a"), launched.clone(), None, false);
    // Nothing wanted differs, but there is no link yet, so there is a job.
    assert!(!s.want(launched.clone()) || State::needs_link(&s.targets[0]));
    // The file moved on while the client was loading.
    let wanted = vec![Update::Throttle(Throttle::Off), Update::CloseOnLeave(false)];
    assert!(s.want(wanted));
    let diff = s.diff(&s.targets[0]);
    assert_eq!(diff, vec![Update::Throttle(Throttle::Off)], "only the changed key");
    s.delivered(7, &diff);
    assert!(s.diff(&s.targets[0]).is_empty());
    assert!(s.unregister(7).is_some());
    assert!(s.plan().is_empty());
}

#[test]
fn an_unreachable_client_is_retried_for_a_while_then_left_until_the_values_change() {
    let mut s = State::default();
    s.register(1, session("b"), vec![Update::CloseOnLeave(false)], None, false);
    assert!(s.want(vec![Update::CloseOnLeave(true)]));
    for _ in 0..GIVE_UP_AFTER {
        assert!(s.outstanding());
        s.failed(1);
    }
    assert!(!s.outstanding(), "given up");
    assert!(s.plan().is_empty());
    // New wanted values start the count again.
    assert!(s.want(vec![Update::CloseOnLeave(false), Update::Throttle(Throttle::Off)]));
}

#[test]
fn a_replaced_launcher_does_not_come_back_when_a_setting_changes() {
    let mut s = State::default();
    s.register(1, session("s"), vec![Update::CloseOnLeave(false)], None, false);
    // Control: the same change to a client nobody took over is delivered.
    assert!(s.want(vec![Update::CloseOnLeave(true)]));
    assert_eq!(s.plan().len(), 1);
    s.targets[0].superseded = true;
    assert!(!s.want(vec![Update::CloseOnLeave(true), Update::Throttle(Throttle::Off)]));
    assert!(s.plan().is_empty(), "a job here opens a link, which takes control back");
}

#[test]
fn a_key_the_runtime_declares_unsupported_is_not_sent_to_it() {
    let mut s = State::default();
    s.register(2, session("c"), vec![Update::Gamepad(true), Update::Throttle(Throttle::Visible)], None, false);
    s.targets[0].declared.insert("gamepad".into(), Declared::Unsupported);
    s.want(vec![Update::Gamepad(false), Update::Throttle(Throttle::Off)]);
    assert_eq!(
        s.diff(&s.targets[0]),
        vec![Update::Throttle(Throttle::Off)],
        "gamepad is the runtime's to refuse, and it did"
    );
}

#[test]
fn changes_waiting_for_a_restart_are_counted_against_the_launch() {
    let mut s = State::default();
    let mut config = ShellConfig::default();
    let save = |s: &mut State, c: &ShellConfig| s.wanted_json = Some(serde_json::to_value(c).unwrap());
    save(&mut s, &config);
    s.register(3, session("d"), Vec::new(), None, false);
    assert_eq!(s.pending(), None, "nothing has changed since the launch");

    config.present_mode = shell_config::PresentMode::Fifo;
    config.mangohud = !config.mangohud;
    // Live, and the profile a restart keeps: neither waits for one.
    config.throttle = shell_config::ThrottleWhen::Off;
    config.profile = "other".into();
    save(&mut s, &config);
    assert_eq!(s.pending(), Some(Pending { pid: 3, count: 2, restartable: true }));

    // The runtime's word beats the shell's table.
    s.targets[0].declared.insert("present_mode".into(), Declared::Unsupported);
    assert_eq!(s.pending().map(|p| p.count), Some(1));

    config.mangohud = !config.mangohud;
    save(&mut s, &config);
    assert_eq!(s.pending(), None, "put back to what it was launched with");

    // A client adopted from an earlier launcher is not this one's to restart.
    s.targets[0].adopted = true;
    config.mangohud = !config.mangohud;
    save(&mut s, &config);
    assert_eq!(s.pending().map(|p| p.restartable), Some(false));
}

#[test]
fn a_runtime_that_reports_what_it_runs_replaces_what_the_environment_was_assumed_to_give() {
    // `linked` is exercised against a real runtime in cordial-runtime's
    // control tests; here, the part that needs no socket.
    let mut s = State::default();
    s.register(5, session("f"), vec![Update::Throttle(Throttle::Visible)], None, false);
    s.want(vec![Update::Throttle(Throttle::Visible)]);
    assert!(s.diff(&s.targets[0]).is_empty(), "the launch environment already says Visible");
    s.targets[0].sent = vec![Update::Throttle(Throttle::Off)];
    assert_eq!(
        s.diff(&s.targets[0]),
        vec![Update::Throttle(Throttle::Visible)],
        "the runtime said Off, so Visible is a change"
    );
}

/// Run `ctx` until `done()` or `limit` passes.
fn spin(ctx: &glib::MainContext, limit: Duration, done: impl Fn() -> bool) {
    let end = std::time::Instant::now() + limit;
    while std::time::Instant::now() < end && !done() {
        ctx.iteration(false);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_rename_save_is_noticed_once_and_keeps_being_noticed() {
    let dir = scratch("rename");
    let path = dir.join("shell.json");
    std::fs::write(&path, b"{}").unwrap();
    let ctx = glib::MainContext::new();
    ctx.with_thread_default(|| {
        let hits = Rc::new(Cell::new(0u32));
        let counter = Rc::clone(&hits);
        let _watch = watch_file(&path, move || counter.set(counter.get() + 1)).unwrap();

        // Let the monitor come up before the first save.
        spin(&ctx, Duration::from_millis(200), || false);

        // The way an editor saves: a temporary file renamed over the target.
        for round in 1..=3u32 {
            let tmp = dir.join(".shell.json.swp");
            std::fs::write(&tmp, format!("{{\"round\":{round}}}")).unwrap();
            std::fs::rename(&tmp, &path).unwrap();
            spin(&ctx, Duration::from_secs(3), || hits.get() >= round);
            assert_eq!(
                hits.get(),
                round,
                "save {round} should settle to one callback (a file watch would have died \
                 after the first rename)"
            );
            // Let any stragglers arrive: the burst must not fire twice.
            spin(&ctx, Duration::from_millis(400), || false);
            assert_eq!(hits.get(), round, "save {round} fired more than once");
        }
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_burst_of_writes_collapses_into_one_callback_and_other_files_are_ignored() {
    let dir = scratch("burst");
    let path = dir.join("shell.json");
    let ctx = glib::MainContext::new();
    ctx.with_thread_default(|| {
        let hits = Rc::new(Cell::new(0u32));
        let counter = Rc::clone(&hits);
        let _watch = watch_file(&path, move || counter.set(counter.get() + 1)).unwrap();
        spin(&ctx, Duration::from_millis(200), || false);

        std::fs::write(dir.join("unrelated.json"), b"x").unwrap();
        spin(&ctx, Duration::from_millis(500), || false);
        assert_eq!(hits.get(), 0, "another file in the directory is not shell.json");

        for i in 0..5 {
            std::fs::write(&path, format!("{{\"n\":{i}}}")).unwrap();
            spin(&ctx, Duration::from_millis(20), || false);
        }
        spin(&ctx, Duration::from_secs(2), || hits.get() >= 1);
        spin(&ctx, Duration::from_millis(500), || false);
        assert_eq!(hits.get(), 1, "five writes inside the debounce window are one read");
    })
    .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_profile_change_a_running_game_does_not_read_is_counted_and_a_live_one_is_not() {
    let root = scratch("profile-state");
    let (profile, plugins) = (root.join("profile"), root.join("plugins"));
    std::fs::create_dir_all(&profile).unwrap();
    std::fs::create_dir_all(plugins.join("skin/overlay")).unwrap();
    std::fs::write(plugins.join("skin/plugin.json"), r#"{"id":"skin","name":"Skin","version":"1.0.0"}"#).unwrap();
    let dirs = [plugins.clone(), root.join("none")];
    let flags = profile.join("flags.json");
    std::fs::write(&flags, r#"{"DFIntA":"1","FFlagB":"True"}"#).unwrap();
    let then = profile_state(&profile, false, &dirs);
    assert_eq!(then.len(), 2, "one flag that waits and one overlay: {then:?}");

    // A DF flag reaches the running game; the rest do not.
    std::fs::write(&flags, r#"{"DFIntA":"2","FFlagB":"True"}"#).unwrap();
    assert_eq!(differences(&then, &profile_state(&profile, false, &dirs)), 0);
    assert!(differences(&profile_state(&profile, true, &dirs), &then) > 0, "Rosemary reads none again");
    std::fs::write(&flags, r#"{"DFIntA":"2","FIntC":"3"}"#).unwrap();
    assert_eq!(differences(&then, &profile_state(&profile, false, &dirs)), 2, "one removed, one added");

    std::fs::write(&flags, r#"{"FFlagB":"True"}"#).unwrap();
    cordial_plugins::enablement::set_enabled(&profile, "skin", false).unwrap();
    cordial_shell::profile::set_pinned_version(&profile, Some("2.700.1")).unwrap();
    assert_eq!(differences(&then, &profile_state(&profile, false, &dirs)), 2, "the overlay and the pin");
    let _ = std::fs::remove_dir_all(&root);
}
