//! A real `cordial-runtime-core` server standing in for the runtime, with a
//! `sleep` as its process: what is under test is the session's link, mapping,
//! shutdown and exit record, not any engine.

use cordial_protocol::msg::{GameJoined, GamePresence};
use cordial_session::{run, Config};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[test]
fn a_session_links_forwards_and_writes_an_exit_record() {
    let root = std::env::temp_dir().join(format!("cordial-session-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let profile = root.join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    // No plugins anywhere: the point is the link, and a plugin would need a
    // runtime of its own to start.
    std::env::set_var("XDG_DATA_HOME", root.join("data"));
    std::env::set_var("CORDIAL_PLUGIN_DIR", root.join("plugins"));

    // The runtime: wait for the session to make its directory, then serve in it.
    let runtime_dir = profile.join("session");
    let serving = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let dir = loop {
            let found =
                std::fs::read_dir(&runtime_dir).ok().and_then(|mut d| d.next()).and_then(|e| e.ok()).map(|e| e.path());
            if let Some(d) = found {
                break d;
            }
            assert!(Instant::now() < deadline, "the session never made a directory");
            std::thread::sleep(Duration::from_millis(20));
        };
        let server = cordial_runtime_core::serve_in(&dir, Arc::new(cordial_rosemary::Rosemary::default())).unwrap();
        // Wait for the session to attach, as a real runtime's events would be
        // published after it.
        while !server.controlled() {
            assert!(Instant::now() < deadline, "the session never connected");
            std::thread::sleep(Duration::from_millis(20));
        }
        server.publish_engine_version("0.700.1".into());
        server.publish_game_joined(GameJoined {
            place_id: 42,
            universe_id: None,
            job_id: Some("abc".into()),
            at: 5000,
        });
        server.publish_session_state(cordial_protocol::msg::SessionState { signed_in: true, user_id: Some(7) });
        server.publish_game_presence(GamePresence { details: Some("Obby".into()), ..Default::default() });
        // Let the pump write them before the "runtime" goes away.
        std::thread::sleep(Duration::from_millis(600));
        server.shut_down();
    });

    let summary = run(Config {
        profile: profile.clone(),
        command: vec!["sleep".into(), "2".into()],
        expect_id: Some(cordial_rosemary::RUNTIME_ID.into()),
        exit_record: None,
        connect_within: Duration::from_secs(10),
        outer_dir: None,
    })
    .unwrap();
    serving.join().unwrap();

    assert!(summary.linked, "the session should have connected to the runtime");
    assert_eq!(summary.exit_code, Some(0));
    // engine.version and game.presence become core events; game.joined only
    // updates the state.
    assert_eq!(summary.forwarded, 2, "{summary:?}");
    let record: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&summary.exit_record).unwrap()).unwrap();
    assert_eq!(record["code"], 0);
    assert_eq!(record["linked"], true);
    let _ = std::fs::remove_dir_all(&root);
}

/// The launcher's side: it connects to the directory it made, hears the
/// runtime's events from the session, and a stop it sends ends the game.
#[test]
fn a_launcher_hears_the_runtime_through_the_session_and_can_stop_it() {
    use cordial_runtime_link::{Link, OpenOptions};
    let root = std::env::temp_dir().join(format!("cordial-session-relay-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let profile = root.join("profile");
    let outer = profile.join("runtime").join(cordial_protocol::socket::session_id());
    std::fs::create_dir_all(&profile).unwrap();
    std::env::set_var("XDG_DATA_HOME", root.join("data"));
    std::env::set_var("CORDIAL_PLUGIN_DIR", root.join("plugins"));

    let inner_root = profile.join("session");
    let runtime = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let dir = loop {
            let found =
                std::fs::read_dir(&inner_root).ok().and_then(|mut d| d.next()).and_then(|e| e.ok()).map(|e| e.path());
            if let Some(d) = found {
                break d;
            }
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        };
        let server = cordial_runtime_core::serve_in(&dir, Arc::new(cordial_rosemary::Rosemary::default())).unwrap();
        while !server.controlled() {
            assert!(Instant::now() < deadline);
            std::thread::sleep(Duration::from_millis(20));
        }
        server.publish_engine_version("0.700.1".into());
        server.publish_game_joined(GameJoined { place_id: 42, universe_id: None, job_id: None, at: 5000 });
        server.publish_session_state(cordial_protocol::msg::SessionState { signed_in: true, user_id: Some(7) });
        std::thread::sleep(Duration::from_secs(30));
    });

    let launcher_dir = outer.clone();
    let launcher = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        let seen = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let link = loop {
            let seen = seen.clone();
            let mut o = OpenOptions::new("x");
            o.expect_id = Some(cordial_rosemary::RUNTIME_ID.into());
            o.on_event = Arc::new(move |ev| {
                // Never `false` on the way to `true`: somebody who joined a game is signed in.
                assert_ne!(ev.p.get("signed_in"), Some(&false.into()), "the session said signed out");
                seen.lock().unwrap().push(ev.ev.clone())
            });
            match Link::open(&launcher_dir, o) {
                Ok(l) => break l,
                Err(e) => {
                    assert!(Instant::now() < deadline, "launcher never connected: {e}");
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
        };
        // The session's own snapshot carries the version once the runtime has said it.
        while link.snapshot().engine_version.is_none() && !seen.lock().unwrap().iter().any(|e| e == "engine.version") {
            assert!(Instant::now() < deadline, "the runtime's event never came through the session");
            std::thread::sleep(Duration::from_millis(50));
        }
        // A join names a user, and the launcher has to end up knowing it.
        while !link.snapshot().session_state.is_some_and(|s| s.signed_in && s.user_id == Some(7)) {
            assert!(Instant::now() < deadline, "the launcher never heard that somebody is signed in");
            std::thread::sleep(Duration::from_millis(50));
        }
        link.stop(Duration::from_secs(1)).expect("the session should accept a stop");
    });

    let started = Instant::now();
    let summary = run(Config {
        profile: profile.clone(),
        command: vec!["sleep".into(), "60".into()],
        expect_id: Some(cordial_rosemary::RUNTIME_ID.into()),
        exit_record: None,
        connect_within: Duration::from_secs(10),
        outer_dir: Some(outer),
    })
    .unwrap();
    launcher.join().unwrap();
    assert!(started.elapsed() < Duration::from_secs(30), "the stop did not end the runtime");
    assert!(summary.linked);
    assert_eq!(summary.exit_code, None, "a killed process has no exit code");
    assert!(matches!(summary.signal, Some(9 | 15)), "{:?}", summary.signal);
    assert!(summary.stopped);
    drop(runtime);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_runtime_that_ends_before_it_listens_ends_the_session_promptly() {
    let root = std::env::temp_dir().join(format!("cordial-session-early-exit-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let profile = root.join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    std::env::set_var("XDG_DATA_HOME", root.join("data"));
    std::env::set_var("CORDIAL_PLUGIN_DIR", root.join("plugins"));

    let started = Instant::now();
    let summary = run(Config {
        profile,
        command: vec!["true".into()],
        expect_id: None,
        exit_record: None,
        connect_within: Duration::from_secs(30),
        outer_dir: None,
    })
    .unwrap();
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "the session waited {:?} for a link to a runtime that had already exited",
        started.elapsed()
    );
    assert!(!summary.linked);
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_helper_that_outlives_the_runtime_does_not_hold_the_session_open() {
    let root = std::env::temp_dir().join(format!("cordial-session-helper-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let profile = root.join("profile");
    std::fs::create_dir_all(&profile).unwrap();
    std::env::set_var("XDG_DATA_HOME", root.join("data"));
    std::env::set_var("CORDIAL_PLUGIN_DIR", root.join("plugins"));

    let started = Instant::now();
    let summary = run(Config {
        profile,
        command: ["sh", "-c", "sleep 20 & echo last words; exit 7"].map(Into::into).to_vec(),
        expect_id: None,
        exit_record: None,
        connect_within: Duration::from_secs(30),
        outer_dir: None,
    })
    .unwrap();
    assert!(started.elapsed() < Duration::from_secs(10), "the session waited {:?}", started.elapsed());
    assert_eq!(summary.exit_code, Some(7));
    let record = std::fs::read_to_string(&summary.exit_record).unwrap();
    assert!(record.contains("last words"), "{record}");
    let _ = std::fs::remove_dir_all(&root);
}

/// A runtime that never opened its link is still asked to stop, not only
/// killed: `cordial-rosemary` has processes to end first.
#[test]
fn without_a_link_the_runtime_gets_a_signal() {
    use cordial_runtime_link::{Link, OpenOptions};
    let root = std::env::temp_dir().join(format!("cordial-session-nolink-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let profile = root.join("profile");
    let outer = profile.join("runtime").join(cordial_protocol::socket::session_id());
    std::fs::create_dir_all(&profile).unwrap();
    std::env::set_var("XDG_DATA_HOME", root.join("data"));
    std::env::set_var("CORDIAL_PLUGIN_DIR", root.join("plugins"));
    let ready = root.join("ready");

    let (launcher_dir, up) = (outer.clone(), ready.clone());
    let launcher = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            assert!(Instant::now() < deadline, "launcher never connected");
            std::thread::sleep(Duration::from_millis(50));
            if !up.exists() {
                continue;
            }
            let mut o = OpenOptions::new("x");
            o.expect_id = Some(cordial_rosemary::RUNTIME_ID.into());
            if let Ok(link) = Link::open(&launcher_dir, o) {
                link.stop(Duration::from_secs(1)).expect("the session should accept a stop");
                return;
            }
        }
    });
    let script = format!("trap 'exit 7' TERM; : > '{}'; for i in $(seq 200); do sleep 0.1; done", ready.display());
    let summary = run(Config {
        profile,
        command: vec!["sh".into(), "-c".into(), script.into()],
        expect_id: Some(cordial_rosemary::RUNTIME_ID.into()),
        exit_record: None,
        connect_within: Duration::from_secs(30),
        outer_dir: Some(outer),
    })
    .unwrap();
    launcher.join().unwrap();
    let _ = std::fs::remove_dir_all(&root);
    assert!(summary.stopped && !summary.linked);
    assert_eq!(summary.exit_code, Some(7), "it was killed, not asked");
}

/// The other half of keeping the locks from the plugins: the runtime must still
/// get them, or a game would hold no profile. Through the built binary, handed
/// the lock the way the launcher hands it.
#[test]
fn the_runtime_is_handed_the_launchers_lock() {
    let root = std::env::temp_dir().join(format!("cordial-session-lock-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    std::env::set_var("CORDIAL_PROFILE_ROOT", root.join("profiles"));
    let claim = cordial_host_core::profile::acquire("default").unwrap();
    let held = root.join("held");

    let mut session = std::process::Command::new(env!("CARGO_BIN_EXE_cordial-session"));
    session
        .arg("--profile-dir")
        .arg(claim.profile_dir())
        .args(["--", "sh", "-c", "ls -l /proc/self/fd > \"$0\""])
        .arg(&held)
        .env("XDG_DATA_HOME", root.join("data"))
        .env("CORDIAL_PLUGIN_DIR", root.join("plugins"));
    claim.hand_to(&mut session);
    assert!(session.status().unwrap().success());

    let held = std::fs::read_to_string(held).unwrap();
    assert!(held.contains("profiles/default/.lock"), "{held}");
    let _ = std::fs::remove_dir_all(&root);
}
