use super::api::{
    as_looper, backoff_wait_ns, epoll_wait_backoff, looper_add_fd, looper_prepare, looper_remove_fd, looper_wake,
    BLOCK_CEILING_MS, EVENT_INPUT, IDLE_COALESCE_NS,
};
use super::health::{health_line, memory_summary, proc_mib, ThrottleWatch};
use super::teardown::{leave_if_in_game, watch_teardown, TEARDOWN_LIFECYCLE_SEQUENCE};
use super::*;

#[test]
fn health_line_carries_the_frame_interval_distribution() {
    let pacing = "frames n=1024 p50=13.3ms p95=14.1ms p99=29.8ms max=51.2ms median_fps=75";
    let hitches = "hitches over50ms=3 over100ms=1 worst=212.0ms idle_gaps=0";
    let mem = "mem rss=2140MiB avail=9120MiB";
    let asked = "target=180(display) roblox_cap=30 in_game=yes";
    let line = health_line(1061, 31.0, 1061, Some(pacing), Some(asked), Some(hitches), Some(mem));
    assert_eq!(
        line,
        format!("[cordial] health: 1061 presents in 31s (34.2/s), 1061 total; {pacing}; {asked}; {hitches}; {mem}")
    );
    // Before 32 frames there is nothing to add, and the line stays as existing
    // readers know it.
    assert_eq!(
        health_line(0, 30.0, 0, None, None, None, None),
        "[cordial] health: 0 presents in 30s (0.0/s), 0 total -- nothing was drawn"
    );
}

#[test]
fn a_proc_field_is_read_in_mib_or_not_at_all() {
    let status = "Name:\tMain\nVmHWM:\t 3000000 kB\nVmRSS:\t 2191360 kB\nThreads:\t90\n";
    assert_eq!(proc_mib(status, "VmRSS:"), Some(2140));
    assert_eq!(proc_mib("MemFree:  10 kB\nMemAvailable:    9338880 kB\n", "MemAvailable:"), Some(9120));
    // Absent or misshapen is no figure, never a zero.
    assert_eq!(proc_mib(status, "MemAvailable:"), None);
    assert_eq!(proc_mib("VmRSS:\tlots kB\n", "VmRSS:"), None);
    assert!(memory_summary().is_some_and(|m| !m.contains("=0MiB")));
}

#[test]
fn the_throttle_watch_speaks_once_per_transition() {
    let gap = |s: f64| Some(std::time::Duration::from_secs_f64(s));
    let on = Some(true);
    let mut w = ThrottleWatch::default();
    // #240's own case: a focused, visible window nobody is touching.
    assert_eq!(w.observe(60.0, gap(12.0), on, on), None);
    assert_eq!(w.observe(1.0, gap(13.0), on, on), None);
    assert_eq!(w.observe(1.0, gap(14.0), on, on), None);
    assert_eq!(
        w.observe(1.0, gap(15.0), on, on).as_deref(),
        Some(
            "throttle: engaged after 13.0s without a mouse move, 1.0 presents/s \
             (focused=Some(true) visible=Some(true))"
        )
    );
    for s in 16..60 {
        assert_eq!(w.observe(1.0, gap(f64::from(s)), on, on), None, "a line per tick");
    }
    assert_eq!(
        w.observe(58.0, gap(0.1), on, on).as_deref(),
        Some("throttle: released, 58.0 presents/s (focused=Some(true) visible=Some(true))")
    );
    assert_eq!(w.observe(60.0, gap(0.1), on, on), None);
}

#[test]
fn the_throttle_watch_ignores_hitches_stalls_and_slow_clients() {
    let gap = Some(std::time::Duration::from_secs(20));
    let moving = Some(std::time::Duration::from_millis(10));
    let mut w = ThrottleWatch::default();
    // A two-second hitch.
    for rate in [1.0, 1.0, 60.0, 1.0, 1.0, 60.0] {
        assert_eq!(w.observe(rate, gap, None, None), None);
    }
    // Presents stopped altogether.
    for _ in 0..10 {
        assert_eq!(w.observe(0.0, gap, None, None), None);
    }
    assert_eq!(w.observe(1.0, gap, None, None), None);
    assert_eq!(w.observe(60.0, gap, None, None), None);
    // Drawing at one a second with the mouse moving.
    for _ in 0..10 {
        assert_eq!(w.observe(1.0, moving, None, None), None);
    }
}

#[test]
fn epoll_event_matches_glibcs_own_layout_for_this_architecture() {
    // Wrong packing compiles and links but decodes garbage; see `EpollEvent`.
    #[cfg(target_arch = "x86_64")]
    assert_eq!(std::mem::size_of::<EpollEvent>(), 12);
    #[cfg(not(target_arch = "x86_64"))]
    assert_eq!(std::mem::size_of::<EpollEvent>(), 16);
}

#[test]
fn an_infinite_poll_returns_instead_of_blocking_forever() {
    // Guards a frozen window, so the point is that the call comes back at
    // all: nothing is registered and nobody wakes it. Without
    // `BLOCK_CEILING_MS` this hangs the suite.
    let looper = looper_prepare(0);
    assert!(!looper.is_null());

    let before = BLOCK_EXPIRED.load(Ordering::Relaxed);
    let start = std::time::Instant::now();
    let r = looper_poll_once(-1, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
    let waited = start.elapsed();

    assert_eq!(r, POLL_TIMEOUT, "an expired infinite wait reports a timeout, not a fabricated wake");
    // Generous: the point is "bounded", not "50 ms", and CI is loaded.
    assert!(
        waited < std::time::Duration::from_secs(5),
        "an infinite poll blocked for {waited:?}, so the ceiling is not being applied"
    );
    assert_eq!(
        BLOCK_EXPIRED.load(Ordering::Relaxed),
        before + 1,
        "an expired infinite wait must be countable, or the lost-wakeup rate cannot be measured"
    );
}

#[test]
fn a_woken_infinite_poll_still_reports_a_wake_rather_than_the_ceiling() {
    // Catches a clamp applied too eagerly: a real wake must still be
    // `POLL_WAKE`, or a poll that stopped listening would pass the test above.
    let looper = looper_prepare(0);
    assert!(!looper.is_null());

    looper_wake(looper);
    let start = std::time::Instant::now();
    let r = looper_poll_once(-1, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());

    assert_eq!(r, POLL_WAKE, "a wake written before the poll must not be swallowed");
    assert!(
        start.elapsed() < std::time::Duration::from_millis(BLOCK_CEILING_MS as u64),
        "the wake was already pending, so this must not have waited out the ceiling"
    );
}

#[test]
fn teardown_lifecycle_sequence_matches_androids_shutdown_order() {
    // Guards the order itself, which every step still running would not.
    assert_eq!(
        TEARDOWN_LIFECYCLE_SEQUENCE,
        ["onPauseNative", "onSurfaceDestroyedNative", "onStopNative", "terminateNativeCode"]
    );
}

#[test]
fn closing_leaves_only_a_game() {
    assert_eq!(leave_if_in_game(false, || panic!("nothing to leave")), Ok(false));
    assert_eq!(leave_if_in_game(true, || Ok(())), Ok(true));
    assert_eq!(leave_if_in_game(true, || Err("no".into())), Err("no".to_string()));
}

#[test]
fn teardown_returns_within_its_grace_period_with_no_native_handle() {
    // No libroblox.so or JavaVM here, so every native call fails at once and
    // only the grace loop runs, which must be bounded.
    let looper = looper_prepare(0);
    assert!(!looper.is_null());
    let start = std::time::Instant::now();
    teardown(0);
    assert!(
        start.elapsed() < std::time::Duration::from_secs(2),
        "teardown took too long; its grace period must be bounded"
    );
}

/// The watchdog must fire when the sequence never returns and not when it
/// does, or every clean shutdown becomes status 124.
#[test]
fn the_teardown_watchdog_fires_only_when_the_sequence_does_not_return() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let stuck = AtomicBool::new(false);
    let mut fired = false;
    watch_teardown(&stuck, std::time::Duration::from_millis(50), || fired = true);
    assert!(fired, "a sequence that never finishes must be cut off");

    let done = AtomicBool::new(true);
    let mut fired = false;
    watch_teardown(&done, std::time::Duration::from_millis(500), || fired = true);
    assert!(!fired, "a sequence that returned must not be cut off");

    // Finishing part-way through the wait stands the watchdog down.
    let finishing = std::sync::Arc::new(AtomicBool::new(false));
    let setter = finishing.clone();
    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(30));
        setter.store(true, Ordering::Release);
    });
    let mut fired = false;
    watch_teardown(&finishing, std::time::Duration::from_secs(5), || fired = true);
    t.join().unwrap();
    assert!(!fired);
}

#[test]
fn poll_times_out_rather_than_spinning() {
    let looper = looper_prepare(0);
    assert!(!looper.is_null());
    let start = std::time::Instant::now();
    assert_eq!(looper_poll_once(50, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()), POLL_TIMEOUT);
    // A stub returning immediately would turn the engine's main loop into a
    // busy spin, which is the failure this implementation exists to avoid.
    assert!(start.elapsed().as_millis() >= 40, "pollOnce returned without waiting");
}

#[test]
fn wake_interrupts_a_blocked_poll() {
    let looper = looper_prepare(0);
    looper_wake(looper);
    assert_eq!(looper_poll_once(1000, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()), POLL_WAKE);
}

#[test]
fn the_backoff_is_longer_only_while_the_engine_idles_and_can_be_turned_off() {
    assert_eq!(backoff_wait_ns(250_000, false), 250_000);
    assert_eq!(backoff_wait_ns(250_000, true), IDLE_COALESCE_NS);
    assert_eq!(backoff_wait_ns(0, true), 0, "CORDIAL_POLL_COALESCE_US=0 is the control");
}

#[test]
fn epoll_wait_backoff_wakes_promptly_before_long_timeout() {
    // SAFETY: creating our own epoll and eventfd descriptors for this test.
    let (epfd, efd) = unsafe { (epoll_create1(0), eventfd(0, 0)) };
    assert!(epfd >= 0 && efd >= 0);
    let mut ev = EpollEvent { events: EPOLLIN, data: efd as u64 };
    // SAFETY: `epfd` and `efd` are open; `ev` is live.
    assert_eq!(unsafe { epoll_ctl(epfd, EPOLL_CTL_ADD, efd, &mut ev) }, 0);

    let t = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(15));
        let one: u64 = 1;
        // SAFETY: `efd` stays open until after `t.join()`.
        unsafe { write(efd, &one as *const u64 as *const c_void, 8) };
    });
    let mut events = [EpollEvent { events: 0, data: 0 }; 4];
    let start = std::time::Instant::now();
    // 3-second timeout: an uninterruptible sleep would wait all 3 seconds;
    // epoll_pwait2 wakes as soon as `efd` becomes readable (~15 ms).
    let n = epoll_wait_backoff(epfd, &mut events, 3_000_000_000);
    let elapsed = start.elapsed();
    t.join().unwrap();
    // SAFETY: closing the test descriptors.
    unsafe {
        close(efd);
        close(epfd);
    }
    assert_eq!(n, 1, "backoff wait must report the woken descriptor");
    let data = events[0].data;
    assert_eq!(data, efd as u64);
    assert!(
        elapsed < std::time::Duration::from_secs(1),
        "backoff wait took {elapsed:?} instead of waking promptly on eventfd"
    );
}

#[test]
fn a_readable_fd_is_reported_with_its_ident() {
    let looper = looper_prepare(0);
    // SAFETY: creating and writing to our own eventfd.
    let fd = unsafe { eventfd(1, 0) };
    assert!(fd >= 0);

    assert_eq!(looper_add_fd(looper, fd, 42, EVENT_INPUT, None, std::ptr::null_mut()), 1);

    let (mut out_fd, mut out_events) = (0, 0);
    let mut out_data = std::ptr::null_mut();
    let rc = looper_poll_once(500, &mut out_fd, &mut out_events, &mut out_data);
    assert_eq!(rc, 42, "pollOnce must report the ident the fd was registered with");
    assert_eq!(out_fd, fd);
    assert_ne!(out_events & EVENT_INPUT, 0);

    let detail = || as_looper(looper).unwrap().stats.registered_detail.lock().unwrap().clone();
    assert!(detail().contains(&format!("{fd}:42:-")), "{}", detail());
    assert_eq!(looper_remove_fd(looper, fd), 1);
    assert!(!detail().contains(&format!("{fd}:42:-")), "a removed fd is still listed: {}", detail());

    // Adding one again replaces it.
    for ident in [43, 44] {
        assert_eq!(looper_add_fd(looper, fd, ident, EVENT_INPUT, None, std::ptr::null_mut()), 1);
    }
    assert_eq!(looper_poll_once(500, &mut out_fd, &mut out_events, &mut out_data), 44);
    assert!(!detail().contains(&format!("{fd}:43:-")), "{}", detail());
    assert_eq!(looper_remove_fd(looper, fd), 1);
    // SAFETY: closing the descriptor this test opened.
    unsafe { close(fd) };
}

/// Its own context, because GTK may own the default one in another test.
#[test]
fn work_queued_for_gtk_ends_the_wait_and_iterating_clears_it() {
    let context = gtk4::glib::MainContext::new();
    let _owned = context.acquire().unwrap();
    looper_prepare(0);
    assert!(watch_glib_wakeups(&context));
    while context.iteration(false) {}

    let from_another_thread = context.clone();
    let sender = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(20));
        from_another_thread.invoke(|| {});
    });
    let start = std::time::Instant::now();
    looper_poll_once(5000, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
    assert!(start.elapsed().as_millis() < 1000, "the wait ran out: {:?}", start.elapsed());
    sender.join().unwrap();

    while context.iteration(false) {}
    // Left readable, this would make the pump spin.
    assert_eq!(looper_poll_once(0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()), POLL_TIMEOUT);
}

#[test]
fn pump_poll_timeout_skips_sleep_when_display_events_are_queued() {
    assert_eq!(pump_poll_timeout_ms(true, true, true, Some(true), true), 0);
    assert_eq!(pump_poll_timeout_ms(true, true, true, Some(false), false), 0);
    assert_eq!(pump_poll_timeout_ms(true, true, false, None, false), 0);
}

#[test]
fn pump_poll_timeout_is_short_only_for_a_focused_wayland_client_in_use() {
    assert_eq!(pump_poll_timeout_ms(true, false, true, Some(true), true), 8);
    // Idle, unfocused, or focus unknown on Wayland: the 50 ms cadence.
    assert_eq!(pump_poll_timeout_ms(true, false, true, Some(true), false), 50);
    assert_eq!(pump_poll_timeout_ms(true, false, true, Some(false), true), 50);
    assert_eq!(pump_poll_timeout_ms(true, false, true, None, true), 50);
    // X11 never reports focus and never gains from the short ceiling.
    assert_eq!(pump_poll_timeout_ms(true, false, false, None, true), 50);
    assert_eq!(pump_poll_timeout_ms(true, false, false, Some(true), true), 50);
    // Not watching the display connection at all.
    assert_eq!(pump_poll_timeout_ms(false, false, true, Some(true), true), 8);
}
