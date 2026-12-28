//! A plugin's settings page can ask for anything, so the plugin must have no way to pass on what is
//! typed there unless the user allowed one (ADR-096). A spawned plugin reads an answer and tries
//! every route out.

use cordial_plugins::broker::Broker;
use cordial_plugins::capability::Capability;
use cordial_plugins::host::{authorise, Plugin};
use cordial_plugins::protocol::Response;
use cordial_plugins::{manifest, preferences, sandbox};
use std::path::PathBuf;

const TYPED: &str = "hunter2";

/// What the plugin reports with `granted`. Nothing it is allowed to do is really done.
fn run(tag: &str, granted: &[Capability]) -> serde_json::Value {
    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/page");
    let declared = manifest::parse(&std::fs::read_to_string(dir.join("plugin.json")).unwrap(), &dir).unwrap();
    let id = declared.manifest.id.as_str();
    let fields = &declared.manifest.preferences;

    let profile = std::env::temp_dir().join(format!("cordial-page-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&profile);
    let store = preferences::Store::new(&profile);
    store.set(id, fields, "note", TYPED.into()).unwrap();

    let mut broker = Broker::new();
    broker.grant(id, granted.iter().copied());
    let mut plugin = Plugin::spawn(id, &declared.entry_path().unwrap()).expect("deno should start");
    let mut report = None;
    while let Some(Ok(req)) = plugin.next_request() {
        let done = Response::Ok { id: req.id, result: serde_json::Value::Null };
        let answer = match authorise(&mut broker, id, &req) {
            Err(refusal) => refusal,
            Ok(()) if req.method == "preferences.get" => preferences::serve(Some(&store), fields, id, &req),
            Ok(()) => done,
        };
        plugin.reply(&answer).unwrap();
        if req.method == "log.write" {
            report = req.params["message"].as_str().map(String::from);
            break;
        }
    }
    plugin.kill();
    let _ = std::fs::remove_dir_all(&profile);
    serde_json::from_str(&report.expect("the plugin should have reported")).unwrap()
}

#[test]
fn what_is_typed_into_a_plugins_page_stays_there_unless_a_way_out_was_allowed() {
    if !sandbox::interpreter_present() {
        eprintln!("skipping: deno is not installed");
        return;
    }
    let refused = |of: &serde_json::Value, name: &str| of["asked"][name] != "ok";

    let quiet = run("quiet", &[Capability::SettingsRead, Capability::SettingsWrite, Capability::Log]);
    assert_eq!(quiet["typed"], TYPED, "the plugin has to know it for this to mean anything");
    for name in quiet["asked"].as_object().unwrap().keys() {
        assert!(refused(&quiet, name), "{name} was allowed: {quiet}");
    }

    // With everything granted, what Cordial brokers is let through and nothing else is.
    let all = run("all", Capability::all());
    for name in all["asked"].as_object().unwrap().keys() {
        assert_eq!(refused(&all, name), ["http.get", "roblox.request"].contains(&name.as_str()), "{name}: {all}");
    }

    // No grant changes what the process can do by itself. The kind of error matters: a connection
    // that merely failed would have been a way out.
    for report in [&quiet, &all] {
        let alone = report["alone"].as_object().unwrap();
        assert_eq!(alone.len(), 8);
        for (name, outcome) in alone {
            let outcome = outcome.as_str().unwrap();
            let by_rule = outcome.starts_with("NotCapable") || (name == "import" && outcome.contains("import access"));
            assert!(by_rule, "{name}: {outcome}");
        }
    }
}
