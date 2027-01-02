use super::*;

const HEADER: &str =
    "2026-12-29T15:27:07.001-05:00  INFO cordial: Cordial 0.37.6 (1e2f) launcher, log filter info,engine=debug\n";

fn machine() -> Machine {
    Machine {
        package: "flatpak".into(),
        os: ("fedora".into(), "44".into()),
        desktop: "KDE".into(),
        session: "wayland".into(),
        gpu: "nvidia".into(),
        hardware: None,
    }
}

/// The report on `log`, with the log in it unpacked.
fn body(log: &str) -> Value {
    let mut body = Report::read(log, Identity::default()).unwrap().body(&machine(), "id", (1, 0));
    let packed = glib::base64_decode(text(&body, "stackTrace"));
    let mut log = String::new();
    flate2::read::GzDecoder::new(&packed[..]).read_to_string(&mut log).unwrap();
    body["stackTrace"] = log.into();
    body
}

fn text<'a>(body: &'a Value, key: &str) -> &'a str {
    body[key].as_str().unwrap()
}

/// Lines of the shapes a real log has, each with something in it that must
/// not be sent.
#[test]
fn nothing_that_names_a_player_a_game_or_a_server_is_sent() {
    let private = [
        " INFO window: a window 292439477",
        "[game 1]  INFO game: joining server 7f3e5d1a-1b2c of place 292439477",
        "[game 1]  INFO game: joined place 292439477 (universe 113491250) user_id=<user-id>",
        "[game 1]  INFO game: server 128.116.1.2:50123",
        "[game 1]  INFO game: Secret Game by Secret Studio",
        "[game 1]  INFO game: server place Chicago, US, ping 31 ms",
        "[game 1]  WARN engine: Players.SecretName.PlayerScripts: attempt to index nil",
        "[game 1]  WARN webview: https://www.roblox.com/games/292439477/Secret failed",
        "[game 1]  INFO plugins: [secret-plugin] hello",
        "[game 1]  INFO input::text: SecretTyped",
        "[game 1] Secret line that some library printed",
        "[game 1]     rax 0x5365637265745077  rbx 0x0000000000000001",
        "[game 1] thread 'main' panicked at crates/x/src/y.rs:1:2:",
        "[game 1] SecretPanicMessage",
        " INFO launch: could not remove /home/secretuser/x: gone",
    ];
    let log: String = private.iter().map(|l| format!("2026-12-29T15:29:39.526-05:00 {l}\n")).collect();
    let sent = body(&(HEADER.to_string() + &log)).to_string();
    for secret in ["ecret", "292439477", "113491250", "128.116", "Chicago", "7f3e5d1a", "0x5365"] {
        assert!(!sent.contains(secret), "{secret} in {sent}");
    }
    assert!(sent.contains("a window <number>") && sent.contains("panicked at crates/x/src/y.rs:1:2:"));
}

/// The lines of 0.37.8 that held one of these, and the ones of today, which an
/// update must not mix up.
#[test]
fn no_server_place_device_profile_or_flag_value_is_sent() {
    let private = [
        " INFO launch: asking for server 7f3e5d1a-1b2c-4d5e-8f90-a1b2c3d4e5f6",
        "DEBUG launch: join box: place 1818 with a private server code",
        "[game 1]  INFO launch: Game.launch arrived: placeId 1818, carrying [placeId]",
        "[game 1]  WARN launch: publishing a deep link to place 1818 failed: gone",
        "[game 1]  WARN audio: output device 'bluez_output.AA_BB_CC_DD_EE_FF.1' is not in this PipeWire session (2 sink(s) present)",
        "[game 1]  INFO audio: input device set to 'Sam's microphone'.",
        "[game 1]  INFO audio: output sink -> bluez_output.AA_BB_CC_DD_EE_FF.1: 1 playback stream(s) re-linked.",
        "[game 1]  INFO audio: microphone opened: 48000 Hz, 1 channel(s), source 'Sam's microphone'. 1 capture stream(s) now open.",
        "[game 1]  INFO audio: opened 48000 Hz, 2 channel(s), PCM_FLOAT, 480 frames per burst, on Sam's speaker.",
        "[game 1]  INFO flags: FStringX = Sam from user (overrides plugin:x=1818)",
        " WARN launch: could not record the build \"sam\" last ran: gone",
        " WARN launch: Roblox could not start: Could not start /opt/Sam/cordial-run: gone",
        " WARN dialog: Roblox could not start: The launch wrapper \"Sam\" was not found on PATH",
        " WARN profile: profile \"Sam\" is held by process 12 (Sam)",
        "[game 1] ERROR profile: profile \"Sam\" is already open in another Cordial client (process 12, Sam)",
        "[game 1] ERROR cordial: this profile requires a VPN (network.json: vpn-required) and its check command could not be run: Sam",
        " WARN startup: shell: the launcher window has not appeared after 21 s. Environment: GDK_BACKEND=(unset), DISPLAY=Sam:0",
    ];
    let public = [
        " INFO launch: asking for a chosen server",
        " WARN launch: said in a dialog: Roblox could not start",
        "DEBUG launch: join box: a place with a private server code",
        "[game 1]  INFO launch: Game.launch arrived, carrying [placeId]",
        "[game 1]  INFO audio: moved 1 playback stream(s) to the chosen device.",
        "[game 1]  INFO audio: output device set to the chosen one.",
        "[game 1]  INFO flags: FStringX is set by user, over plugin:x",
    ];
    let identity = Identity { profiles: vec!["sam".into()], ..Identity::default() };
    let sent = Report::read(&session(&[&private[..], &public[..]].concat()), identity).unwrap().log;
    for detail in ["7f3e5d1a", "1818", "AA_BB", "Sam", "sam"] {
        assert!(!sent.contains(detail), "{detail} in {sent}");
    }
    for line in public {
        assert!(sent.contains(line), "{line} not in {sent}");
    }
}

/// The two lines the runtime's `stop_signal.rs` writes for one signal.
#[test]
fn a_stop_signal_is_reported_without_the_names_of_who_sent_it() {
    let log = session(&[
        "[game 1]  WARN startup: SIGTERM before Roblox was running, from process 12, child of process 10",
        "[game 1]  WARN sender: process 12 \"SecretKill\", child of process 10 \"SecretShell\"",
    ]);
    let sent = body(&log).to_string();
    assert!(sent.contains("from process 12, child of process 10") && !sent.contains("Secret"), "{sent}");
}

#[test]
fn a_crash_is_named_by_its_signal_and_place_and_a_quiet_game_is_not_one() {
    let crash =
        "2026-12-29T15:29:39.526-05:00 [game 1] *** Cordial crashed: SIGSEGV (signal 11, code 1), address 0x8 ***\n\
                 2026-12-29T15:29:39.526-05:00 [game 1]     at libroblox.so+0x1234567\n\
                 2026-12-29T15:29:39.526-05:00 [game 1]       libroblox.so+0x89\n\
                 2026-12-29T15:29:40.526-05:00  WARN launch: the client signal: 11 (SIGSEGV); showing the crash page\n";
    let sent = body(&(HEADER.to_string() + crash));
    assert_eq!(sent["errorType"], "crash: SIGSEGV at libroblox.so+0x1234567");
    assert_eq!((&sent["severity"], &sent["kind"]), (&json!("fatal"), &json!("crash")));
    assert_eq!(sent["appVersion"], "0.37.6", "the session's version, not this one's");
    assert!(text(&sent, "stackTrace").contains("libroblox.so+0x89"));

    let killed = "2026-12-29T15:29:40.526-05:00  WARN launch: the client signal: 9 (SIGKILL); showing the crash page\n";
    assert_eq!(body(&(HEADER.to_string() + killed))["errorType"], "stopped: signal: 9 (SIGKILL)");

    let quiet = "2026-12-29T15:29:40.526-05:00 [game 1]  INFO audio: host backend: pipewire\n";
    assert_eq!(body(&(HEADER.to_string() + quiet))["errorType"], "no problems");
    assert!(Report::read(HEADER, Identity::default()).is_none(), "no game and no problem");
}

/// `lines` after [`HEADER`], each with a time.
fn session(lines: &[&str]) -> String {
    let lines = lines.iter().map(|l| format!("2026-12-29T15:29:40.526-05:00 {l}\n"));
    HEADER.to_string() + &lines.collect::<String>()
}

fn kind(lines: &[&str]) -> String {
    text(&body(&session(lines)), "errorType").to_string()
}

#[test]
fn a_launcher_that_ran_no_game_is_reported_only_if_it_crashed() {
    let warned = session(&[" WARN secrets: no secret service"]);
    assert!(Report::read(&warned, Identity::default()).is_none(), "every start would send this one");
    assert_eq!(kind(&["thread 'main' panicked at crates/x/src/y.rs:1:2:"]), "panic at crates/x/src/y.rs:1:2");
}

#[test]
fn a_play_that_started_no_game_is_reported_without_one() {
    let failed = format!(" WARN launch: {COULD_NOT_START}build refused (signature)");
    assert_eq!(kind(&[&failed]), "could not start: build refused (signature)");
    let report = Report::read(&session(&[" WARN secrets: no secret service", &failed]), Identity::default()).unwrap();
    assert!(report.problem() && !report.crashed);
    assert!(report.problems[0].0.contains("build refused"), "{:?}", report.problems);
    // A later press worked, and how that game ended says more.
    let killed = " WARN launch: the client signal: 9 (SIGKILL); showing the crash page";
    assert_eq!(kind(&[&failed, killed]), "stopped: signal: 9 (SIGKILL)");
    // A download that failed while there is a build to play.
    let update = session(&[" WARN launch: a Roblox download or import failed (timeout)"]);
    assert!(Report::read(&update, Identity::default()).is_none());
}

#[test]
fn a_launcher_without_a_window_is_reported_by_its_last_step() {
    let (before, after) = startup_watch::STEP;
    let stall =
        format!(" WARN startup: {}21 s. {before}building the window{after} was 99% busy", startup_watch::NOT_APPEARED);
    let stack = " WARN startup:   #0 libgtk-4.so.1+0x99 (gtk_window_realize+0x4)";
    assert_eq!(kind(&[&stall, stack]), "froze: launcher window never appeared (building the window)");
    let report = Report::read(&session(&[&stall, stack]), Identity::default()).unwrap();
    assert!(report.problem() && !report.crashed && report.log.contains("gtk_window_realize"), "{}", report.log);
    let late = format!(" INFO startup: {}47 s", startup_watch::APPEARED);
    assert_eq!(kind(&[&stall, stack, &late]), "froze: launcher window appeared late (building the window)");
    // Hidden on purpose: a browser started the game.
    assert_eq!(kind(&[&stall, stack, "[game 1]  INFO audio: host backend: pipewire"]), "warnings");
}

/// The saved log has no line of `cookies` or `identity`, so this is all there is.
#[test]
fn a_sign_in_that_was_not_saved_is_reported() {
    use cordial_shell::log_export::is_session_line;
    let said = "[game 1]  WARN secrets: the session was not saved (keyring locked)";
    let named = "[game 1]  WARN cookies: [cookies] the session was not saved: /home/sam/x";
    assert!(!is_session_line(said) && is_session_line(named));
    let unread = "[game 1]  WARN secrets: a saved session file could not be read (no permission)";
    assert!(!is_session_line(unread));
    let report = Report::read(&session(&[said, unread, named]), Identity::default()).unwrap();
    assert!(report.log.contains("(no permission)"), "{}", report.log);
    assert!(report.log.contains("(keyring locked)") && !report.log.contains("sam"), "{}", report.log);
}

/// The two targets a web window logs under.
#[test]
fn a_web_window_that_failed_is_reported_without_its_page() {
    let sent = Report::read(
        &session(&[
            "[game 1]  WARN window: the web process ended: Crashed",
            "[game 1]  WARN webview: refused to open /secret (scheme https, host secret.example)",
        ]),
        Identity::default(),
    );
    let log = sent.unwrap().log;
    assert!(log.contains("the web process ended: Crashed") && !log.contains("secret"), "{log}");
}

/// The abort after it is the same for every fault.
#[test]
fn a_vr_guest_that_stopped_is_named_by_its_fault() {
    let stop = "[game 1] ERROR xr: VR guest stopped: Breakpoint at libroblox.so+0x1234, in a thread's start routine; called from stub abort";
    let crash = [
        stop,
        "[game 1] *** Cordial crashed: SIGABRT (signal 6, code -6), sent by process 42 ***",
        "[game 1]     at libc.so.6+0x99",
    ];
    assert_eq!(kind(&crash), "VR stopped: Breakpoint at libroblox.so+0x1234");
    assert!(Report::read(&session(&crash), Identity::default()).unwrap().crashed);
    let link = "[game 1] ERROR xr: VR guest stopped: linking failed";
    assert_eq!(kind(&[link, " WARN launch: the client exit status: 1; quitting"]), "VR stopped: linking failed");
}

#[test]
fn a_crash_under_play_is_a_crash() {
    assert_eq!(kind(&[" WARN launch: the client signal: 9 (SIGKILL); quitting"]), "stopped: signal: 9 (SIGKILL)");
}

#[test]
fn a_freeze_is_named_until_it_ends() {
    let stuck = "[game 1]  WARN looper: the main loop has not run for 5s, so input and window events are waiting";
    let still = "[game 1]  WARN looper: the engine has presented nothing for 5s after 9 frames, and the main loop is still running";
    let hidden = "[game 1]  INFO looper: the engine has presented nothing for 5s after 9 frames; the window is hidden or unfocused";
    let killed = " WARN launch: the client signal: 9 (SIGKILL); showing the crash page";
    assert_eq!(kind(&[stuck, killed]), "froze: the main loop stopped");
    assert_eq!(kind(&[still]), "froze: no new picture");
    assert_eq!(kind(&[hidden]), "no problems");
    let ended = "[game 1]  WARN looper: the main loop is running again after about 7s";
    assert_eq!(kind(&[stuck, ended]), "froze for a while");
    assert_eq!(kind(&[stuck, ended, killed]), "stopped: signal: 9 (SIGKILL)");
}

/// A thread's id can be long enough to be removed, so freeze lines number them.
#[test]
fn threads_with_one_name_are_still_told_apart() {
    let line = "threads using CPU or not asleep: Worker (thread 1) 100% R, Worker (thread 2) 0% D in dma_fence_wait";
    let log = body(&session(&[&format!("[game 1]  WARN looper: {line}")]));
    assert!(text(&log, "stackTrace").contains(line), "{log}");
}

#[test]
fn a_profile_called_main_does_not_hide_a_freeze() {
    let stuck = "[game 1]  WARN looper: the main loop has not run for 5s, so input and window events are waiting";
    let identity = Identity { profiles: vec!["main".into()], ..Identity::default() };
    assert_eq!(Report::read(&session(&[stuck]), identity).unwrap().kind, "froze: the main loop stopped");
}

/// The shape of a real one. libc's offset differs between distributions,
/// and an address can hold six characters of typed text.
#[test]
fn a_crash_in_a_library_is_named_by_roblox_and_its_address_is_not_sent() {
    let crash = [
        "[game 1] *** Cordial crashed: SIGSEGV (signal 11, code 1), address 0x7fd92b1ecec0 ***",
        "[game 1]     at libc.so.6+0x18fb64",
        "[game 1]       libroblox.so+0x1d0b943",
        "[game 1]       libroblox.so+0x205b36d",
    ];
    assert_eq!(kind(&crash), "crash: SIGSEGV in libc.so.6, from libroblox.so+0x1d0b943");
    let sent = body(&session(&crash)).to_string();
    assert!(!sent.contains("7fd92b1ecec0") && sent.contains("libc.so.6+0x18fb64"), "{sent}");
}

#[test]
fn a_crash_says_its_thread_and_the_last_words_before_it() {
    let kept = [
        "[game 1] corrupted size vs. prev_size",
        "[game 1] *** stack smashing detected ***: terminated",
        "[game 1] *** Roblox assertion failed ***",
        "[game 1] *** Roblox fatal assertion ***",
        "[game 1] *** uncaught C++ exception on thread 4242 ***",
        "[game 1] [stub] pthread_cond_clockwait",
        "[game 1] *** Cordial crashed: SIGABRT (signal 6, code -6), sent by process 4242 ***",
        "[game 1]     thread 4242 \"RBX Worker\"",
    ];
    let left_out = [
        "[game 1]     a.cpp:12: Secret assertion",
        "[game 1]     message:   Secret message",
        "[game 1]     what(): Secret exception",
        "[game 1] [stub] Secret words from a game",
        "[game 1] corrupted size vs. prev_size, Secret",
        "[game 1] free(): Secret",
        "[game 1] thread 4242 \"a Secret longer than a name\"",
        "[game 1] thread Secret \"RBX Worker\"",
    ];
    let report = Report::read(&session(&[&kept[..], &left_out[..]].concat()), Identity::default()).unwrap();
    let summary = report.body(&machine(), "id", (1, 0))["errorMessage"].to_string();
    assert!(!summary.contains("Secret") && !report.log.contains("Secret"), "{}", report.log);
    for line in kept {
        assert!(report.log.contains(line), "{line} not in {}", report.log);
        let problem = report.problems.iter().any(|(known, _)| known == unlabelled(line).trim());
        assert_eq!(problem, !line.contains("[stub]"), "{line}");
    }
}

#[test]
fn a_thread_with_a_long_id_is_still_in_the_summary() {
    let log = session(&[
        "[game 1] *** uncaught C++ exception on thread 1234567 ***",
        "[game 1] *** Cordial crashed: SIGABRT (signal 6, code -6), sent by process 123456 ***",
        "[game 1]     thread 123456 \"RBX Worker\"",
    ]);
    let problems = Report::read(&log, Identity::default()).unwrap().problems;
    for line in ["*** uncaught C++ exception on thread <number> ***", "thread <number> \"RBX Worker\""] {
        assert!(problems.iter().any(|(known, _)| known == line), "{line} not in {problems:?}");
    }
}

#[test]
fn an_exit_with_status_1_says_why() {
    let kept = [
        "[game 1] Gdk-Message: 15:29:39.526: Error 71 (Protocol error) dispatching to Wayland display.",
        "[game 1] Gdk-Message: 15:29:39.526: Lost connection to Wayland compositor.",
        "[game 1] Gdk-Message: 15:29:39.526: Error reading events from display: Broken pipe",
        "[game 1] X Error of failed request:  BadMatch (invalid parameter attributes)",
        "[game 1]   Major opcode of failed request:  149 ()",
        "[game 1]   Serial number of failed request:  8",
        "[game 1]   Current serial number in output stream:  10",
        "[game 1]  WARN launch: Rosemary ended after 3s with exit status: 1: it printed nothing",
    ];
    let left_out = [
        "[game 1] Gdk-Message: 15:29:39.526: Secret",
        "[game 1] Gdk-Message: Secret: Lost connection to Wayland compositor.",
        "[game 1] Gdk-Message: 15:29:39.526: Error 71 (Protocol error) Secret",
        "[game 1] Gdk-Message: 15:29:39.526: Error reading events from display: /home/Secret",
        "[game 1] Secret X Error of failed request:  BadMatch",
        "[game 1] X connection to Secret:0 broken (explicit kill or server shutdown).",
    ];
    let ended = [" WARN launch: the client exit status: 1; showing the crash page"];
    let lines = [&kept[..], &left_out[..], &ended[..]].concat();
    let report = Report::read(&session(&lines), Identity::default()).unwrap();
    assert_eq!(report.kind, "stopped: exit status: 1");
    assert!(!report.log.contains("Secret"), "{}", report.log);
    for line in kept {
        assert!(report.log.contains(line), "{line} not in {}", report.log);
    }
    assert!(report.problems.iter().any(|(known, _)| known.contains("Error 71 (Protocol error)")));
}

/// Sent twice when Aptabase's answer to the first was lost.
#[test]
fn a_report_sent_again_has_the_same_id() {
    let id = |line: &str| Report::read(&session(&[line]), Identity::default()).unwrap().id();
    let crash = "thread 'main' panicked at crates/x/src/y.rs:1:2:";
    assert_eq!(id(crash), id(crash));
    assert_ne!(id(crash), id("thread 'main' panicked at crates/x/src/y.rs:1:3:"));
    assert_eq!(id(crash).split('-').map(str::len).collect::<Vec<_>>(), [8, 4, 4, 4, 12]);
}

#[test]
fn a_long_log_fits_and_keeps_both_ends() {
    let mut log = HEADER.to_string();
    for n in 0..20_000_u64 {
        // Hexadecimal and not a word twice, so that it packs badly.
        let noise = n.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        log += &format!("2026-12-29T15:29:39.526-05:00 [game 1]  WARN vulkan: \u{e9} x{noise:x} number {n}\n");
    }
    let sent = Report::read(&log, Identity::default()).unwrap().body(&machine(), "id", (1, 0));
    // As Aptabase counts, in UTF-16.
    let length = |key| text(&sent, key).encode_utf16().count();
    assert!(length("errorMessage") <= 5_000 && (5_000..=10_000).contains(&length("stackTrace")));
    let kept = body(&log);
    let kept = text(&kept, "stackTrace");
    assert!(kept.contains("0.37.6") && kept.contains(" lines left out)") && kept.contains("number 19999"));

    let short = body(&(HEADER.to_string() + "2026-12-29T15:29:39.526-05:00 [game 1]  INFO vulkan: the last line\n"));
    assert!(text(&short, "errorMessage").ends_with("vulkan: the last line"));
    assert_eq!(text(&short, "stackTrace").lines().count(), 2, "nothing left out");
}

/// A line of `what` that packs badly.
fn noise(n: u64, what: &str) -> String {
    format!("2026-12-29T15:29:39.526-05:00 [game 1]  INFO {what} x{:x} n{n}.\n", n.wrapping_mul(0x9e37_79b9_7f4a_7c15))
}

#[test]
fn a_crash_long_before_the_end_is_kept_with_what_led_to_it() {
    let line = |text: &str| format!("2026-12-29T15:29:39.526-05:00 [game 1] {text}\n");
    let mut log = HEADER.to_string();
    (0..3_000).for_each(|n| log += &noise(n, "vulkan:"));
    log += &line("*** Cordial crashed: SIGSEGV (signal 11, code 1), address 0x8 ***");
    log += &line("    at libroblox.so+0x1234567");
    (3_000..6_000).for_each(|n| log += &noise(n, "vulkan:"));
    log += &line(" WARN looper: the main loop has not run for 5s, so input and window events are waiting");
    log += &line(" WARN looper:   libc.so.6+0x1234");
    (6_000..20_000).for_each(|n| log += &noise(n, "vulkan:"));

    let report = Report::read(&log, Identity::default()).unwrap();
    for kept in ["0.37.6", "Cordial crashed", "+0x1234567", "has not run for 5s", "libc.so.6+0x1234"] {
        assert!(report.log.contains(kept), "{kept} not in {}", report.log);
    }
    for n in (0..59).chain(2_970..3_000).chain(5_970..6_000).chain([19_999]) {
        assert!(report.log.contains(&format!(" n{n}.")), "{n} not in {}", report.log);
    }
    assert!((LOG - 200..=LOG).contains(&report.packed.len()), "{} of {LOG} used", report.packed.len());
}

#[test]
fn health_lines_are_thinned_out_before_anything_else_goes() {
    let mut log = HEADER.to_string();
    for n in 0..3_000 {
        log += &noise(n, if n % 100 == 99 { "vulkan: kept" } else { "health: [cordial] health:" });
    }
    let sent = Report::read(&log, Identity::default()).unwrap().log;
    assert_eq!(sent.matches("vulkan: kept").count(), 30, "{sent}");
    assert!(sent.contains(" health lines left out)") && sent.contains("0.37.6"), "{sent}");
    let health: Vec<_> = sent.lines().filter(|l| l.contains("INFO health:")).collect();
    let number = |l: &&&str| l.rsplit_once(" n").unwrap().1.trim_end_matches('.').parse::<u64>().unwrap();
    let middle = health.iter().filter(|l| (1_000..2_000).contains(&number(l))).count();
    assert!(middle * 10 > health.len(), "{middle} of {} are from the middle third", health.len());
}

#[test]
fn the_summary_starts_with_the_crash_and_shortens_long_lines() {
    let threads = format!("[game 1]  WARN looper: busy: {}", "RBX Worker, ".repeat(100));
    let crash = "[game 1] *** Cordial crashed: SIGSEGV (signal 11, code 1), address 0x8 ***";
    let log = session(&["[game 1]  WARN vulkan: an earlier warning", &threads, crash]);
    let sent = body(&log);
    let summary = text(&sent, "errorMessage");
    let at = |what: &str| summary.find(what).unwrap_or_else(|| panic!("{what} not in {summary}"));
    assert!(at("*** Cordial crashed") < at("an earlier warning"), "{summary}");
    assert!(summary.lines().all(|l| l.len() <= SUMMARY_LINE + 3) && summary.contains("RBX Worker, RBX"), "{summary}");
    assert!(text(&sent, "stackTrace").contains("RBX Worker, ".repeat(100).trim_end()), "whole in the log");
}

/// One that is over goes and loses its mark, one that failed is tried again,
/// and one whose launcher still runs is left alone.
#[test]
fn a_session_is_sent_once_it_is_over_and_again_if_that_failed() {
    let dir = tempfile::tempdir().unwrap();
    let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
    for day in 1..=4 {
        write(&format!("cordial-2026120{day}T000000.log"), &format!("day {day}"));
    }
    // The fourth has no mark: its switch was off.
    write("cordial-20261201T000000.log.due", "main\nalt\n");
    write("cordial-20261202T000000.log.due", "");
    write("cordial-20261203T000000.log.due", "");
    let running = File::open(dir.path().join("cordial-20261203T000000.log.due")).unwrap();
    running.lock().unwrap();

    let mut seen = Vec::new();
    let offline = send_marked(dir.path(), |log, profiles| {
        seen.push(format!("{log}: {profiles}"));
        if log == "day 2" {
            Err("offline".into())
        } else {
            Ok(true)
        }
    });
    assert_eq!(seen, ["day 2: ", "day 1: main\nalt\n"]);
    assert_eq!(offline, Err("offline".to_string()));

    drop(running);
    let mut seen = Vec::new();
    let sent = send_marked(dir.path(), |log, _| {
        seen.push(log);
        Ok(true)
    });
    assert_eq!((sent, seen), (Ok(2), vec!["day 3".to_string(), "day 2".to_string()]));
    assert_eq!(send_marked(dir.path(), |_, _| panic!("nothing is due")), Ok(0));
}

#[test]
fn a_day_has_room_for_one_quiet_session_and_ten_problems() {
    let problem = |lines: &[&str]| Report::read(&session(lines), Identity::default()).unwrap().problem();
    assert!(!problem(&["[game 1]  INFO audio: host backend: pipewire"]) && !problem(&["[game 1]  WARN audio: x"]));
    assert!(problem(&[" WARN launch: the client signal: 9 (SIGKILL); quitting"]));

    let dir = tempfile::tempdir().unwrap();
    let on = |day: &str| Today::read(dir.path().join("log-reports"), day.into());
    let mut today = on("2026-12-30");
    assert!(!today.full(false) && !today.full(true));
    today.add(false, 1).unwrap();
    (0..10).for_each(|_| today.add(true, 1).unwrap());
    let mut today = on("2026-12-30");
    assert!(today.full(false) && today.full(true), "remembered by the next start");
    today.add(true, -1).unwrap();
    assert!(today.full(false) && !on("2026-12-30").full(true), "one that failed does not count");
    assert!(!on("2026-12-31").full(false));
}

#[test]
fn a_report_says_how_many_launches_failed_since_the_last_and_names_a_ps4() {
    let dir = tempfile::tempdir().unwrap();
    let kept = dir.path().join("log-report-launches");
    assert_eq!(one_more_launch(&kept, false), (1, 0), "nothing dropped before");
    std::fs::write(&kept, "6 2").unwrap();
    let launches = one_more_launch(&kept, true);
    assert_eq!(launches, (7, 3));

    let report = Report::read(&session(&["[game 1]  INFO audio: x"]), Identity::default()).unwrap();
    let ps4 = Machine { hardware: Some("PS4"), ..machine() };
    let sent = report.body(&ps4, "id", launches);
    assert!(text(&sent, "errorMessage").contains("\nhardware: PS4\nLaunches since the last report: 7, failed: 3\n"));
    let sent = report.body(&machine(), "id", launches);
    assert!(!text(&sent, "errorMessage").contains("hardware"));
}

#[test]
fn only_the_user_can_read_the_copy() {
    let dir = tempfile::tempdir().unwrap();
    let copy = dir.path().join("last-log-report.txt");
    std::fs::write(&copy, "an older and longer one that anybody could read").unwrap();
    write_copy(&copy, &json!({"errorMessage": "kind"}), "log").unwrap();
    assert_eq!(copy.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    assert_eq!(std::fs::read_to_string(&copy).unwrap(), "kind\n\nThe log, sent compressed:\nlog\n");
}
