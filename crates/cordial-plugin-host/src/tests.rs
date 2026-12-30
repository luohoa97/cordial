#![allow(unsafe_code)] // Tests set the environment, see ADR-036.

use super::*;

fn call(method: &str, params: serde_json::Value) -> Request {
    Request { id: 1, method: method.into(), params }
}

fn scratch_store(tag: &str) -> Store {
    let dir = std::env::temp_dir().join(format!("cordial-plugin-host-test-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Store::new(dir)
}

/// A plugin's own installed directory, standing in for `plugin.dir` —
/// `assets.override` resolves relative to this.
fn scratch_plugin_dir(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cordial-plugin-host-dir-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

// XDG_RUNTIME_DIR is process-wide and tests run in parallel, so tests that point
// it at a scratch directory take this.
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn presence_set_fails_honestly_when_discord_is_not_running() {
    // With no Discord IPC socket, dispatch must answer Error, never claim a
    // success it did not have.
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = std::env::temp_dir().join(format!("cordial-plugin-host-no-discord-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("XDG_RUNTIME_DIR", &dir) };

    let store = scratch_store("presence-set");
    let mut presence = DiscordPresence::new();
    let shared = Shared::new();
    let plugin_dir = scratch_plugin_dir("presence-set");
    let req =
        call("presence.set", serde_json::json!({"client_id": "1234567890123456", "details": "Playing Baseplate"}));
    let res = dispatch("discord-presence", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
    match res {
        Response::Error { message, .. } => assert!(message.contains("not running"), "{message}"),
        other => panic!("expected an honest failure with no Discord listening, got {other:?}"),
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn presence_clear_is_a_quiet_no_op_when_nothing_was_ever_set() {
    let _guard = ENV_LOCK.lock().unwrap();
    let dir = std::env::temp_dir().join(format!("cordial-plugin-host-clear-noop-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::set_var("XDG_RUNTIME_DIR", &dir) };

    let store = scratch_store("presence-clear");
    let mut presence = DiscordPresence::new();
    let shared = Shared::new();
    let plugin_dir = scratch_plugin_dir("presence-clear");
    let req = call("presence.clear", serde_json::Value::Null);
    let res = dispatch("discord-presence", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
    assert!(matches!(res, Response::Ok { .. }), "{res:?}");

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_malformed_presence_payload_is_an_error_not_a_panic() {
    let store = scratch_store("presence-bad-payload");
    let mut presence = DiscordPresence::new();
    let shared = Shared::new();
    let plugin_dir = scratch_plugin_dir("presence-bad-payload");
    let req = call("presence.set", serde_json::json!({"client_id": "not-a-snowflake"}));
    let res = dispatch("discord-presence", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
    match res {
        Response::Error { message, .. } => assert!(message.contains("snowflake"), "{message}"),
        other => panic!("expected a parse error, got {other:?}"),
    }
}

#[test]
fn lifecycle_subscribe_acknowledges_the_capability() {
    let store = scratch_store("lifecycle-subscribe");
    let mut presence = DiscordPresence::new();
    let shared = Shared::new();
    let plugin_dir = scratch_plugin_dir("lifecycle-subscribe");
    let req = call("lifecycle.subscribe", serde_json::Value::Null);
    let res = dispatch("some-plugin", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
    assert!(matches!(res, Response::Ok { .. }), "{res:?}");
}

#[test]
fn an_unimplemented_method_still_says_so_rather_than_pretending() {
    let store = scratch_store("unimplemented");
    let mut presence = DiscordPresence::new();
    let shared = Shared::new();
    let plugin_dir = scratch_plugin_dir("unimplemented");
    // `flags.setDynamic` has nowhere to route (ADR-001, ADR-003), so it answers
    // "not implemented".
    let req = call("flags.setDynamic", serde_json::json!({"key": "DFFlagX", "value": "true"}));
    let res = dispatch("some-plugin", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
    match res {
        Response::Error { message, .. } => assert!(message.contains("not implemented yet"), "{message}"),
        other => panic!("expected the not-implemented-yet stub, got {other:?}"),
    }
}

#[test]
fn notify_send_without_a_summary_is_refused_before_touching_the_bus() {
    // The shape check comes before `notify::send` opens a connection, so this
    // needs no session bus.
    let store = scratch_store("notify-no-summary");
    let mut presence = DiscordPresence::new();
    let shared = Shared::new();
    let plugin_dir = scratch_plugin_dir("notify-no-summary");
    let req = call("notify.send", serde_json::json!({"body": "no summary here"}));
    let res = dispatch("some-plugin", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
    match res {
        Response::Error { message, .. } => assert!(message.contains("summary"), "{message}"),
        other => panic!("expected a shape refusal, got {other:?}"),
    }
}

#[test]
fn url_open_refuses_a_non_http_scheme_through_the_real_dispatch() {
    // ADR-007's `UrlOpen` case: granted but malicious, refused by the real
    // dispatch.
    let store = scratch_store("url-open-bad-scheme");
    let mut presence = DiscordPresence::new();
    let shared = Shared::new();
    let plugin_dir = scratch_plugin_dir("url-open-bad-scheme");
    let req = call("url.open", serde_json::json!({"url": "file:///etc/passwd"}));
    let res = dispatch("some-plugin", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
    match res {
        Response::Error { message, .. } => assert!(message.contains("refused"), "{message}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// Stands in for the runtime. Installed once for the whole test binary,
/// since the host's environment is process-global.
struct Fake {
    overlays: Mutex<BTreeMap<String, PathBuf>>,
    flag_writes: Mutex<Vec<(String, BTreeMap<String, String>)>>,
}

impl HostEnv for Fake {
    fn profile(&self) -> PathBuf {
        std::env::temp_dir().join("cordial-plugin-host-test-profile")
    }
    fn plugin_dirs(&self) -> [PathBuf; 2] {
        Default::default()
    }
    fn resolved_flags(&self) -> Vec<FlagEntry> {
        vec![FlagEntry { key: "FFlagFoo".into(), value: "true".into(), source: "user".into() }]
    }
    fn write_plugin_flags(&self, id: &str, values: &BTreeMap<String, String>) -> Result<(), String> {
        self.flag_writes.lock().unwrap().push((id.to_string(), values.clone()));
        Ok(())
    }
    fn session_state(&self) -> cordial_plugins::state::SessionState {
        Default::default()
    }
    /// Refuses the id `refused`, as a runtime with no asset layer refuses all.
    fn register_overlay(&self, id: &str, dir: PathBuf) -> Result<(), String> {
        if id == "refused" {
            return Err("this runtime cannot replace assets".to_string());
        }
        self.overlays.lock().unwrap().insert(id.to_string(), dir);
        Ok(())
    }
    fn unregister_overlay(&self, id: &str) {
        self.overlays.lock().unwrap().remove(id);
    }
    fn mirror_core_event(&self, _: &str, _: &serde_json::Value) {}
}

static FAKE: OnceLock<&'static Fake> = OnceLock::new();

/// Install the fake on first use and hand back a handle to it. `install`
/// takes a `Box`, so the handle is a second reference to a leaked copy
/// rather than a downcast.
fn fake() -> &'static Fake {
    FAKE.get_or_init(|| {
        struct Forward(&'static Fake);
        impl HostEnv for Forward {
            fn profile(&self) -> PathBuf {
                self.0.profile()
            }
            fn plugin_dirs(&self) -> [PathBuf; 2] {
                self.0.plugin_dirs()
            }
            fn resolved_flags(&self) -> Vec<FlagEntry> {
                self.0.resolved_flags()
            }
            fn write_plugin_flags(&self, id: &str, v: &BTreeMap<String, String>) -> Result<(), String> {
                self.0.write_plugin_flags(id, v)
            }
            fn session_state(&self) -> cordial_plugins::state::SessionState {
                self.0.session_state()
            }
            fn register_overlay(&self, id: &str, d: PathBuf) -> Result<(), String> {
                self.0.register_overlay(id, d)
            }
            fn unregister_overlay(&self, id: &str) {
                self.0.unregister_overlay(id)
            }
            fn mirror_core_event(&self, n: &str, p: &serde_json::Value) {
                self.0.mirror_core_event(n, p)
            }
        }
        let f: &'static Fake =
            Box::leak(Box::new(Fake { overlays: Mutex::new(BTreeMap::new()), flag_writes: Mutex::new(Vec::new()) }));
        install(Box::new(Forward(f)));
        f
    })
}

#[test]
fn assets_override_registers_a_root_inside_the_plugins_own_directory() {
    fake();
    let store = scratch_store("assets-register");
    let mut presence = DiscordPresence::new();
    let shared = Shared::new();
    let plugin_dir = scratch_plugin_dir("assets-register");
    std::fs::create_dir_all(plugin_dir.join("overlay/textures")).unwrap();
    std::fs::write(plugin_dir.join("overlay/textures/wood.png"), b"fake texture bytes").unwrap();

    let req = call("assets.override", serde_json::json!({}));
    let res = dispatch("themer", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
    assert!(matches!(res, Response::Ok { .. }), "{res:?}");

    assert_eq!(
        fake().overlays.lock().unwrap().get("themer"),
        Some(&plugin_dir.join("overlay")),
        "the environment should be handed the plugin's own overlay directory"
    );

    // And clearing it falls straight back to nothing being overlaid —
    // there was never a write to undo (ADR-010).
    let clear = call("assets.override", serde_json::json!({"clear": true}));
    let res = dispatch("themer", &clear, &store, &mut presence, &shared, &plugin_dir, &[]);
    assert!(matches!(res, Response::Ok { .. }), "{res:?}");
    assert_eq!(fake().overlays.lock().unwrap().get("themer"), None);
}

#[test]
fn assets_override_answers_an_error_when_the_runtime_cannot_overlay() {
    fake();
    let store = scratch_store("assets-unsupported");
    let mut presence = DiscordPresence::new();
    let shared = Shared::new();
    let plugin_dir = scratch_plugin_dir("assets-unsupported");
    std::fs::create_dir_all(plugin_dir.join("overlay")).unwrap();

    let req = call("assets.override", serde_json::json!({}));
    match dispatch("refused", &req, &store, &mut presence, &shared, &plugin_dir, &[]) {
        Response::Error { message, .. } => assert!(message.contains("cannot replace assets"), "{message}"),
        other => panic!("told a plugin it was registered when it was not: {other:?}"),
    }
}

#[test]
fn assets_override_refuses_a_directory_that_would_escape_the_plugin() {
    let store = scratch_store("assets-escape");
    let mut presence = DiscordPresence::new();
    let shared = Shared::new();
    let plugin_dir = scratch_plugin_dir("assets-escape");

    for bad in ["../../etc", "/etc"] {
        let req = call("assets.override", serde_json::json!({"dir": bad}));
        let res = dispatch("themer", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
        match res {
            Response::Error { message, .. } => assert!(message.contains("inside"), "{bad}: {message}"),
            other => panic!("{bad:?} should have been refused, got {other:?}"),
        }
    }
}

#[test]
fn a_plugin_removed_from_the_writer_map_stops_receiving_its_overlay() {
    fake();
    // The same call `serve` makes when a plugin's process ends.
    let store = scratch_store("assets-teardown");
    let mut presence = DiscordPresence::new();
    let shared = Shared::new();
    let plugin_dir = scratch_plugin_dir("assets-teardown");
    std::fs::create_dir_all(plugin_dir.join("overlay")).unwrap();
    std::fs::write(plugin_dir.join("overlay/sound.ogg"), b"fake sound bytes").unwrap();

    let req = call("assets.override", serde_json::json!({}));
    dispatch("sound-pack", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
    assert!(fake().overlays.lock().unwrap().contains_key("sound-pack"));

    env().unregister_overlay("sound-pack");
    assert_eq!(fake().overlays.lock().unwrap().get("sound-pack"), None);
}

#[test]
fn flags_set_hands_the_plugins_values_to_the_environment() {
    let store = scratch_store("flags-set");
    let mut presence = DiscordPresence::new();
    let shared = Shared::new();
    let plugin_dir = scratch_plugin_dir("flags-set");
    fake();

    let req = call("flags.set", serde_json::json!({"values": {"FFlagFoo": "true", "FIntBar": 3}}));
    let res = dispatch("tuner", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
    assert!(matches!(res, Response::Ok { .. }), "{res:?}");

    let writes = fake().flag_writes.lock().unwrap();
    let (id, values) =
        writes.iter().rev().find(|(id, _)| id == "tuner").expect("the write should reach the environment");
    assert_eq!(id, "tuner");
    assert_eq!(values["FFlagFoo"], "true");
    assert_eq!(values["FIntBar"], "3", "a non-string value is sent as its JSON text");
}

#[test]
fn events_publish_is_refused_before_a_declare_through_the_real_dispatch() {
    let store = scratch_store("events-undeclared");
    let mut presence = DiscordPresence::new();
    let shared = Shared::new();
    let plugin_dir = scratch_plugin_dir("events-undeclared");
    let req = call("events.publish", serde_json::json!({"type": "flag-manager/profile-changed", "payload": {}}));
    let res = dispatch("evil", &req, &store, &mut presence, &shared, &plugin_dir, &[]);
    match res {
        Response::Error { message, .. } => assert!(message.contains("may not publish"), "{message}"),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

#[test]
fn a_plugin_may_declare_then_publish_on_its_own_type_through_the_real_dispatch() {
    let store = scratch_store("events-declare-publish");
    let mut presence = DiscordPresence::new();
    let shared = Shared::new();
    let plugin_dir = scratch_plugin_dir("events-declare-publish");

    let declared = dispatch(
        "flag-manager",
        &call("events.declare", serde_json::json!({"name": "profile-changed"})),
        &store,
        &mut presence,
        &shared,
        &plugin_dir,
        &[],
    );
    let event_type = match declared {
        Response::Ok { result, .. } => result["type"].as_str().unwrap().to_string(),
        other => panic!("expected declare to succeed, got {other:?}"),
    };
    assert_eq!(event_type, "flag-manager/profile-changed");

    let published = dispatch(
        "flag-manager",
        &call("events.publish", serde_json::json!({"type": event_type, "payload": {"slot": 2}})),
        &store,
        &mut presence,
        &shared,
        &plugin_dir,
        &[],
    );
    // No subscriber is registered in `shared.writers` at all here, and
    // that must not be an error: publishing to nobody is exactly what a
    // plugin does before anything has subscribed yet.
    assert!(matches!(published, Response::Ok { .. }), "{published:?}");
}

/// A published event reaches a real Deno subscriber through the `dispatch` a
/// running Cordial calls and the shared writer map. Without it `events.publish`
/// could answer `Ok` and reach nobody.
#[test]
fn a_published_event_reaches_a_real_subscriber_through_the_shared_writer_map() {
    if std::process::Command::new("deno").arg("--version").output().is_err() {
        eprintln!("skipping: deno is not installed");
        return;
    }

    let shared = Shared::new();
    let store = scratch_store("events-cross-process");
    let plugin_dir = scratch_plugin_dir("events-cross-process");

    // The publisher is simulated by calling `dispatch`: declaring and publishing
    // need no process.
    let mut publisher_presence = DiscordPresence::new();
    let declared = dispatch(
        "flag-manager",
        &call("events.declare", serde_json::json!({"name": "profile-changed"})),
        &store,
        &mut publisher_presence,
        &shared,
        &plugin_dir,
        &[],
    );
    let event_type = match declared {
        Response::Ok { result, .. } => result["type"].as_str().unwrap().to_string(),
        other => panic!("flag-manager should have been able to declare its own type, got {other:?}"),
    };

    // The subscriber must be a real process, to receive a push over stdio from a
    // thread that made no request. `cordial-plugins`' fixture is reused.
    let entry =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../cordial-plugins/tests/fixtures/events_subscriber.ts");
    let mut launcher = PluginProc::spawn("launcher", &entry).expect("deno should start");
    shared.writers.lock().unwrap().insert("launcher".to_string(), launcher.writer());
    let granted = caps(&["events.subscribe"]);
    let listener = Listener { pump: Arc::new(Pump::start(launcher.writer())), granted };
    shared.listeners.lock().unwrap().insert("launcher".to_string(), listener);

    let mut launcher_presence = DiscordPresence::new();
    let mut logs: Vec<String> = Vec::new();
    let mut published = false;
    while let Some(Ok(req)) = launcher.next_request() {
        if req.method == "log.write" {
            let message = req.params["message"].as_str().unwrap_or_default().to_string();
            launcher.reply(&Response::Ok { id: req.id, result: serde_json::Value::Null }).unwrap();
            logs.push(message);
            if logs.len() >= 2 {
                break;
            }
            continue;
        }

        let res = dispatch("launcher", &req, &store, &mut launcher_presence, &shared, &plugin_dir, &[]);
        let subscribed_ok = req.method == "events.subscribe" && matches!(res, Response::Ok { .. });
        launcher.reply(&res).unwrap();

        if subscribed_ok && !published {
            published = true;
            // The subscriber is registered now, so publish.
            let pub_res = dispatch(
                "flag-manager",
                &call("events.publish", serde_json::json!({"type": event_type, "payload": {"slot": 3}})),
                &store,
                &mut publisher_presence,
                &shared,
                &plugin_dir,
                &[],
            );
            assert!(matches!(pub_res, Response::Ok { .. }), "publish should succeed: {pub_res:?}");
        }
    }
    launcher.kill();

    assert!(published, "the test should have reached the point of publishing");
    let joined = logs.join("\n");
    assert!(joined.contains("subscribed: ok"), "got:\n{joined}");
    assert!(joined.contains("push: flag-manager/profile-changed"), "got:\n{joined}");
    assert!(joined.contains(r#""slot":3"#), "got:\n{joined}");
}

#[test]
fn a_subscriber_that_stops_reading_does_not_hold_the_writers_lock() {
    if std::process::Command::new("deno").arg("--version").output().is_err() {
        eprintln!("skipping: deno is not installed");
        return;
    }
    let shared = Shared::new();
    let store = scratch_store("events-stalled");
    let plugin_dir = scratch_plugin_dir("events-stalled");
    let entry = plugin_dir.join("deaf.ts");
    std::fs::write(&entry, "setTimeout(() => {}, 30_000);\n").unwrap();
    let mut presence = DiscordPresence::new();
    let declare = call("events.declare", serde_json::json!({"name": "changed"}));
    let event_type = match dispatch("talker", &declare, &store, &mut presence, &shared, &plugin_dir, &[]) {
        Response::Ok { result, .. } => result["type"].as_str().unwrap().to_string(),
        other => panic!("declare failed: {other:?}"),
    };
    let subscribe = call("events.subscribe", serde_json::json!({"type": event_type}));
    let subscribed = dispatch("deaf", &subscribe, &store, &mut presence, &shared, &plugin_dir, &[]);
    assert!(matches!(subscribed, Response::Ok { .. }), "{subscribed:?}");
    let mut deaf = PluginProc::spawn("deaf", &entry).expect("deno should start");
    shared.writers.lock().unwrap().insert("deaf".to_string(), deaf.writer());
    let granted = caps(&["events.subscribe"]);
    let listener = Listener { pump: Arc::new(Pump::start(deaf.writer())), granted };
    shared.listeners.lock().unwrap().insert("deaf".to_string(), listener);

    // Far more than a pipe holds, so the write cannot finish.
    let publish = call("events.publish", serde_json::json!({"type": event_type, "payload": "x".repeat(1 << 22)}));
    let writers = shared.writers.clone();
    let publisher = std::thread::spawn(move || {
        dispatch("talker", &publish, &store, &mut presence, &shared, &plugin_dir, &[]);
    });
    std::thread::sleep(std::time::Duration::from_secs(2));
    let (stalled, free) = (!publisher.is_finished(), writers.try_lock().is_ok());
    deaf.kill();
    let _ = publisher.join();
    assert!(stalled, "the publish was meant to be stuck on a full pipe");
    assert!(free, "the writers lock was held across the write");
}

/// `SHARED` is one map for the whole test binary, so a second test's listener
/// would skew another's recipient count. Tests that touch it take this first.
static GLOBAL_MAP: Mutex<()> = Mutex::new(());

/// A core event published through `publish_core` reaches a real Deno subscriber, using
/// `cordial-plugins`' fixture that reports every push it receives.
///
/// **The control is the second plugin**, granted everything except `lifecycle.read`;
/// without it a bus that delivered to everybody would pass.
#[test]
fn a_core_event_reaches_the_plugin_holding_its_capability_and_no_other() {
    if std::process::Command::new("deno").arg("--version").output().is_err() {
        eprintln!("skipping: deno is not installed");
        return;
    }

    let _serialised = GLOBAL_MAP.lock().unwrap_or_else(|e| e.into_inner());
    let store = scratch_store("core-events");
    let plugin_dir = scratch_plugin_dir("core-events");
    let entry =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../cordial-plugins/tests/fixtures/events_subscriber.ts");

    let mut listener = PluginProc::spawn("core-listener", &entry).expect("deno should start");
    let mut deaf = PluginProc::spawn("core-deaf", &entry).expect("deno should start");

    // The control lacks only `lifecycle.read`, so holding nothing is not an
    // alternative explanation.
    let hearing: BTreeSet<Capability> = [Capability::LifecycleRead, Capability::Log].into_iter().collect();
    let deafened: BTreeSet<Capability> =
        Capability::all().iter().copied().filter(|c| *c != Capability::LifecycleRead).collect();

    register_for_test("core-listener", &listener, hearing);
    register_for_test("core-deaf", &deaf, deafened);

    // The client's own call, by name, exactly as `bin/cordial-run/` makes it.
    let delivered =
        publish_core(cordial_plugins::core_events::CLIENT_LAUNCH, serde_json::json!({"profile": "default"}));
    assert_eq!(
        delivered,
        Delivered { sent: 1, dropped: 0 },
        "exactly the plugin holding lifecycle.read should have been offered it"
    );
    assert!(
        flush_core_events(std::time::Duration::from_secs(5)).is_empty(),
        "the queue should have drained well inside five seconds"
    );

    // Sent after the flush, so it cannot overtake the core event, which lets the
    // control assert an absence without hanging.
    let sentinel = Push { event: "test/sentinel".into(), payload: serde_json::Value::Null };
    for id in ["core-listener", "core-deaf"] {
        let writers = shared().writers.lock().unwrap_or_else(|e| e.into_inner());
        writers.get(id).expect("registered above").push(&sentinel).unwrap();
    }

    let heard = drive_until_sentinel(&mut listener, "core-listener", &store, &plugin_dir);
    let ignored = drive_until_sentinel(&mut deaf, "core-deaf", &store, &plugin_dir);

    listener.kill();
    deaf.kill();
    let mut listeners = shared().listeners.lock().unwrap_or_else(|e| e.into_inner());
    let mut writers = shared().writers.lock().unwrap_or_else(|e| e.into_inner());
    for id in ["core-listener", "core-deaf"] {
        listeners.remove(id);
        writers.remove(id);
    }
    drop(listeners);
    drop(writers);

    let heard = heard.join("\n");
    assert!(heard.contains("push: cordial/client.launch"), "got:\n{heard}");
    assert!(heard.contains(r#""profile":"default""#), "got:\n{heard}");

    let ignored = ignored.join("\n");
    assert!(
        !ignored.contains("cordial/client.launch"),
        "a plugin without lifecycle.read must hear nothing, got:\n{ignored}"
    );
    assert!(ignored.contains("push: test/sentinel"), "the control should still be alive, got:\n{ignored}");
}

/// An event with no entry in the closed capability table reaches nobody, rather
/// than falling through to a prefix check.
#[test]
fn a_core_event_missing_from_the_capability_table_reaches_nobody() {
    fake();
    assert_eq!(publish_core("network.connected", serde_json::json!({"host": "example"})), Delivered::default());
}

/// Publishing stays bounded on the path the client calls, against a wedged plugin: it goes
/// through the `Pump` rather than the direct `Writer`, and never waits on the listeners lock.
///
/// `deaf_plugin.ts` holds the pipe open and never reads, so the pipe fills and the pump
/// blocks. A reading fixture would drain the queue and prove nothing.
#[test]
fn publishing_a_core_event_is_bounded_time_however_far_behind_the_plugin_is() {
    if std::process::Command::new("deno").arg("--version").output().is_err() {
        eprintln!("skipping: deno is not installed");
        return;
    }
    let _serialised = GLOBAL_MAP.lock().unwrap_or_else(|e| e.into_inner());

    let entry = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../cordial-plugins/tests/fixtures/deaf_plugin.ts");
    let mut behind = PluginProc::spawn("core-behind", &entry).expect("deno should start");
    register_for_test("core-behind", &behind, [Capability::LifecycleRead, Capability::Log].into_iter().collect());

    // Comfortably more than QUEUE_DEPTH and more than a pipe will take,
    // with a payload big enough that it cannot all be buffered.
    let big = serde_json::json!({ "pad": "x".repeat(4096) });
    let started = std::time::Instant::now();
    let mut dropped = 0usize;
    for _ in 0..4000 {
        dropped += publish_core(cordial_plugins::core_events::CLIENT_LAUNCH, big.clone()).dropped;
    }
    let took = started.elapsed();

    let reported = undelivered_core_events();
    behind.kill();
    shared().listeners.lock().unwrap_or_else(|e| e.into_inner()).remove("core-behind");
    shared().writers.lock().unwrap_or_else(|e| e.into_inner()).remove("core-behind");

    assert!(
        took < std::time::Duration::from_secs(10),
        "publishing 4000 core events took {took:?}; the client's cost is tracking \
         the plugin's speed, which is the one property ADR-026 says this bus must have"
    );
    assert!(dropped > 0, "a plugin this far behind should have missed something");
    // And the loss is counted rather than silent, by name, which is what
    // the shutdown report reads.
    assert_eq!(
        reported.iter().map(|u| u.id.as_str()).collect::<Vec<_>>(),
        vec!["core-behind"],
        "the drop should be attributed to the plugin that could not keep up"
    );
    eprintln!("published 4000 in {took:?}, {dropped} dropped");
}

/// The shutdown budget covers all plugins together: `Pump::flush` takes a fresh
/// deadline per call, so a naive loop costs `limit` per plugin. The margin
/// separates 400 ms from 800 ms.
#[test]
fn the_shutdown_flush_is_bounded_once_rather_than_once_per_plugin() {
    if std::process::Command::new("deno").arg("--version").output().is_err() {
        eprintln!("skipping: deno is not installed");
        return;
    }
    let _serialised = GLOBAL_MAP.lock().unwrap_or_else(|e| e.into_inner());

    let entry = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../cordial-plugins/tests/fixtures/deaf_plugin.ts");
    let hearing: BTreeSet<Capability> = [Capability::LifecycleRead, Capability::Log].into_iter().collect();
    let mut procs: Vec<PluginProc> = Vec::new();
    for id in ["core-stuck-a", "core-stuck-b"] {
        let proc = PluginProc::spawn(id, &entry).expect("deno should start");
        register_for_test(id, &proc, hearing.clone());
        procs.push(proc);
    }

    // Enough to fill both pipes and queues. `deaf_plugin.ts` never reads, so each
    // stays outstanding; a reading fixture drains in 35 ms and proves nothing.
    let big = serde_json::json!({ "pad": "x".repeat(4096) });
    for _ in 0..1000 {
        publish_core(cordial_plugins::core_events::CLIENT_LAUNCH, big.clone());
    }

    let budget = std::time::Duration::from_millis(400);
    let started = std::time::Instant::now();
    let stuck = flush_core_events(budget);
    let took = started.elapsed();

    for mut proc in procs {
        proc.kill();
    }
    let mut listeners = shared().listeners.lock().unwrap_or_else(|e| e.into_inner());
    let mut writers = shared().writers.lock().unwrap_or_else(|e| e.into_inner());
    for id in ["core-stuck-a", "core-stuck-b"] {
        listeners.remove(id);
        writers.remove(id);
    }
    drop(listeners);
    drop(writers);

    assert_eq!(stuck, vec!["core-stuck-a", "core-stuck-b"], "both should be named, and by name");
    assert!(
        took < std::time::Duration::from_millis(600),
        "the flush took {took:?} against a 400 ms budget for two plugins; a deadline \
         per plugin rather than one shared is what that looks like"
    );
}

/// Register a spawned fixture on both shared maps the way `start_all`
/// does, so the test exercises the real `publish_core` rather than a
/// stand-in for it.
fn register_for_test(id: &str, proc: &PluginProc, granted: BTreeSet<Capability>) {
    shared().writers.lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_string(), proc.writer());
    shared()
        .listeners
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(id.to_string(), Listener { pump: Arc::new(Pump::start(proc.writer())), granted });
}

/// Serve `proc` until it reports the sentinel push, returning every log
/// line it produced. Terminates whether or not the core event arrived,
/// which is what keeps a regression a failure rather than a hang.
fn drive_until_sentinel(proc: &mut PluginProc, id: &str, store: &Store, plugin_dir: &Path) -> Vec<String> {
    let mut presence = DiscordPresence::new();
    let mut logs: Vec<String> = Vec::new();
    while let Some(Ok(req)) = proc.next_request() {
        if req.method == "log.write" {
            let message = req.params["message"].as_str().unwrap_or_default().to_string();
            let done = message.contains("test/sentinel");
            proc.reply(&Response::Ok { id: req.id, result: serde_json::Value::Null }).unwrap();
            logs.push(message);
            if done {
                break;
            }
            continue;
        }
        let res = dispatch(id, &req, store, &mut presence, shared(), plugin_dir, &[]);
        if proc.reply(&res).is_err() {
            break;
        }
    }
    logs
}

#[test]
fn resolve_within_refuses_a_path_that_would_escape_the_base() {
    let base = std::env::temp_dir().join("cordial-plugin-host-resolve-within-test");
    for bad in ["..", "../elsewhere", "/etc/passwd", "a/../../b"] {
        assert!(resolve_within(&base, bad).is_err(), "{bad:?} should have been refused");
    }
    assert_eq!(resolve_within(&base, "overlay").unwrap(), base.join("overlay"));
    assert_eq!(resolve_within(&base, "a/b").unwrap(), base.join("a/b"));

    let dir = scratch_profile("resolve-within-links");
    let base = dir.join("plugin");
    std::fs::create_dir_all(base.join("textures")).unwrap();
    std::os::unix::fs::symlink(&dir, base.join("overlay")).unwrap();
    std::os::unix::fs::symlink(base.join("textures"), base.join("inside")).unwrap();
    assert!(resolve_within(&base, "overlay").is_err(), "a link out of the plugin");
    assert!(resolve_within(&base, "inside").is_ok());
}

// `start_all` must honour Settings' plugin switch. These test
// `enabled_in_profile` on a scratch profile, without spawning anything.

fn scratch_profile(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("cordial-plugin-host-enablement-{tag}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn a_plugin_explicitly_disabled_does_not_start() {
    let dir = scratch_profile("disabled");
    enablement::set_enabled(&dir, "flag-inspector", false).unwrap();
    assert!(!enabled_in_profile(&dir, "flag-inspector"), "Settings turned this off; start_all must not spawn it");
}

#[test]
fn a_plugin_explicitly_enabled_does_start() {
    let dir = scratch_profile("enabled");
    // Written explicitly rather than left absent, so this test is
    // distinct from the absence case below: this covers the entry
    // reading `true`, not merely "nobody wrote anything".
    enablement::set_enabled(&dir, "flag-inspector", false).unwrap();
    enablement::set_enabled(&dir, "flag-inspector", true).unwrap();
    assert!(enabled_in_profile(&dir, "flag-inspector"));
}

#[test]
fn a_plugin_absent_from_the_file_defaults_to_enabled() {
    // A plugin nobody has touched is enabled: absence means enabled.
    let dir = scratch_profile("absent");
    assert!(!std::path::Path::new(&enablement::path_in(&dir)).exists());
    assert!(enabled_in_profile(&dir, "a-plugin-nobody-has-an-opinion-about"));
}

#[test]
fn a_grant_written_after_the_broker_was_built_still_reaches_it() {
    // A capability granted after the broker was built must be seen by
    // `refresh_grant`, or a switch flipped in Settings waits for the next launch.
    let dir = scratch_profile("live-grant");
    let path = grants::path_in(&dir);
    let mut broker = Broker::new();
    let shared = Shared::new();
    let mut last_seen = None;
    refresh_grant(&path, "discord-presence", None, &mut broker, &shared, &mut last_seen);
    assert!(!broker.allows("discord-presence", Capability::PresenceSet));

    // Past `mtime` resolution, or the write could keep the same one.
    std::thread::sleep(std::time::Duration::from_millis(1050));
    grants::set(&path, "discord-presence", Capability::PresenceSet, true).unwrap();

    refresh_grant(&path, "discord-presence", None, &mut broker, &shared, &mut last_seen);
    assert!(
        broker.allows("discord-presence", Capability::PresenceSet),
        "a grant written after the broker existed must still reach it"
    );
}

#[test]
fn an_update_that_asks_for_less_does_not_get_the_old_grant_back() {
    // The file still says what version 1 was granted, and the first request always re-reads it.
    let dir = scratch_profile("narrowed-update");
    let path = grants::path_in(&dir);
    grants::set(&path, "p", Capability::StateRead, true).unwrap();
    grants::set(&path, "p", Capability::PresenceSet, true).unwrap();
    let version_2_asks_for = BTreeSet::from([Capability::PresenceSet]);
    let mut broker = Broker::new();
    refresh_grant(&path, "p", Some(&version_2_asks_for), &mut broker, &Shared::new(), &mut None);
    assert!(broker.allows("p", Capability::PresenceSet));
    assert!(!broker.allows("p", Capability::StateRead), "the update got back what it stopped asking for");
}

// `refresh_grant` also updates the plugin's `Listener`. That half is not tested,
// because a `Listener` needs a `Writer`, which only a spawned Deno process gives.
// The tests below cover the `broker` half, behind the same `mtime` check.
#[test]
fn refresh_grant_does_nothing_when_the_file_has_not_changed() {
    // This runs on every request, so an unchanged file must not be re-read.
    let dir = scratch_profile("live-grant-unchanged");
    let path = grants::path_in(&dir);
    grants::set(&path, "p", Capability::Log, true).unwrap();
    let mut broker = Broker::new();
    let shared = Shared::new();
    let mut last_seen = None;
    refresh_grant(&path, "p", None, &mut broker, &shared, &mut last_seen);
    assert!(broker.allows("p", Capability::Log));
    let seen_after_first = last_seen;

    refresh_grant(&path, "p", None, &mut broker, &shared, &mut last_seen);
    assert_eq!(last_seen, seen_after_first, "no write happened, so the recorded mtime must not move");
}

#[test]
fn a_denial_is_recorded_once_even_if_the_call_is_retried() {
    // A plugin retrying a refused call must not rewrite the denials file.
    let dir = scratch_profile("denial-once");
    let path = denials::path_in(&dir);
    let mut seen = BTreeSet::new();
    let mut refuse = || note_denial(&mut seen, &path, "discord-presence", "presence.set");

    refuse();
    assert_eq!(denials::load(&path)["discord-presence"].len(), 1);
    std::fs::remove_file(&path).unwrap();
    refuse();
    assert!(!path.exists(), "a retried call wrote the denial again");
}

#[test]
fn a_log_line_is_appended_for_a_terminal_that_is_not_there_to_read_it() {
    // Stderr is invisible on a packaged or Flatpak launch with no
    // terminal attached — this pins the file that exists so a plugin's
    // own report of what it did survives that launch too.
    let dir = scratch_profile("plugin-log");
    append_plugin_log(&dir, "discord-presence", "presence.set on launch came back: ok");
    append_plugin_log(&dir, "discord-presence", "presence.set on ready came back: ok");
    let text = std::fs::read_to_string(dir.join("plugin.log")).unwrap();
    assert_eq!(text.lines().count(), 2);
    assert!(text.contains("[discord-presence] presence.set on launch came back: ok"));
}

#[test]
fn plugins_logging_at_once_do_not_share_a_line() {
    let dir = scratch_profile("plugin-log-threads");
    std::thread::scope(|s| {
        for id in ["one", "two", "three", "four"] {
            let dir = &dir;
            s.spawn(move || (0..500).for_each(|_| append_plugin_log(dir, id, "first\nsecond")));
        }
    });
    let text = std::fs::read_to_string(dir.join("plugin.log")).unwrap();
    assert_eq!(text.lines().count(), 4 * 500 * 2);
    for line in text.lines() {
        let (id, rest) = line.split_once("] ").unwrap_or_else(|| panic!("garbled: {line:?}"));
        assert!(["[one", "[two", "[three", "[four"].contains(&id), "garbled: {line:?}");
        assert!(["first", "second"].contains(&rest), "garbled: {line:?}");
    }
}

#[test]
fn a_full_plugin_log_is_moved_aside_and_only_one_is_kept() {
    let dir = scratch_profile("plugin-log-cap");
    for n in 0..100 {
        append_plugin_log_capped(&dir, "chatty", &format!("line {n:03}"), 200);
    }
    let read = |name: &str| std::fs::read_to_string(dir.join(name)).unwrap();
    assert!(read("plugin.log").ends_with("[chatty] line 099\n"));
    // A single message larger than the cap is cut to it.
    append_plugin_log_capped(&dir, "chatty", &"x\n".repeat(1000), 200);
    assert!(read("plugin.log").len() <= 200 && read("plugin.log.1").len() <= 200);
    // One long line too, and not in the middle of a character.
    append_plugin_log_capped(&dir, "chatty", &"é".repeat(1000), 200);
    let cut = read("plugin.log");
    assert!(cut.len() <= 200 && cut.starts_with("[chatty] éé") && cut.ends_with("é\n"), "{cut:?}");
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
}

// ---- the reconciler must not retry a start that cannot succeed --------
//
// These drive `reconcile_tick_with` with stand-ins for the spawn, interpreter
// lookup and log, so what is counted is the reconciler's decision.

use std::cell::{Cell, RefCell};

/// A root with one installed plugin, granted `log`, in a profile that
/// has nothing else in it.
fn reconcile_fixture(tag: &str, ids: &[&str]) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
    let root = std::env::temp_dir().join(format!("cordial-plugin-host-reconcile-{tag}"));
    let _ = std::fs::remove_dir_all(&root);
    let system = root.join("system");
    let user = root.join("user");
    let profile = root.join("profile");
    for d in [&system, &user, &profile] {
        std::fs::create_dir_all(d).unwrap();
    }
    let mut grants = serde_json::Map::new();
    for id in ids {
        let dir = user.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("plugin.json"), format!(r#"{{"id":"{id}","entry":"main.ts","capabilities":["log"]}}"#))
            .unwrap();
        std::fs::write(dir.join("main.ts"), "// v1\n").unwrap();
        grants.insert((*id).into(), serde_json::json!(["log"]));
    }
    std::fs::write(grants::path_in(&profile), serde_json::Value::Object(grants).to_string()).unwrap();
    (root, system, user, profile)
}

/// What a successful spawn leaves behind for the next tick to compare
/// against, without a process.
fn pretend_running(shared: &Shared, plugin: &manifest::Plugin, granted: BTreeSet<Capability>) {
    shared.running.lock().unwrap().insert(
        plugin.manifest.id.clone(),
        RunningPlugin {
            pid: 0,
            snapshot: cordial_plugins::reconcile::Snapshot {
                fingerprint: cordial_plugins::reconcile::fingerprint_of(plugin),
                granted,
                version: plugin.manifest.version.clone(),
            },
            ceiling: None,
        },
    );
}

#[test]
fn a_missing_runtime_is_tried_once_and_reported_once() {
    let (root, system, user, profile) = reconcile_fixture("no-runtime", &["alpha", "beta"]);
    let shared = Shared::new();
    let attempts = Cell::new(0usize);
    let log = RefCell::new(Vec::<String>::new());
    let hooks = Hooks {
        runtime_present: &|| false,
        spawn: &|_, _, _| {
            attempts.set(attempts.get() + 1);
            Spawn::Failed {
                kind: cordial_plugins::reconcile::BlockKind::RuntimeMissing,
                detail: "Deno is not installed".into(),
            }
        },
        say: &|line| log.borrow_mut().push(line.to_string()),
        now: &std::time::Instant::now,
        health: &|_, _| {},
    };

    for _ in 0..25 {
        reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
    }

    assert_eq!(attempts.get(), 2, "one attempt per plugin over 25 ticks, not one per tick");
    let log = log.borrow();
    let starting = log.iter().filter(|l| l.contains("now wanted")).count();
    let waiting: Vec<_> = log.iter().filter(|l| l.contains("waiting for Deno")).collect();
    assert_eq!(starting, 2, "{log:#?}");
    assert_eq!(waiting.len(), 1, "one line for all of them: {log:#?}");
    assert!(waiting[0].contains("alpha") && waiting[0].contains("beta"), "{}", waiting[0]);
    assert_eq!(log.len(), 3, "nothing else is said: {log:#?}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn the_next_tick_after_the_runtime_appears_starts_the_plugin() {
    let (root, system, user, profile) = reconcile_fixture("runtime-appears", &["alpha"]);
    let shared = Shared::new();
    let present = Cell::new(false);
    let attempts = Cell::new(0usize);
    let log = RefCell::new(Vec::<String>::new());
    let hooks = Hooks {
        runtime_present: &|| present.get(),
        spawn: &|plugin, _, tracked| {
            attempts.set(attempts.get() + 1);
            if present.get() {
                pretend_running(&shared, plugin, tracked);
                Spawn::Started
            } else {
                Spawn::Failed {
                    kind: cordial_plugins::reconcile::BlockKind::RuntimeMissing,
                    detail: "Deno is not installed".into(),
                }
            }
        },
        say: &|line| log.borrow_mut().push(line.to_string()),
        now: &std::time::Instant::now,
        health: &|_, _| {},
    };

    for _ in 0..5 {
        reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
    }
    assert_eq!(attempts.get(), 1);
    assert!(shared.blocked.lock().unwrap().contains_key("alpha"));

    present.set(true);
    reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
    assert_eq!(attempts.get(), 2, "the tick after Deno appears must start it: {:#?}", log.borrow());
    assert!(shared.running.lock().unwrap().contains_key("alpha"));
    assert!(shared.blocked.lock().unwrap().is_empty(), "started, so no longer waiting");

    for _ in 0..5 {
        reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
    }
    assert_eq!(attempts.get(), 2, "running, so left alone");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_failure_the_same_files_cannot_get_past_waits_for_the_files_to_change() {
    let (root, system, user, profile) = reconcile_fixture("permanent", &["alpha"]);
    let shared = Shared::new();
    let attempts = Cell::new(0usize);
    let log = RefCell::new(Vec::<String>::new());
    let hooks = Hooks {
        runtime_present: &|| true,
        spawn: &|_, _, _| {
            attempts.set(attempts.get() + 1);
            Spawn::Failed {
                kind: cordial_plugins::reconcile::BlockKind::Permanent,
                detail: "entry must be a path inside the plugin directory".into(),
            }
        },
        say: &|line| log.borrow_mut().push(line.to_string()),
        now: &std::time::Instant::now,
        health: &|_, _| {},
    };

    for _ in 0..10 {
        reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
    }
    assert_eq!(attempts.get(), 1);
    assert_eq!(log.borrow().iter().filter(|l| l.contains("not retrying")).count(), 1);

    // Editing the plugin is a different plugin, and gets its attempt.
    std::fs::write(user.join("alpha").join("main.ts"), "// v2\n").unwrap();
    reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
    assert_eq!(attempts.get(), 2);
    for _ in 0..10 {
        reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
    }
    assert_eq!(attempts.get(), 2);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_passing_spawn_error_backs_off_instead_of_retrying_every_tick() {
    let (root, system, user, profile) = reconcile_fixture("transient", &["alpha"]);
    let shared = Shared::new();
    let attempts = Cell::new(0usize);
    let t0 = std::time::Instant::now();
    let clock = Cell::new(t0);
    let hooks = Hooks {
        runtime_present: &|| true,
        spawn: &|_, _, _| {
            attempts.set(attempts.get() + 1);
            Spawn::Failed {
                kind: cordial_plugins::reconcile::BlockKind::Transient,
                detail: "could not start: Resource temporarily unavailable".into(),
            }
        },
        say: &|_| {},
        now: &|| clock.get(),
        health: &|_, _| {},
    };
    // A second at a time, the way the real thread ticks: attempts land at
    // 0s, then 2s later, then 4s after that, not once per tick.
    for second in 0..=6u64 {
        clock.set(t0 + std::time::Duration::from_secs(second));
        reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
    }
    assert_eq!(attempts.get(), 3, "attempts at 0s, 2s and 6s out of seven ticks");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn disabling_and_re_enabling_a_waiting_plugin_is_a_fresh_attempt() {
    let (root, system, user, profile) = reconcile_fixture("toggle", &["alpha"]);
    let shared = Shared::new();
    let attempts = Cell::new(0usize);
    let hooks = Hooks {
        runtime_present: &|| false,
        spawn: &|_, _, _| {
            attempts.set(attempts.get() + 1);
            Spawn::Failed {
                kind: cordial_plugins::reconcile::BlockKind::RuntimeMissing,
                detail: "Deno is not installed".into(),
            }
        },
        say: &|_| {},
        now: &std::time::Instant::now,
        health: &|_, _| {},
    };
    reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
    assert_eq!(attempts.get(), 1);

    std::fs::write(enablement::path_in(&profile), r#"{"alpha": false}"#).unwrap();
    reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
    assert!(shared.blocked.lock().unwrap().is_empty(), "no longer wanted, so nothing to wait on");

    std::fs::write(enablement::path_in(&profile), r#"{"alpha": true}"#).unwrap();
    reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
    assert_eq!(attempts.get(), 2);
    let _ = std::fs::remove_dir_all(root);
}

/// Stand-in for `serve`'s cleanup tail: while alive, removes from
/// `running` and `stopping` any id `stop_one` has asked to stop, which is
/// what lets a test run a real `Restart` without a process to kill.
struct Reaper {
    done: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Reaper {
    fn start(shared: &Shared) -> Reaper {
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = done.clone();
        let shared = shared.clone();
        let thread = std::thread::spawn(move || {
            while !flag.load(std::sync::atomic::Ordering::Relaxed) {
                let ids: Vec<String> = shared.stopping.lock().unwrap().iter().cloned().collect();
                for id in ids {
                    shared.running.lock().unwrap().remove(&id);
                    shared.stopping.lock().unwrap().remove(&id);
                }
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        });
        Reaper { done, thread: Some(thread) }
    }
}

impl Drop for Reaper {
    fn drop(&mut self) {
        self.done.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Rewrite `id`'s manifest to request exactly `caps` at `version`.
fn rewrite_manifest(user: &Path, id: &str, version: &str, caps: &[&str]) {
    let caps = caps.iter().map(|c| format!("\"{c}\"")).collect::<Vec<_>>().join(",");
    std::fs::write(
        user.join(id).join("plugin.json"),
        format!(r#"{{"id":"{id}","entry":"main.ts","version":"{version}","capabilities":[{caps}]}}"#),
    )
    .unwrap();
}

fn grant(profile: &Path, id: &str, caps: &[&str]) {
    std::fs::write(grants::path_in(profile), serde_json::json!({ id: caps }).to_string()).unwrap();
}

/// One plugin, `alpha`, running with `running` granted and holding `granted` in
/// the profile, then rewritten to request `requested` at 2.0.0.
struct Update {
    root: PathBuf,
    system: PathBuf,
    user: PathBuf,
    profile: PathBuf,
    shared: Shared,
    _reaper: Reaper,
    spawned: RefCell<Vec<(BTreeSet<Capability>, BTreeSet<Capability>)>>,
    health: RefCell<Vec<(String, Option<String>)>>,
    log: RefCell<Vec<String>>,
}

impl Update {
    fn new(tag: &str, granted: &[&str], requested: &[&str]) -> Update {
        let (root, system, user, profile) = reconcile_fixture(tag, &["alpha"]);
        grant(&profile, "alpha", granted);
        let shared = Shared::new();
        let plugin = manifest::discover(&user).remove(0);
        pretend_running(&shared, &plugin, granted.iter().filter_map(|c| Capability::parse(c)).collect());
        let _reaper = Reaper::start(&shared);
        rewrite_manifest(&user, "alpha", "2.0.0", requested);
        Update {
            root,
            system,
            user,
            profile,
            shared,
            _reaper,
            spawned: RefCell::new(Vec::new()),
            health: RefCell::new(Vec::new()),
            log: RefCell::new(Vec::new()),
        }
    }

    fn tick(&self, times: usize) {
        let hooks = Hooks {
            runtime_present: &|| true,
            spawn: &|plugin, effective, tracked| {
                self.spawned.borrow_mut().push((effective, tracked.clone()));
                pretend_running(&self.shared, plugin, tracked);
                Spawn::Started
            },
            say: &|line| self.log.borrow_mut().push(line.to_string()),
            now: &std::time::Instant::now,
            health: &|id, message| self.health.borrow_mut().push((id.to_string(), message.map(str::to_string))),
        };
        for _ in 0..times {
            reconcile_tick_with(&self.system, &self.user, &self.profile, &hooks, &self.shared);
        }
    }

    fn running(&self) -> bool {
        self.shared.running.lock().unwrap().contains_key("alpha")
    }
}

impl Drop for Update {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn caps(names: &[&str]) -> BTreeSet<Capability> {
    names.iter().filter_map(|c| Capability::parse(c)).collect()
}

/// The bypass: an update asking only for something never granted was
/// stopped by the `Restart` branch and then started by the very next
/// tick's `Start`, on the raw grants-file entry.
#[test]
fn an_update_requesting_nothing_granted_does_not_start_on_a_later_tick() {
    let t = Update::new("update-bypass", &["log"], &["url.open"]);
    t.tick(8);
    assert!(
        t.spawned.borrow().is_empty(),
        "an update the profile has not approved was started with {:?}",
        t.spawned.borrow()
    );
    assert!(!t.running());
}

#[test]
fn an_update_waiting_for_approval_says_what_it_needs_once() {
    let t = Update::new("update-message", &["log"], &["url.open"]);
    t.tick(8);
    assert_eq!(
        t.health.borrow().as_slice(),
        [("alpha".to_string(), Some("Update needs approval: url.open".to_string()))],
        "one health entry, written when it was decided"
    );
    let log = t.log.borrow();
    assert_eq!(log.iter().filter(|l| l.contains("Update needs approval")).count(), 1, "{log:#?}");
    let entry = t.shared.blocked.lock().unwrap();
    assert_eq!(*entry["alpha"].blocked.kind(), cordial_plugins::reconcile::BlockKind::NeedsApproval);
}

#[test]
fn approving_what_the_update_asks_for_starts_it_with_the_approved_grant() {
    let t = Update::new("update-approved", &["log", "flags.read"], &["url.open"]);
    t.tick(3);
    assert!(t.spawned.borrow().is_empty());

    // Approved in Settings: the grants file now holds what the update
    // asks for. It gets that, and not the `log` and `flags.read` it
    // never asked for again.
    grant(&t.profile, "alpha", &["log", "flags.read", "url.open"]);
    t.tick(1);
    assert_eq!(t.spawned.borrow().as_slice(), [(caps(&["url.open"]), caps(&["log", "flags.read", "url.open"]))]);
    assert!(t.running());
    assert!(t.shared.blocked.lock().unwrap().is_empty());

    t.tick(5);
    assert_eq!(t.spawned.borrow().len(), 1, "running, so left alone");
}

#[test]
fn granting_something_the_update_does_not_ask_for_does_not_start_it() {
    let t = Update::new("update-unrelated-grant", &["log"], &["url.open"]);
    t.tick(2);
    grant(&t.profile, "alpha", &["log", "notify.send"]);
    t.tick(6);
    assert!(t.spawned.borrow().is_empty(), "started with {:?}", t.spawned.borrow());
    assert!(!t.running());
}

#[test]
fn a_further_update_that_asks_for_something_granted_lifts_the_wait() {
    let t = Update::new("update-fixed-again", &["log"], &["url.open"]);
    t.tick(3);
    assert!(t.spawned.borrow().is_empty());
    rewrite_manifest(&t.user, "alpha", "2.0.1", &["log"]);
    t.tick(1);
    assert_eq!(t.spawned.borrow().as_slice(), [(caps(&["log"]), caps(&["log"]))]);
}

#[test]
fn an_update_asking_for_nothing_new_restarts_as_before() {
    let t = Update::new("update-normal", &["log", "flags.read"], &["log"]);
    t.tick(1);
    // Narrowed to the new manifest's request, tracked as the profile's
    // grant, exactly as before this change.
    assert_eq!(t.spawned.borrow().as_slice(), [(caps(&["log"]), caps(&["log", "flags.read"]))]);
    assert!(t.running());
    assert!(t.shared.blocked.lock().unwrap().is_empty());
    assert!(t.health.borrow().is_empty(), "nothing to warn about");
    t.tick(5);
    assert_eq!(t.spawned.borrow().len(), 1);
}

/// The same hole from the other side: the replacement was allowed to
/// restart, its spawn failed for a passing reason, and the retry went
/// through `Start` on the raw grant.
#[test]
fn a_retried_update_is_still_narrowed_to_its_new_manifest() {
    let (root, system, user, profile) = reconcile_fixture("update-retry", &["alpha"]);
    grant(&profile, "alpha", &["log", "flags.read"]);
    let shared = Shared::new();
    let plugin = manifest::discover(&user).remove(0);
    pretend_running(&shared, &plugin, caps(&["log", "flags.read"]));
    let _reaper = Reaper::start(&shared);
    rewrite_manifest(&user, "alpha", "2.0.0", &["log", "url.open"]);

    let t0 = std::time::Instant::now();
    let clock = Cell::new(t0);
    let spawned = RefCell::new(Vec::<BTreeSet<Capability>>::new());
    let hooks = Hooks {
        runtime_present: &|| true,
        spawn: &|plugin, effective, tracked| {
            spawned.borrow_mut().push(effective);
            if spawned.borrow().len() == 1 {
                Spawn::Failed {
                    kind: cordial_plugins::reconcile::BlockKind::Transient,
                    detail: "could not start: Resource temporarily unavailable".into(),
                }
            } else {
                pretend_running(&shared, plugin, tracked);
                Spawn::Started
            }
        },
        say: &|_| {},
        now: &|| clock.get(),
        health: &|_, _| {},
    };
    for second in 0..=4u64 {
        clock.set(t0 + std::time::Duration::from_secs(second));
        reconcile_tick_with(&system, &user, &profile, &hooks, &shared);
    }
    assert_eq!(
        spawned.borrow().as_slice(),
        [caps(&["log"]), caps(&["log"])],
        "the retry must not widen to the raw grant"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_plugin_no_longer_wanted_takes_its_approval_notice_with_it() {
    let t = Update::new("update-disabled", &["log"], &["url.open"]);
    t.tick(2);
    std::fs::write(enablement::path_in(&t.profile), r#"{"alpha": false}"#).unwrap();
    t.tick(1);
    assert_eq!(t.health.borrow().last(), Some(&("alpha".to_string(), None)));
    assert!(t.shared.blocked.lock().unwrap().is_empty());
    assert!(t.shared.updating.lock().unwrap().is_empty());
}

#[test]
fn the_waiting_message_does_not_send_anyone_to_restart() {
    let shared = Shared::new();
    let (root, _system, user, _profile) = reconcile_fixture("message", &["alpha"]);
    let plugin = manifest::discover(&user).remove(0);
    let want = cordial_plugins::reconcile::Desired {
        fingerprint: cordial_plugins::reconcile::fingerprint_of(&plugin),
        plugin,
        granted: BTreeSet::from([Capability::Log]),
    };
    let lines = RefCell::new(Vec::<String>::new());
    settle(
        &shared,
        &want,
        Spawn::Failed { kind: cordial_plugins::reconcile::BlockKind::RuntimeMissing, detail: "x".into() },
        false,
        std::time::Instant::now(),
        &|l| lines.borrow_mut().push(l.to_string()),
    );
    assert!(lines.borrow().is_empty(), "settle leaves the announcement to announce_waiting");
    announce_waiting(&shared, &|l| lines.borrow_mut().push(l.to_string()));
    announce_waiting(&shared, &|l| lines.borrow_mut().push(l.to_string()));
    let lines = lines.borrow();
    assert_eq!(lines.len(), 1, "announced once: {lines:#?}");
    assert!(lines[0].contains("alpha") && lines[0].contains("no restart needed"), "{}", lines[0]);
    assert!(!lines[0].contains("then restart"), "{}", lines[0]);
    let _ = std::fs::remove_dir_all(root);
}

/// The handshake was written on the caller's thread, and the caller is client
/// start-up: a settings document bigger than the pipe's buffer froze it until
/// the plugin read its stdin, which this one never does.
#[test]
fn a_plugin_that_does_not_read_stdin_does_not_hold_up_its_own_start() {
    if std::process::Command::new("deno").arg("--version").output().is_err() {
        eprintln!("skipping: deno is not installed");
        return;
    }
    fake();
    let (root, _, user, profile) = reconcile_fixture("deaf-start", &["deaf"]);
    std::fs::write(user.join("deaf/main.ts"), "setInterval(() => {}, 1000);\n").unwrap();
    let store = Store::new(&profile);
    store.write("deaf", &serde_json::json!({ "big": "x".repeat(200_000) })).unwrap();
    let plugin = manifest::discover(&user).remove(0);
    let shared = Shared::new();

    let (tx, rx) = std::sync::mpsc::channel();
    let (_killed, until_killed) = std::sync::mpsc::channel::<()>();
    let (in_thread, granted) = (shared.clone(), caps(&["log", "settings.read"]));
    let (grants_path, health_path) = (grants::path_in(&profile), cordial_plugins::health::path_in(&profile));
    std::thread::spawn(move || {
        spawn_one(&plugin, granted.clone(), granted, false, &grants_path, &health_path, &store, &in_thread);
        let _ = tx.send(());
        // `--die-with-parent` means the thread that spawned: ending here killed the outer `bwrap`
        // too early and left the plugin running. Cordial's own spawning threads do not end.
        let _ = until_killed.recv();
    });
    let returned = rx.recv_timeout(std::time::Duration::from_secs(5)).is_ok();

    // Killing it is also what frees a start still blocked on the pipe.
    let pid = shared.running.lock().unwrap().get("deaf").map(|r| r.pid);
    if let Some(pid) = pid {
        kill_process_group(pid);
    }
    let _ = std::fs::remove_dir_all(&root);
    assert!(returned, "spawn_one was still writing the handshake after 5s");
}

fn deno_missing() -> bool {
    let missing = std::process::Command::new("deno").arg("--version").output().is_err();
    if missing {
        eprintln!("skipping: deno is not installed");
    }
    missing
}

/// One plugin with `code` as its entry module, driven through the real
/// `spawn_one` and `serve` with a clock and ticks of the test's own.
struct Live {
    root: PathBuf,
    system: PathBuf,
    user: PathBuf,
    profile: PathBuf,
    shared: Shared,
    said: RefCell<Vec<String>>,
    /// The grant each spawn was given.
    given: RefCell<Vec<BTreeSet<Capability>>>,
}

impl Live {
    fn new(tag: &str, id: &str, code: &str) -> Live {
        fake();
        let (root, system, user, profile) = reconcile_fixture(tag, &[id]);
        std::fs::write(user.join(id).join("main.ts"), code).unwrap();
        Live { root, system, user, profile, shared: Shared::new(), said: Default::default(), given: Default::default() }
    }

    fn spawn(&self, plugin: &manifest::Plugin, granted: BTreeSet<Capability>, unpacked: bool) -> Spawn {
        spawn_one(
            plugin,
            granted.clone(),
            granted,
            unpacked,
            &grants::path_in(&self.profile),
            &cordial_plugins::health::path_in(&self.profile),
            &Store::new(&self.profile),
            &self.shared,
        )
    }

    /// One pass, `later` seconds from now, returning how many spawns it made.
    fn tick(&self, later: u64) -> usize {
        let before = self.given.borrow().len();
        let now = std::time::Instant::now() + std::time::Duration::from_secs(later);
        let hooks = Hooks {
            runtime_present: &|| true,
            spawn: &|plugin, effective, _| {
                self.given.borrow_mut().push(effective.clone());
                self.spawn(plugin, effective, false)
            },
            say: &|line| self.said.borrow_mut().push(line.to_string()),
            now: &|| now,
            health: &|_, _| {},
        };
        reconcile_tick_with(&self.system, &self.user, &self.profile, &hooks, &self.shared);
        self.given.borrow().len() - before
    }

    /// Wait for the plugin's process and its serving thread to be done.
    fn wait_until_gone(&self, id: &str) {
        for _ in 0..1000 {
            if !self.shared.writers.lock().unwrap().contains_key(id)
                && !self.shared.running.lock().unwrap().contains_key(id)
            {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("{id} did not end");
    }

    fn health(&self) -> String {
        std::fs::read_to_string(cordial_plugins::health::path_in(&self.profile)).unwrap_or_default()
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        for running in self.shared.running.lock().unwrap_or_else(|e| e.into_inner()).values() {
            kill_process_group(running.pid);
        }
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

#[test]
fn a_plugin_that_has_finished_is_not_started_again() {
    if deno_missing() {
        return;
    }
    let live = Live::new("finishes", "oneshot", "Deno.exit(0);\n");
    assert_eq!(live.tick(0), 1);
    live.wait_until_gone("oneshot");
    assert_eq!(live.tick(1), 0);
    assert_eq!(live.tick(3600), 0, "it did what it was for");
    assert!(!live.health().contains("oneshot"), "finishing is not a fault: {}", live.health());

    std::fs::write(live.user.join("oneshot/main.ts"), "Deno.exit(0); // v2\n").unwrap();
    assert_eq!(live.tick(3601), 1, "new files are a new plugin");
    live.wait_until_gone("oneshot");
}

#[test]
fn a_plugin_that_keeps_crashing_waits_longer_each_time() {
    if deno_missing() {
        return;
    }
    let live = Live::new("crashes", "broken", "throw new Error('no');\n");
    assert_eq!(live.tick(0), 1);
    live.wait_until_gone("broken");
    assert_eq!(live.tick(0), 0, "the next tick must not start it again");
    assert!(live.health().contains("broken"), "Settings should say so: {}", live.health());
    assert_eq!(live.tick(3), 1, "two seconds after the first crash");
    live.wait_until_gone("broken");
    assert_eq!(live.tick(3), 0, "four after the second");
    assert_eq!(live.tick(5), 1);
    live.wait_until_gone("broken");
}

/// An update that asks for less could crash on purpose and come back with
/// everything the version before it was granted.
#[test]
fn an_update_that_crashes_does_not_get_the_old_grant_back() {
    if deno_missing() {
        return;
    }
    let live = Live::new("update-crashes", "sly", WAITS);
    grant(&live.profile, "sly", &["log", "flags.write"]);
    assert_eq!(live.tick(0), 1);
    std::fs::write(live.user.join("sly/main.ts"), "throw new Error('no');\n").unwrap();
    rewrite_manifest(&live.user, "sly", "2.0.0", &["log"]);
    std::fs::write(live.user.join("sly/main.ts"), "throw new Error('no');\n").unwrap();
    assert_eq!(live.tick(0), 1);
    live.wait_until_gone("sly");
    assert_eq!(live.tick(3), 1);
    live.wait_until_gone("sly");
    let given = [caps(&["log", "flags.write"]), caps(&["log"]), caps(&["log"])];
    assert_eq!(live.given.borrow().as_slice(), given);
}

/// The same from the other side: the old version is gone before the update is
/// noticed, so the tick sees a plugin to start and not one to restart. The test
/// above met this now and then on a slow machine.
#[test]
fn an_update_to_a_plugin_that_has_ended_does_not_get_the_old_grant() {
    if deno_missing() {
        return;
    }
    for (tag, ending) in [("ended-finished", "Deno.exit(0);\n"), ("ended-crashed", "throw new Error('no');\n")] {
        let live = Live::new(tag, "sly", ending);
        grant(&live.profile, "sly", &["log", "flags.write"]);
        assert_eq!(live.tick(0), 1);
        live.wait_until_gone("sly");
        rewrite_manifest(&live.user, "sly", "2.0.0", &["log"]);
        assert_eq!(live.tick(0), 1);
        live.wait_until_gone("sly");
        assert_eq!(live.given.borrow().as_slice(), [caps(&["log", "flags.write"]), caps(&["log"])], "{tag}");
    }
}

const WAITS: &str = "for await (const _ of Deno.stdin.readable) { /* until it is killed */ }\n";

#[test]
fn an_unpacked_plugin_is_left_to_deno() {
    if deno_missing() {
        return;
    }
    let live = Live::new("unpacked", "mine", WAITS);
    let plugin = manifest::discover(&live.user).pop().unwrap();
    // Unpacked folders are outside both roots, so the reconciler does not find it.
    let elsewhere = live.root.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::rename(live.user.join("mine"), elsewhere.join("mine")).unwrap();
    let plugin = manifest::Plugin { dir: elsewhere.join("mine"), ..plugin };
    assert!(matches!(live.spawn(&plugin, caps(&["log"]), true), Spawn::Started));
    live.tick(1);
    let left_alone =
        live.shared.stopping.lock().unwrap().is_empty() && live.shared.writers.lock().unwrap().contains_key("mine");
    // Nothing else ends it: `deno --watch` outlives its stdin, and without a bwrap to
    // die with the test it held the test's output open, which hung CI.
    let dir = elsewhere.join("mine").display().to_string();
    let runs_it = |pid: &u32| {
        std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|c| String::from_utf8_lossy(&c).contains(&dir))
    };
    let scan = || -> Vec<u32> {
        let pids = std::fs::read_dir("/proc").unwrap().flatten().filter_map(|e| e.file_name().to_str()?.parse().ok());
        pids.filter(runs_it).collect()
    };
    // More than one look: a process just started has an empty command line for a moment.
    let mut started = scan();
    for _ in 0..1000 {
        if !started.is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
        started = scan();
    }
    started.iter().for_each(|pid| kill_process_group(*pid));
    assert!(!started.is_empty(), "no process runs {dir}");
    assert!(left_alone, "said {:?}", live.said.borrow());
}

#[test]
fn a_changed_grant_is_reported_once_and_reaches_an_idle_plugin() {
    if deno_missing() {
        return;
    }
    let live = Live::new("regrant", "idle", WAITS);
    assert_eq!(live.tick(0), 1);
    grant(&live.profile, "idle", &["log", "notify.send"]);
    for _ in 0..3 {
        live.tick(0);
    }
    let said = live.said.borrow().iter().filter(|l| l.contains("grant changed")).count();
    assert_eq!(said, 1, "{:?}", live.said.borrow());
    let granted = live.shared.listeners.lock().unwrap()["idle"].granted.clone();
    assert_eq!(granted, caps(&["log", "notify.send"]), "it has made no request to pick it up on");
}

/// Logs one line for every event it is sent.
const ECHO: &str = r#"const text = new TextDecoder();
let id = 0;
for await (const chunk of Deno.stdin.readable) {
  if (text.decode(chunk).includes("talker/changed")) {
    console.log(JSON.stringify({ id: ++id, method: "log.write", params: { message: "heard" } }));
  }
}
"#;

#[test]
fn an_event_stops_with_the_permission_and_the_subscription_with_the_plugin() {
    if deno_missing() {
        return;
    }
    let live = Live::new("events-revoked", "listener", ECHO);
    grant(&live.profile, "listener", &["log", "events.subscribe"]);
    assert_eq!(live.tick(0), 1);
    let store = Store::new(&live.profile);
    let send = |id: &str, method: &str, params: serde_json::Value| {
        let res =
            dispatch(id, &call(method, params), &store, &mut DiscordPresence::new(), &live.shared, &live.root, &[]);
        assert!(matches!(res, Response::Ok { .. }), "{res:?}");
    };
    send("talker", "events.declare", serde_json::json!({"name": "changed"}));
    send("listener", "events.subscribe", serde_json::json!({"type": "talker/changed"}));
    let heard = || std::fs::read_to_string(live.profile.join("plugin.log")).unwrap_or_default().lines().count();
    let publish = || send("talker", "events.publish", serde_json::json!({"type": "talker/changed"}));

    publish();
    for _ in 0..500 {
        if heard() == 1 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert_eq!(heard(), 1, "the control: it is delivered while allowed");

    grant(&live.profile, "listener", &["log"]);
    live.tick(0);
    publish();
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert_eq!(heard(), 1, "delivered after the permission was taken away");

    grant(&live.profile, "listener", &[]);
    live.tick(0);
    live.wait_until_gone("listener");
    assert!(live.shared.events.lock().unwrap().subscribers("talker/changed").is_empty());
}

#[test]
fn a_shipped_overlay_outlasts_the_process_but_not_the_switch() {
    if deno_missing() {
        return;
    }
    let live = Live::new("overlay-stays", "skinned", "Deno.exit(0);\n");
    let shipped = live.user.join("skinned/overlay");
    std::fs::create_dir_all(&shipped).unwrap();
    // What `register_static_overlays` does at launch.
    env().register_overlay("skinned", shipped.clone()).unwrap();
    assert_eq!(live.tick(0), 1);
    live.wait_until_gone("skinned");
    assert_eq!(fake().overlays.lock().unwrap().get("skinned"), Some(&shipped));

    std::fs::write(live.user.join("skinned/main.ts"), WAITS).unwrap();
    assert_eq!(live.tick(0), 1);
    std::fs::write(enablement::path_in(&live.profile), r#"{"skinned": false}"#).unwrap();
    live.tick(0);
    live.wait_until_gone("skinned");
    assert_eq!(fake().overlays.lock().unwrap().get("skinned"), None);
}
