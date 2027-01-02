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
fn a_next_launch_key_is_reported_from_the_runtimes_declaration_and_not_sent() {
    let mut s = State::default();
    s.register(3, session("d"), Vec::new(), None, false);
    s.targets[0].declared.insert("present_mode".into(), Declared::NextLaunch);
    s.targets[0].runtime = Some("org.example.rt 1".into());
    let mut config = ShellConfig::default();
    s.note_changes(&serde_json::to_value(&config).unwrap());
    assert!(s.notices.is_empty(), "the first config is a baseline and reports nothing");

    config.present_mode = shell_config::PresentMode::Fifo;
    s.note_changes(&serde_json::to_value(&config).unwrap());
    let n = s.notices.back().expect("a next-launch change is reported");
    assert_eq!((n.pid, n.key.as_str()), (3, "present_mode"));
    assert!(n.text.starts_with("applies at next launch") && n.text.contains("org.example.rt 1 declares it"), "{n:?}");

    // Control: a live key moving reports nothing, because it was sent and
    // took effect; a next-launch notice for it would be a lie the other way.
    let before = s.notices.len();
    config.throttle = shell_config::ThrottleWhen::Off;
    s.note_changes(&serde_json::to_value(&config).unwrap());
    assert_eq!(s.notices.len(), before, "{:?}", s.notices);
}

#[test]
fn the_running_summary_is_the_runtimes_declaration_in_words() {
    let mut s = State::default();
    s.register(9, session("g"), Vec::new(), None, false);
    assert!(
        summarize(&s.targets[0], None).is_none(),
        "nothing is said before the runtime has said how it takes settings"
    );
    s.targets[0].runtime = Some("org.example.rt 2.0".into());
    s.targets[0].declared.insert("throttle".into(), Declared::Live);
    s.targets[0].declared.insert("present_mode".into(), Declared::NextLaunch);
    s.targets[0].declared.insert("gamepad".into(), Declared::Unsupported);
    let notice = Notice {
        pid: 9,
        key: "present_mode".into(),
        text: "applies at next launch (org.example.rt 2.0 declares it)".into(),
    };
    let r = summarize(&s.targets[0], Some(&notice)).unwrap();
    assert_eq!(r.version, "Version 2.0");
    assert_eq!(r.now.as_deref(), Some("Slow down in the background"));
    assert_eq!(r.later.as_deref(), Some("Frame pacing"));
    assert_eq!(r.unused.as_deref(), Some("Controllers"));
    assert_eq!(r.notice.as_deref(), Some("Frame pacing applies at next launch."));
}

#[test]
fn without_a_declaration_the_shells_own_table_decides() {
    let mut s = State::default();
    s.register(4, session("e"), Vec::new(), None, false);
    let mut config = ShellConfig::default();
    s.note_changes(&serde_json::to_value(&config).unwrap());
    config.mangohud = !config.mangohud;
    s.note_changes(&serde_json::to_value(&config).unwrap());
    assert_eq!(s.notices.back().map(|n| n.key.as_str()), Some("mangohud"), "{:?}", s.notices);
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
