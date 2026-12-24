//! Proves the settings broker against a separately spawned plugin process: the handshake
//! carries what was on disk, a save lands in the profile, and a plugin asking for another
//! plugin's document gets its own.
//!
//! The last is the one worth having: delete the id check, or add a `plugin` parameter to
//! `settings.get`, and `neighbour`'s secret appears in what this plugin reports.
//!
//! The fixture and this file each name their own fields, so a mismatch between the halves fails
//! rather than passing unexamined.

use cordial_plugins::broker::Broker;
use cordial_plugins::capability::Capability;
use cordial_plugins::host::{authorise, Plugin};
use cordial_plugins::protocol::Response;
use cordial_plugins::settings::{self, Store};
use std::path::PathBuf;

#[test]
fn a_real_plugin_gets_its_own_settings_and_only_its_own() {
    if std::process::Command::new("deno").arg("--version").output().is_err() {
        eprintln!("skipping: deno is not installed");
        return;
    }

    // A scratch profile. Not `CORDIAL_PROFILE_ROOT` and not an environment
    // variable of any kind: a `Store` is handed the directory it works in, the
    // same way the client will be handed the profile it was launched with.
    let profile = std::env::temp_dir().join(format!("cordial-settings-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&profile);
    std::fs::create_dir_all(&profile).unwrap();

    let store = Store::new(&profile);
    store.write("settings-demo", &serde_json::json!({"panel": "presence", "opened": 1})).unwrap();
    store.write("neighbour", &serde_json::json!({"secret": "cookie"})).unwrap();

    let mut broker = Broker::new();
    broker.grant("settings-demo", [Capability::SettingsRead, Capability::SettingsWrite, Capability::Log]);

    let entry = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/settings.ts");
    let mut plugin = Plugin::spawn("settings-demo", &entry).expect("deno should start");
    // Grants first, then the handshake: it is built from the grant, so sending
    // it first would hand the plugin a handshake saying it holds nothing.
    plugin.push(&settings::init_push(Some(&store), &[], "settings-demo", &broker.granted("settings-demo"))).unwrap();

    let mut report = None;
    while let Some(req) = plugin.next_request() {
        let Ok(req) = req else { break };
        if req.method == "log.write" {
            report = Some(req.params["message"].as_str().unwrap_or_default().to_string());
            plugin.reply(&Response::Ok { id: req.id, result: serde_json::Value::Null }).unwrap();
            break;
        }
        let res = match authorise(&mut broker, "settings-demo", &req) {
            Ok(()) => settings::serve(Some(&store), "settings-demo", &req),
            Err(refusal) => refusal,
        };
        plugin.reply(&res).unwrap();
    }
    plugin.kill();

    let report = report.expect("the plugin should have reported what it saw");
    let report: serde_json::Value = serde_json::from_str(&report).unwrap_or_else(|e| panic!("{e}; got: {report}"));

    // The handshake, so the common case costs no round trip.
    assert_eq!(
        report["handshakeSaw"],
        serde_json::json!({"panel": "presence", "opened": 1}),
        "the handshake should have carried what was on disk; got {report}"
    );

    // The escape attempt. `neighbour`'s document is on disk and the plugin
    // asked for it by name three different ways.
    let nosey = &report["askingForNeighbourReturned"];
    assert!(nosey.get("secret").is_none(), "a plugin read another plugin's settings: {report}");
    assert_eq!(
        nosey["panel"], "presence",
        "asking for another plugin should return the caller's own document; got {report}"
    );
    assert_eq!(store.read("neighbour").unwrap()["secret"], "cookie", "and the neighbour's document must be untouched");

    // The save, checked both as the plugin read it back and as it sits on
    // disk, in the profile, under the plugin's own id.
    assert_eq!(report["afterSaving"], serde_json::json!({"panel": "flags", "opened": 4}));
    let on_disk: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(profile.join("plugins/settings-demo/settings.json")).unwrap())
            .unwrap();
    assert_eq!(on_disk, serde_json::json!({"panel": "flags", "opened": 4}));

    let _ = std::fs::remove_dir_all(&profile);
}
