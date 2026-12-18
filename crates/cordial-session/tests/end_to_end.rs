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
    let runtime_dir = profile.join("runtime");
    let serving = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(10);
        let dir = loop {
            let found = std::fs::read_dir(&runtime_dir).ok().and_then(|mut d| d.next()).and_then(|e| e.ok()).map(|e| e.path());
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
        server.publish_game_joined(
            GameJoined { place_id: 42, universe_id: None, job_id: Some("abc".into()), at: 5000 },
            cordial_protocol::msg::SessionState { signed_in: true, user_id: Some(7) },
        );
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
    })
    .unwrap();
    serving.join().unwrap();

    assert!(summary.linked, "the session should have connected to the runtime");
    assert_eq!(summary.exit_code, Some(0));
    // engine.version and game.presence become core events; game.joined only
    // updates the state.
    assert_eq!(summary.forwarded, 2, "{summary:?}");
    let record: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&summary.exit_record).unwrap()).unwrap();
    assert_eq!(record["code"], 0);
    assert_eq!(record["linked"], true);
    let _ = std::fs::remove_dir_all(&root);
}
