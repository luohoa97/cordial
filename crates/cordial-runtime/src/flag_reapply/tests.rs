use super::*;
use crate::flags::{resolve, Layer};

fn layer(source: Source, pairs: &[(&str, &str)]) -> Layer {
    Layer { source, values: pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
}

// ---- the decision: is there anything to keep? ----------------------------

#[test]
fn a_profile_with_no_overrides_has_nothing_to_reapply() {
    assert!(!needs_reapply(&resolve(vec![])));
}

#[test]
fn cordials_own_default_is_not_an_override() {
    let r = resolve(vec![layer(Source::Builtin, &[("FFlagUserLaunchedWithBloxstrap", "True")])]);
    assert!(!needs_reapply(&r));
}

#[test]
fn a_cordial_key_is_never_sent_so_it_is_not_one_either() {
    let r = resolve(vec![layer(Source::User, &[("CordialSomething", "144")])]);
    assert!(!needs_reapply(&r));
}

#[test]
fn any_user_flag_is_worth_keeping_not_just_the_frame_rate() {
    for key in ["DFIntTaskSchedulerTargetFps", "DFFlagDebugPauseVoxelizer", "DFLogHttpTrace", "FFlagFoo"] {
        let r = resolve(vec![
            layer(Source::Builtin, &[("FFlagUserLaunchedWithBloxstrap", "True")]),
            layer(Source::User, &[(key, "1")]),
        ]);
        assert!(needs_reapply(&r), "{key}");
    }
}

#[test]
fn creating_replacing_and_deleting_the_flag_file_are_each_seen() {
    let dir = std::env::temp_dir().join(format!("cordial-flag-watch-{}", std::process::id()));
    let path = dir.join("flags.json");
    let write = |fps: &str| {
        let flags = [("DFIntTaskSchedulerTargetFps".to_string(), fps.to_string())].into_iter().collect();
        cordial_plugins::flag_document::write(&path, &flags).unwrap();
        stamp(&path)
    };
    let absent = stamp(&path);
    let first = write("60");
    assert_ne!(absent, first);
    assert_eq!(first, stamp(&path), "an untouched file is not a change");
    std::thread::sleep(Duration::from_millis(20));
    assert_ne!(first, write("90"), "the same length, so the time has to tell them apart");
    std::fs::remove_file(&path).unwrap();
    assert_eq!(stamp(&path), absent);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_plugin_or_a_chosen_mode_counts_the_same_as_the_users_file() {
    for source in [Source::Plugin("hide-gui".into()), Source::Performance, Source::DisplayRefresh] {
        let r = resolve(vec![layer(source.clone(), &[("DFIntTaskSchedulerTargetFps", "144")])]);
        assert!(needs_reapply(&r), "{source:?}");
    }
}

#[test]
fn a_user_value_over_the_builtin_one_still_counts() {
    let r = resolve(vec![
        layer(Source::Builtin, &[("FFlagUserLaunchedWithBloxstrap", "True")]),
        layer(Source::User, &[("FFlagUserLaunchedWithBloxstrap", "False")]),
    ]);
    assert!(needs_reapply(&r), "the winner's source is the user, not the default it replaced");
}

// ---- the trigger ---------------------------------------------------------

fn at(base: Instant, ms: u64) -> Instant {
    base + Duration::from_millis(ms)
}

fn trigger(base: Instant) -> Trigger {
    Trigger::with_timing(base, Duration::from_secs(2), Duration::from_secs(150))
}

#[test]
fn nothing_is_due_until_something_happens() {
    let t0 = Instant::now();
    let t = trigger(t0);
    assert_eq!(t.due(at(t0, 0)), None);
    assert_eq!(t.due(at(t0, 120_000)), None, "no timer fires before the fallback interval");
}

#[test]
fn a_refresh_is_acted_on_at_once() {
    let t0 = Instant::now();
    let mut t = trigger(t0);
    t.refresh_seen(at(t0, 120_500));
    assert_eq!(t.due(at(t0, 120_500)), Some(Reason::Refresh), "no debounce: the line applies at once");
    t.begin(at(t0, 120_500));
    assert_eq!(t.due(at(t0, 120_500)), None, "the minimum gap holds the next one");
}

#[test]
fn a_burst_of_refresh_lines_is_bounded_by_the_minimum_gap() {
    let t0 = Instant::now();
    let mut t = trigger(t0);
    t.refresh_seen(at(t0, 120_000));
    assert_eq!(t.due(at(t0, 120_000)), Some(Reason::Refresh), "the first line applies at once");
    t.begin(at(t0, 120_000));
    t.refresh_seen(at(t0, 120_100));
    assert_eq!(t.due(at(t0, 120_100)), None, "the second line waits out the gap");
    assert_eq!(t.due(at(t0, 121_999)), None);
    assert_eq!(t.due(at(t0, 122_000)), Some(Reason::Refresh), "and applies when the gap passes");
    t.begin(at(t0, 122_000));
    assert_eq!(t.due(at(t0, 123_999)), None);
    assert_eq!(t.due(at(t0, 124_000)), Some(Reason::Confirm), "one confirmation, and no chain");
    t.begin(at(t0, 124_000));
    assert_eq!(t.due(at(t0, 126_000)), None, "the confirmation schedules nothing");
}

#[test]
fn a_request_during_the_wait_replaces_the_confirmation() {
    let t0 = Instant::now();
    let mut t = trigger(t0);
    t.refresh_seen(at(t0, 120_000));
    t.begin(at(t0, 120_000));
    t.request();
    assert_eq!(t.due(at(t0, 121_999)), None, "inside the gap");
    assert_eq!(t.due(at(t0, 122_000)), Some(Reason::Requested), "the request takes the slot");
    t.begin(at(t0, 122_000));
    assert_eq!(t.due(at(t0, 124_000)), None, "no confirmation follows a live change");
    assert_eq!(t.due(at(t0, 900_000)), None);
}

#[test]
fn a_refresh_that_lands_with_a_request_is_still_confirmed() {
    let t0 = Instant::now();
    let mut t = trigger(t0);
    t.refresh_seen(at(t0, 120_000));
    t.request();
    assert_eq!(t.due(at(t0, 120_000)), Some(Reason::Requested));
    t.begin(at(t0, 120_000));
    assert_eq!(t.due(at(t0, 122_000)), Some(Reason::Confirm), "the engine may still overwrite the early apply");
    t.begin(at(t0, 122_000));
    assert_eq!(t.due(at(t0, 900_000)), None);
}

#[test]
fn a_refresh_line_during_the_wait_replaces_the_confirmation() {
    let t0 = Instant::now();
    let mut t = trigger(t0);
    t.refresh_seen(at(t0, 120_000));
    t.begin(at(t0, 120_000));
    t.refresh_seen(at(t0, 121_000));
    assert_eq!(t.due(at(t0, 121_999)), None, "inside the gap");
    assert_eq!(t.due(at(t0, 122_000)), Some(Reason::Refresh), "the new line takes the slot");
    t.begin(at(t0, 122_000));
    assert_eq!(t.due(at(t0, 124_000)), Some(Reason::Confirm), "the new apply gets its own one");
}

#[test]
fn a_refresh_that_lands_during_an_apply_gets_its_own() {
    let t0 = Instant::now();
    let mut t = trigger(t0);
    t.refresh_seen(at(t0, 1_000));
    t.begin(at(t0, 1_250));
    t.refresh_seen(at(t0, 1_300));
    assert_eq!(t.due(at(t0, 1_600)), None, "inside the minimum gap");
    assert_eq!(t.due(at(t0, 3_300)), Some(Reason::Refresh));
}

#[test]
fn applies_are_never_closer_than_the_minimum_gap() {
    let t0 = Instant::now();
    let mut t = trigger(t0);
    t.begin(at(t0, 10_000));
    t.request();
    assert_eq!(t.due(at(t0, 10_500)), None);
    assert_eq!(t.due(at(t0, 11_999)), None);
    assert_eq!(t.due(at(t0, 12_000)), Some(Reason::Requested));
}

#[test]
fn a_live_request_is_immediate_and_wins_over_a_pending_refresh() {
    let t0 = Instant::now();
    let mut t = trigger(t0);
    t.refresh_seen(at(t0, 5_000));
    t.request();
    assert_eq!(t.due(at(t0, 5_000)), Some(Reason::Requested));
    t.begin(at(t0, 5_000));
    assert_eq!(
        t.due(at(t0, 60_000)),
        Some(Reason::Confirm),
        "the request also consumed the refresh, which still gets its confirmation"
    );
}

#[test]
fn the_timer_fires_only_for_a_client_that_has_never_seen_a_refresh() {
    let t0 = Instant::now();
    let mut t = trigger(t0);
    assert_eq!(t.due(at(t0, 149_999)), None);
    assert_eq!(t.due(at(t0, 150_000)), Some(Reason::Fallback));
    t.begin(at(t0, 150_000));
    assert_eq!(t.due(at(t0, 299_999)), None);
    assert_eq!(t.due(at(t0, 300_000)), Some(Reason::Fallback), "and it repeats");

    // One refresh line proves the trigger works; the net comes down.
    let mut t = trigger(t0);
    t.refresh_seen(at(t0, 120_500));
    assert_eq!(t.due(at(t0, 120_500)), Some(Reason::Refresh), "the line applies at once");
    t.begin(at(t0, 120_500));
    assert_eq!(t.due(at(t0, 122_499)), None, "inside the gap");
    assert_eq!(t.due(at(t0, 122_500)), Some(Reason::Confirm), "the one confirmation");
    t.begin(at(t0, 122_500));
    assert_eq!(t.due(at(t0, 900_000)), None, "and the fallback never comes back");
}

#[test]
fn the_next_deadline_follows_what_is_pending() {
    let t0 = Instant::now();
    let mut t = trigger(t0);
    assert_eq!(t.next_deadline(), Some(at(t0, 150_000)), "the net, for a client with no evidence");
    t.refresh_seen(at(t0, 1_000));
    assert_eq!(t.next_deadline(), Some(at(t0, 1_000)), "a refresh line is due at once");
    t.begin(at(t0, 1_250));
    assert_eq!(t.next_deadline(), Some(at(t0, 3_250)), "the confirmation waits out the gap");
    t.request();
    assert_eq!(t.next_deadline(), Some(at(t0, 3_250)), "a request waits out the gap");
}

#[test]
fn nothing_is_sent_while_the_engine_may_be_copying_the_launch_document() {
    let t0 = Instant::now();
    let mut t = trigger(t0);
    t.begin(t0);
    t.hold(at(t0, 30_000));
    t.request();
    t.refresh_seen(at(t0, 3_000));
    assert_eq!(t.due(at(t0, 5_000)), None, "past the gap, but the copy has not been seen");
    assert_eq!(t.next_deadline(), Some(at(t0, 30_000)));
    t.release();
    assert_eq!(t.due(at(t0, 5_000)), Some(Reason::Requested), "kept, and sent once the copy is over");
    assert_eq!(t.next_deadline(), Some(at(t0, 2_000)));
}

#[test]
fn a_copy_before_the_gap_ends_does_not_shorten_the_gap() {
    let t0 = Instant::now();
    let mut t = trigger(t0);
    t.begin(t0);
    t.hold(at(t0, 30_000));
    t.request();
    t.release();
    assert_eq!(t.due(at(t0, 1_999)), None);
    assert_eq!(t.due(at(t0, 2_000)), Some(Reason::Requested));
}

#[test]
fn a_build_that_never_reports_the_copy_is_sent_to_in_the_end() {
    let t0 = Instant::now();
    let mut t = trigger(t0);
    t.begin(t0);
    t.hold(at(t0, 30_000));
    t.request();
    assert_eq!(t.due(at(t0, 29_999)), None);
    assert_eq!(t.due(at(t0, 30_000)), Some(Reason::Requested));
}

// ---- the worker's one apply ---------------------------------------------

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

fn doc(overrides: usize) -> crate::client_settings::Reapply {
    crate::client_settings::Reapply {
        body: "{\"applicationSettings\":{}}".into(),
        overrides,
        source: crate::client_settings::Source::EngineDocumentCached,
        load: Duration::from_millis(1),
        merge: Duration::from_millis(2),
    }
}

#[test]
fn an_apply_hands_the_engine_the_document_once() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let hooks = Hooks {
        call: Box::new(move |body| {
            assert!(body.contains("applicationSettings"));
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(0)
        }),
        document: Box::new(|_| Ok(Some(doc(3)))),
    };
    run_once(Reason::Refresh, &hooks);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn with_nothing_to_keep_the_engine_is_not_called() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let hooks = Hooks {
        call: Box::new(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(0)
        }),
        document: Box::new(|_| Ok(None)),
    };
    run_once(Reason::Refresh, &hooks);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_document_that_could_not_be_built_is_reported_and_not_sent() {
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let hooks = Hooks {
        call: Box::new(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(0)
        }),
        document: Box::new(|_| Err("no base document".into())),
    };
    run_once(Reason::Fallback, &hooks);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
}

#[test]
fn only_a_live_request_forces_a_document_when_nothing_is_overridden() {
    let forced = Arc::new(Mutex::new(Vec::new()));
    let log = forced.clone();
    let hooks = Hooks {
        call: Box::new(|_| Ok(0)),
        document: Box::new(move |force| {
            log.lock().unwrap().push(force);
            Ok(None)
        }),
    };
    run_once(Reason::Refresh, &hooks);
    run_once(Reason::Confirm, &hooks);
    run_once(Reason::Fallback, &hooks);
    run_once(Reason::Requested, &hooks);
    assert_eq!(*forced.lock().unwrap(), vec![false, false, false, true]);
}

#[test]
fn the_worker_applies_after_a_refresh_and_stays_quiet_otherwise() {
    // The shared singleton would make this order-dependent against anything
    // else that touches it, so it drives its own `Shared` and a worker.
    let s: &'static Shared = Box::leak(Box::new(Shared {
        trigger: Mutex::new(Trigger::with_timing(Instant::now(), Duration::from_millis(30), Duration::from_secs(3600))),
        wake: Condvar::new(),
    }));
    let calls = Arc::new(AtomicUsize::new(0));
    let seen = calls.clone();
    let hooks = Hooks {
        call: Box::new(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
            Ok(0)
        }),
        document: Box::new(|_| Ok(Some(doc(1)))),
    };
    std::thread::spawn(move || worker(s, hooks));
    // Waits for the count, then a little longer for one call too many.
    let settles_at = |want: usize, why: &str| {
        let end = Instant::now() + Duration::from_secs(10);
        while calls.load(Ordering::SeqCst) < want && Instant::now() < end {
            std::thread::sleep(Duration::from_millis(5));
        }
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(calls.load(Ordering::SeqCst), want, "{why}");
    };

    settles_at(0, "no refresh, no call");

    s.trigger.lock().unwrap().refresh_seen(Instant::now());
    s.wake.notify_all();
    settles_at(2, "one refresh: the apply and its one confirmation");

    s.trigger.lock().unwrap().request();
    s.wake.notify_all();
    settles_at(3, "a live request is another");
}
