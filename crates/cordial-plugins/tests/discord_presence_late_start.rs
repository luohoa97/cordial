//! Runs the real `plugins/discord-presence` plugin the way the reconciler starts it while the
//! client is already up (ADR-038): no `client.launch` arrives, because that went out once,
//! before this process existed.

use cordial_plugins::host::{kill_process_group, Plugin};
use cordial_plugins::protocol::Response;
use cordial_plugins::{manifest, settings};
use std::path::PathBuf;
use std::sync::mpsc::{channel, RecvTimeoutError};
use std::time::Duration;

#[test]
fn presence_is_published_when_the_plugin_starts_after_the_client_launched() {
    if std::process::Command::new("deno").arg("--version").output().is_err() {
        eprintln!("skipping: deno is not installed");
        return;
    }

    let found = manifest::discover(&PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins"));
    let plugin = found.iter().find(|p| p.manifest.id == "discord-presence").expect("the shipped plugin");
    let mut proc = Plugin::spawn("discord-presence", &plugin.entry_path().unwrap()).expect("deno should start");
    proc.push(&settings::init_push(None, &[], "discord-presence", &plugin.requested)).unwrap();

    // A plugin with nothing to say leaves `next_request` waiting, so end its process after a
    // while and let the assertion report it.
    let pid = proc.pid();
    let (finished, waiting) = channel::<()>();
    let watchdog = std::thread::spawn(move || {
        if waiting.recv_timeout(Duration::from_secs(30)) == Err(RecvTimeoutError::Timeout) {
            kill_process_group(pid);
        }
    });

    let mut called = Vec::new();
    while let Some(Ok(req)) = proc.next_request() {
        proc.reply(&Response::Ok { id: req.id, result: serde_json::Value::Null }).unwrap();
        let done = req.method == "presence.set";
        called.push(req.method);
        if done {
            break;
        }
    }
    drop(finished);
    watchdog.join().unwrap();
    proc.kill();

    assert!(called.iter().any(|m| m == "presence.set"), "the plugin never published a presence; it called {called:?}");
}
