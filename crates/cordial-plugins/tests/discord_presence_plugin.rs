//! Runs the real `plugins/discord-presence` plugin end to end: discovered
//! from disk, granted exactly what it requests, spawned as a real Deno
//! process with no permissions, driven by real lifecycle pushes, and its
//! `presence.set`/`presence.clear` calls followed all the way through
//! `authorise` and `DiscordPresence` to Discord's actual IPC wire framing —
//! landing on a local Unix-socket test double standing in for Discord.
//!
//! That last part is the honest limit of what this test proves. It shows the
//! whole brokered path is wired correctly and speaks the framing Discord's
//! IPC documents; it does not and cannot show a real Discord client rendering
//! the activity, because no Discord client is running in this environment.
//! See the written report for that caveat stated plainly, per AGENTS.md.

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

/// A local stand-in for Discord's IPC server: accepts one connection,
/// acknowledges the handshake, then acknowledges and forwards every
/// SET_ACTIVITY frame it is sent (both a real activity and the `null`
/// activity `presence.clear` sends) until told to stop.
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

    // **A deadline, because without one a drifted log line hangs rather than
    // fails.** This loop ends when the plugin says it cleared its presence,
    // and it matches that on the text of a log message. When the plugin's
    // wording changed the match stopped firing -- and the plugin now re-sends
    // its presence every twenty seconds, so it never falls silent and
    // `next_request` never returns `None`. The suite sat on this one test for
    // nearly three hours before anyone looked. A test that fails is a result;
    // a test that hangs stops the run that would have told you.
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
    // Pinned to the real registered application rather than left loose. The
    // plugin takes this from its `client_id` preference when the user has set
    // one, and this test grants `settings.read` with no store behind it, so
    // `preferences` arrives null and the shipped default is what reaches the
    // wire. That is the path almost every user is on, and a typo in the
    // constant would otherwise only show up as Discord quietly displaying
    // nothing.
    assert_eq!(handshake["client_id"], "1543200871767212062");

    let (op, set_activity) = rx.recv().unwrap();
    assert_eq!(op, 1);
    assert_eq!(set_activity["cmd"], "SET_ACTIVITY");
    let activity = &set_activity["args"]["activity"];

    // **No `details` and no `state`, and that is the assertion.** This test
    // used to require "Using Cordial" / "Starting up", and both are gone: the
    // state only ever advanced on `client.ready`, an event that does not
    // always arrive, so the presence could sit on "Starting up" for a whole
    // session. Discord renders "Playing Cordial" from the application itself,
    // which is the same claim without a way to be wrong. Asserting their
    // absence keeps a well-meaning re-add from putting a staleable line back.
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
