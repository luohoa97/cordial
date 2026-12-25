//! Runs the real `plugins/discord-presence` plugin end to end: discovered from disk, granted what
//! it requests, run by a real Deno with no permissions, and followed through `authorise` and
//! `DiscordPresence` to IPC frames on a Unix-socket stand-in for Discord.
//!
//! It shows the brokered path and the framing, not that a real Discord client renders the
//! activity.

use cordial_plugins::broker::Broker;
use cordial_plugins::core_events::{self, CoreEvent};
use cordial_plugins::host::{authorise, Plugin};
use cordial_plugins::presence::{DiscordPresence, PresencePayload};
use cordial_plugins::protocol::{Push, Response};
use cordial_plugins::{capability::Capability, manifest, settings};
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
    std::env::set_var("XDG_RUNTIME_DIR", &dir);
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
