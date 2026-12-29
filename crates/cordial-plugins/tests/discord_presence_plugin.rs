//! Runs the real `plugins/discord-presence` plugin end to end: discovered from disk, granted what
//! it requests, run by a real Deno with no permissions, and followed through `authorise` and
//! `DiscordPresence` to IPC frames on a Unix-socket stand-in for Discord.
//!
//! It shows the brokered path and the framing, not that a real Discord client renders the
//! activity.

#![allow(unsafe_code)] // Tests set the environment, see ADR-036.

use cordial_plugins::broker::Broker;
use cordial_plugins::core_events::{self, CoreEvent};
use cordial_plugins::host::{authorise, Plugin};
use cordial_plugins::presence::{DiscordPresence, PresencePayload};
use cordial_plugins::protocol::{Push, Response};
use cordial_plugins::{capability::Capability, manifest, preferences, settings};
use serde_json::Value;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

fn write_frame(stream: &mut UnixStream, opcode: u32, body: &Value) {
    let bytes = serde_json::to_vec(body).unwrap();
    stream.write_all(&opcode.to_le_bytes()).unwrap();
    stream.write_all(&(bytes.len() as u32).to_le_bytes()).unwrap();
    stream.write_all(&bytes).unwrap();
}

fn read_frame(stream: &mut UnixStream) -> (u32, Value) {
    let mut header = [0u8; 8];
    stream.read_exact(&mut header).unwrap();
    let opcode = u32::from_le_bytes(header[0..4].try_into().unwrap());
    let len = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body).unwrap();
    (opcode, serde_json::from_slice(&body).unwrap())
}

/// Stands in for Discord's IPC server: one connection, handshake acknowledged, then every
/// SET_ACTIVITY (a `presence.clear` sends a `null` one) acknowledged and forwarded.
fn spawn_fake_discord(path: PathBuf, frames_expected: usize) -> std::sync::mpsc::Receiver<(u32, Value)> {
    let listener = UnixListener::bind(&path).unwrap();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let (op, handshake) = read_frame(&mut stream);
        tx.send((op, handshake)).unwrap();
        write_frame(&mut stream, 1, &serde_json::json!({"evt": "READY"}));

        for _ in 0..frames_expected {
            let (op, frame) = read_frame(&mut stream);
            tx.send((op, frame)).unwrap();
            write_frame(&mut stream, 1, &serde_json::json!({"evt": null}));
        }
    });
    rx
}

#[test]
fn discord_presence_follows_lifecycle_events_all_the_way_to_the_wire() {
    if std::process::Command::new("deno").arg("--version").output().is_err() {
        eprintln!("skipping: deno is not installed");
        return;
    }

    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
    let found = manifest::discover(&root);
    let plugin = found
        .iter()
        .find(|p| p.manifest.id == "discord-presence")
        .expect("the shipped discord-presence plugin should be discoverable");
    assert!(plugin.requested.contains(&Capability::LifecycleRead));
    assert!(plugin.requested.contains(&Capability::PresenceSet));

    let dir = std::env::temp_dir().join(format!("cordial-discord-presence-plugin-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("XDG_RUNTIME_DIR", &dir) };
    // Two frames expected: the "launch" presence.set and the "shutdown"
    // presence.clear (which sends activity: null through the same op).
    let rx = spawn_fake_discord(dir.join("discord-ipc-0"), 2);

    let mut broker = Broker::new();
    broker.grant("discord-presence", plugin.requested.iter().copied());
    let mut presence = DiscordPresence::new();

    let entry = plugin.entry_path().unwrap();
    let mut proc = Plugin::spawn("discord-presence", &entry).expect("deno should start");
    proc.push(&settings::init_push(None, &[], "discord-presence", &broker.granted("discord-presence"))).unwrap();
    let lifecycle = |name| Push { event: CoreEvent::new(name, Value::Null).wire_name(), payload: Value::Null };

    let mut logs: Vec<String> = Vec::new();
    let mut sent_launch = false;
    let mut sent_shutdown = false;

    // **A deadline, or a drifted log line hangs rather than fails.** The loop ends on the text of
    // the plugin's log message, and the plugin re-sends its presence every twenty seconds, so
    // `next_request` never returns `None`.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);

    while let Some(req) = proc.next_request() {
        let Ok(req) = req else { break };
        assert!(
            std::time::Instant::now() < deadline,
            "the plugin never reported clearing its presence within 60s. Its log said:\n{}",
            logs.join("\n")
        );

        if req.method == "log.write" {
            let message = req.params["message"].as_str().unwrap_or_default().to_string();
            proc.reply(&Response::Ok { id: req.id, result: Value::Null }).unwrap();

            if message.contains("lifecycle.subscribe came back: ok") && !sent_launch {
                sent_launch = true;
                proc.push(&lifecycle(core_events::CLIENT_LAUNCH)).unwrap();
            }
            if message.contains("presence.set (cordial/client.launch) came back: ok") && !sent_shutdown {
                sent_shutdown = true;
                proc.push(&lifecycle(core_events::CLIENT_SHUTDOWN)).unwrap();
            }
            logs.push(message);
            if logs.iter().any(|l| l.contains("presence.clear on shutdown came back")) {
                break;
            }
            continue;
        }

        let res = match authorise(&mut broker, "discord-presence", &req) {
            Err(refusal) => refusal,
            Ok(()) => {
                let done = match req.method.as_str() {
                    "presence.set" => PresencePayload::parse(&req.params).and_then(|p| presence.set(&p)),
                    "presence.clear" => presence.clear(),
                    "lifecycle.subscribe" => Ok(()),
                    other => Err(format!("this test serves no {other:?}")),
                };
                match done {
                    Ok(()) => Response::Ok { id: req.id, result: Value::Null },
                    Err(message) => Response::Error { id: req.id, message },
                }
            }
        };
        proc.reply(&res).unwrap();
    }
    proc.kill();

    let joined = logs.join("\n");
    assert!(joined.contains("lifecycle.subscribe came back: ok"), "got:\n{joined}");
    assert!(joined.contains("presence.set (cordial/client.launch) came back: ok"), "got:\n{joined}");
    assert!(joined.contains("presence.clear on shutdown came back: ok"), "got:\n{joined}");

    // And the wire: the fake Discord actually received a well-formed
    // handshake and both frames, in the shape DiscordPresence promises.
    let (op, handshake) = rx.recv().unwrap();
    assert_eq!(op, 0);
    assert_eq!(handshake["v"], 1);
    // The real registered application id. `preferences` is null here (no store behind
    // `settings.read`), so the shipped default reaches the wire, as for almost every user.
    assert_eq!(handshake["client_id"], "1543200871767212062");

    let (op, set_activity) = rx.recv().unwrap();
    assert_eq!(op, 1);
    assert_eq!(set_activity["cmd"], "SET_ACTIVITY");
    let activity = &set_activity["args"]["activity"];

    // **No `details` and no `state`.** Do not re-add a "Starting up" line: it would only advance
    // on `client.ready`, which nothing publishes. Discord already renders "Playing Cordial".
    assert!(activity["details"].is_null(), "no details outside a game: {activity}");
    assert!(activity["state"].is_null(), "no state outside a game: {activity}");

    // The elapsed timer is what is left, and it is the whole presence.
    assert!(
        activity["timestamps"]["start"].is_u64(),
        "an elapsed timer is the one thing Cordial's own presence shows: {activity}"
    );

    // Cordial's own link rides on every activity, in a game or not. Outside
    // one there is no place id, so it is the only button.
    assert_eq!(
        activity["buttons"],
        serde_json::json!([{ "label": "Cordial on GitHub", "url": "https://github.com/luohoa97/cordial" }]),
        "got: {activity}"
    );

    let (op, clear_activity) = rx.recv().unwrap();
    assert_eq!(op, 1);
    assert_eq!(clear_activity["cmd"], "SET_ACTIVITY");
    assert!(clear_activity["args"]["activity"].is_null(), "clearing must send a null activity: {clear_activity}");

    let _ = std::fs::remove_dir_all(&dir);
}

/// Runs the shipped plugin with `answers` saved as its preferences, and returns what it asked
/// `presence.set` for after each of `games`, each one a `cordial/game.presence` payload.
fn presences(label: &str, answers: Value, games: &[Value]) -> Vec<Value> {
    presences_edited(label, answers, Value::Null, games)
}

/// As [`presences`], with `edit` saved over the answers while the plugin runs, after its first send.
fn presences_edited(label: &str, answers: Value, edit: Value, games: &[Value]) -> Vec<Value> {
    let found = manifest::discover(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins"));
    let plugin = found.iter().find(|p| p.manifest.id == "discord-presence").unwrap();
    let declared = &plugin.manifest.preferences;

    let dir = std::env::temp_dir().join(format!("cordial-discord-presence-{label}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    // `set` refuses a key or a value the manifest does not declare, so this also checks the schema.
    let saved = preferences::Store::new(&dir);
    for (key, value) in answers.as_object().unwrap() {
        saved.set("discord-presence", declared, key, value.clone()).unwrap();
    }

    let mut broker = Broker::new();
    broker.grant("discord-presence", plugin.requested.iter().copied());
    let mut proc = Plugin::spawn("discord-presence", &plugin.entry_path().unwrap()).expect("deno should start");
    let store = settings::Store::new(&dir);
    proc.push(&settings::init_push(Some(&store), declared, "discord-presence", &broker.granted("discord-presence")))
        .unwrap();

    let launch = CoreEvent::new(core_events::CLIENT_LAUNCH, Value::Null).wire_name();
    let game = CoreEvent::new(core_events::GAME_PRESENCE, Value::Null).wire_name();
    let mut games = games.iter();
    let mut sent = Vec::new();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while let Some(Ok(req)) = proc.next_request() {
        assert!(std::time::Instant::now() < deadline, "only {} presences in 60s: {sent:?}", sent.len());
        if req.method == "preferences.get" {
            proc.reply(&preferences::serve(Some(&saved), declared, "discord-presence", &req)).unwrap();
            continue;
        }
        proc.reply(&Response::Ok { id: req.id, result: Value::Null }).unwrap();
        match req.method.as_str() {
            "lifecycle.subscribe" => proc.push(&Push { event: launch.clone(), payload: Value::Null }).unwrap(),
            "presence.set" => {
                authorise(&mut broker, "discord-presence", &req).expect("the plugin holds presence.set");
                PresencePayload::parse(&req.params).expect("the broker should accept what the plugin sends");
                sent.push(req.params);
                if sent.len() == 1 {
                    for (key, value) in edit.as_object().into_iter().flatten() {
                        saved.set("discord-presence", declared, key, value.clone()).unwrap();
                    }
                }
                let Some(next) = games.next() else { break };
                proc.push(&Push { event: game.clone(), payload: next.clone() }).unwrap();
            }
            _ => {}
        }
    }
    proc.kill();
    let _ = std::fs::remove_dir_all(&dir);
    assert!(games.next().is_none() && !sent.is_empty(), "the plugin stopped early: {sent:?}");
    // The first is the launch, before any game.
    sent.remove(0);
    sent
}

/// An experience as `cordial-runtime`'s `game_log` publishes it, with `set` being what the game
/// printed itself.
fn in_game(name: &str, creator: &str, set: Value) -> Value {
    let mut event = serde_json::json!({"place_id": 7, "job_id": "3182c122-8e1c-4f50-b0ac-6fb67ba0082f",
        "small_image_key": "roblox", "small_text": "Roblox"});
    let mut filled = vec!["small_text"];
    let mut own = serde_json::json!({ "experience": name });
    let mut ours = vec![("details", name.to_string())];
    if !creator.is_empty() {
        own["creator"] = creator.into();
        ours.push(("state", format!("by {creator}")));
    }
    for (key, text) in ours {
        event[key] = text.into();
        filled.push(key);
    }
    for (key, value) in set.as_object().unwrap() {
        event[key.as_str()] = value.clone();
        filled.retain(|k| k != key);
    }
    own["filled"] = filled.into();
    event["cordial"] = own;
    event
}

/// The three lines the templates reach, `null` where nothing was sent.
fn lines(sent: &Value) -> [Value; 3] {
    ["details", "state", "small_text"].map(|k| sent[k].clone())
}

#[test]
fn templates_replace_cordials_own_lines_and_nothing_a_game_said() {
    if std::process::Command::new("deno").arg("--version").output().is_err() {
        eprintln!("skipping: deno is not installed");
        return;
    }
    use serde_json::json;
    let games = [
        in_game("Obby", "Ann", json!({})),
        in_game("Obby", "Ann", json!({"details": "Lobby", "small_text": "Level 3"})),
        in_game("Obby", "Ann", json!({"details": "", "state": ""})),
        in_game("Obby", "", json!({})),
        // Twenty emoji of two UTF-16 units each, to straddle the cut.
        in_game(&"\u{1F3AE}".repeat(20), "Ann", json!({})),
        // Left the game.
        json!({}),
        // A game that sets everything else the plugin forwards.
        in_game(
            "Obby",
            "Ann",
            json!({"large_image_key": "a1", "large_text": "Map", "small_image_key": "a2",
                "small_text": "Level 3", "start": 100, "end": 200}),
        ),
    ];

    // The control: with nothing set, the whole payload is the event's own fields under Cordial's
    // application id. `start` is the plugin's clock unless the event names one.
    let sent = presences("defaults", json!({}), &games);
    assert_eq!(sent.len(), games.len());
    for (mut sent, event) in sent.into_iter().zip(&games) {
        let mut expected = event.clone();
        let expected_fields = expected.as_object_mut().unwrap();
        expected_fields.remove("cordial");
        expected_fields.insert("client_id".into(), "1543200871767212062".into());
        if !expected_fields.contains_key("start") {
            let clock = sent.as_object_mut().unwrap().remove("start");
            assert!(clock.is_some_and(|s| s.is_u64()), "no timer: {sent}");
        }
        assert_eq!(sent, expected, "defaults changed the payload");
    }

    let sent = presences(
        "templates",
        json!({
            "details_template": "{experience} by {creator}",
            "state_template": "by {creator}",
            "small_text_template": "In {experience}",
        }),
        &games,
    );
    let got: Vec<_> = sent.iter().map(lines).collect();
    assert_eq!(got[0], [json!("Obby by Ann"), json!("by Ann"), json!("In Obby")]);
    assert_eq!(got[1], [json!("Lobby"), json!("by Ann"), json!("Level 3")]);
    assert_eq!(got[2], [json!(""), json!(""), json!("In Obby")]);
    // No creator: neither template that needs one is used, so no "by " is published.
    assert_eq!(got[3], [json!("Obby"), Value::Null, json!("In Obby")]);
    assert_eq!(got[5], [Value::Null, Value::Null, Value::Null]);

    // 121 characters before the name, so the 128th falls inside the run of emoji.
    let long = "x".repeat(121);
    let sent = presences(
        "long",
        json!({"details_template": format!("{long}{{experience}}"), "state_template": "{experiense}"}),
        &games[4..5],
    );
    assert_eq!(sent[0]["details"], format!("{long}{}", "\u{1F3AE}".repeat(7)));
    // A misspelt placeholder is not printed raw.
    assert_eq!(sent[0]["state"], "by Ann");

    // Text without a placeholder shows outside a game too.
    let sent = presences("plain", json!({"state_template": "On Linux"}), &games[5..]);
    assert_eq!(sent[0]["state"], "On Linux");
}

#[test]
fn each_button_switch_removes_its_own_button_only() {
    if std::process::Command::new("deno").arg("--version").output().is_err() {
        eprintln!("skipping: deno is not installed");
        return;
    }
    let games = [in_game("Obby", "Ann", serde_json::json!({}))];
    let sent = presences("button", serde_json::json!({"game_button": false}), &games);
    assert!(sent[0].get("place_id").is_none() && sent[0].get("job_id").is_none(), "got: {}", sent[0]);
    assert_eq!(sent[0]["details"], "Obby");
    assert!(sent[0].get("cordial_button").is_none(), "one switch must not move the other: {}", sent[0]);

    let sent = presences("cordial-button", serde_json::json!({"cordial_button": false}), &games);
    assert_eq!(sent[0]["cordial_button"], false);
    assert_eq!(sent[0]["place_id"], 7);
}

#[test]
fn button_texts_are_filled_in_and_cut_to_what_discord_takes() {
    if std::process::Command::new("deno").arg("--version").output().is_err() {
        eprintln!("skipping: deno is not installed");
        return;
    }
    let games = [
        in_game("Obby", "Ann", serde_json::json!({})),
        in_game(&"\u{1F3AE}".repeat(20), "Ann", serde_json::json!({})),
        serde_json::json!({}),
    ];
    let answers = serde_json::json!({"join_label": "Join {experience}", "cordial_label": "My launcher"});
    let sent = presences("labels", answers, &games);
    let labels: Vec<_> = sent.iter().map(|s| (s["join_label"].clone(), s["cordial_label"].clone())).collect();
    let own = Value::from("My launcher");
    assert_eq!(labels[0], ("Join Obby".into(), own.clone()));
    // Five for "Join ", and thirteen emoji of two units each make 31.
    assert_eq!(labels[1], (format!("Join {}", "\u{1F3AE}".repeat(13)).into(), own.clone()));
    // No game, so no name to fill in: Cordial's own text is used.
    assert_eq!(labels[2], (Value::Null, own));
    assert!(sent.iter().all(|s| s.get("page_label").is_none()), "blank must send nothing: {sent:?}");
}

#[test]
fn a_games_own_text_overrides_the_default_and_an_edit_shows_on_the_next_send() {
    if std::process::Command::new("deno").arg("--version").output().is_err() {
        eprintln!("skipping: deno is not installed");
        return;
    }
    use serde_json::json;
    let elsewhere = |mut event: Value| {
        event["place_id"] = 8.into();
        event
    };
    let games = [
        in_game("Obby", "Ann", json!({})),
        elsewhere(in_game("Obby", "Ann", json!({}))),
        in_game("Obby", "Ann", json!({"details": "Lobby"})),
    ];
    let answers = json!({
        "details_template": "Playing {experience}",
        "state_template": "Default",
        // The blank second part keeps the default; the second line for place 7 and the junk are ignored.
        "games": ["7 | Climbing {experience} |", "7 | Later", "not a place"],
    });
    let sent = presences("games", answers, &games);
    let got: Vec<_> = sent.iter().map(|s| (s["details"].clone(), s["state"].clone())).collect();
    assert_eq!(got[0], ("Climbing Obby".into(), "Default".into()));
    assert_eq!(got[1], ("Playing Obby".into(), "Default".into()));
    // A game's own line wins over its template too.
    assert_eq!(got[2], ("Lobby".into(), "Default".into()));

    let sent = presences_edited(
        "edited",
        json!({"state_template": "Before"}),
        json!({"state_template": "For {elapsed}"}),
        &[in_game("Obby", "Ann", json!({"start": 100}))],
    );
    let state = sent[0]["state"].as_str().unwrap();
    assert!(state.starts_with("For ") && state.ends_with('m') && state.contains("h "), "{state}");
}
