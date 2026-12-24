//! Every method the shipped plugins call must exist, with a shape the handler accepts and a
//! capability the manifest requests.
//!
//! **Do not rely on this crate's end to end tests for this.** They serve requests with a few
//! lines of their own, while `cordial-run` runs `cordial_plugin_host`, so a plugin can be refused
//! everything with those tests green.
//!
//! The plugins are read as text: running them needs Deno, and a test that skips itself reports
//! success for nothing.

use std::path::{Path, PathBuf};

/// `plugins/`, at the repository root.
fn plugins_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../plugins")
}

/// Every `main.ts` under `plugins/`, with the id of the plugin it belongs to.
fn shipped() -> Vec<(String, String, PathBuf)> {
    let mut out = Vec::new();
    let dir = plugins_dir();
    let entries =
        std::fs::read_dir(&dir).unwrap_or_else(|e| panic!("plugins/ should be readable at {}: {e}", dir.display()));
    for entry in entries.flatten() {
        let path = entry.path();
        let manifest = path.join("plugin.json");
        let entry_file = path.join("main.ts");
        if !manifest.is_file() || !entry_file.is_file() {
            continue;
        }
        let id = path.file_name().unwrap().to_string_lossy().into_owned();
        let source = std::fs::read_to_string(&entry_file).expect("main.ts should be readable");
        out.push((id, source, manifest));
    }
    assert!(
        out.len() >= 3,
        "expected to find the shipped plugins with entry modules; found {}. \
         If plugins moved, this test is looking in the wrong place and is \
         asserting nothing.",
        out.len()
    );
    out
}

/// Every method named in a `call("...")` in `source`, with its byte offset. Anchored on `call("`
/// because comments in these files quote method names.
fn calls(source: &str) -> Vec<(String, usize)> {
    let mut out = Vec::new();
    let mut rest = source;
    let mut base = 0usize;
    while let Some(at) = rest.find("call(\"") {
        let start = at + "call(\"".len();
        let Some(end) = rest[start..].find('"') else { break };
        out.push((rest[start..start + end].to_string(), base + start));
        base += start + end;
        rest = &rest[start + end..];
    }
    out
}

fn requested_capabilities(manifest: &Path) -> Vec<String> {
    let text = std::fs::read_to_string(manifest).expect("plugin.json should be readable");
    let parsed: serde_json::Value =
        serde_json::from_str(&text).unwrap_or_else(|e| panic!("{} should be valid JSON: {e}", manifest.display()));
    parsed["capabilities"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect())
        .unwrap_or_default()
}

/// Asks the broker's question on the broker's table. Catches a capability name used as a method,
/// such as `settings.read`.
#[test]
fn every_method_a_shipped_plugin_calls_exists() {
    for (id, source, _) in shipped() {
        for (method, _) in calls(&source) {
            assert!(
                cordial_plugins::protocol::required_capability(&method).is_some(),
                "plugins/{id}/main.ts calls {method:?}, which is not a method. \
                 The closed table is in cordial-plugins/src/protocol.rs. \
                 Note that several capability names look like methods and are \
                 not: settings.read is the capability, settings.get is the call."
            );
        }
    }
}

/// A call whose capability the manifest never asked for is always refused.
#[test]
fn a_shipped_plugin_asks_for_what_its_calls_need() {
    // Deliberate: `flag-inspector` calls `flags.set` without `flags.write` so that users see the
    // refusal. A second exception has to be argued for here.
    const DELIBERATELY_REFUSED: &[(&str, &str)] = &[("flag-inspector", "flags.set")];

    for (id, source, manifest) in shipped() {
        let held = requested_capabilities(&manifest);
        for (method, _) in calls(&source) {
            if DELIBERATELY_REFUSED.contains(&(id.as_str(), method.as_str())) {
                continue;
            }
            let needed =
                cordial_plugins::protocol::required_capability(&method).expect("covered by the test above").name();
            assert!(
                held.iter().any(|c| c == needed),
                "plugins/{id}/main.ts calls {method:?}, which needs {needed:?}, \
                 but its plugin.json requests {held:?}. Every such call comes \
                 back denied, and a plugin that never checks the status of a \
                 reply cannot tell that from success."
            );
        }
    }
}

/// `flags.set` takes a `values` object and nothing else. A crude text check of a shape that
/// otherwise fails silently.
#[test]
fn a_shipped_plugin_sets_flags_with_a_values_object() {
    for (id, source, _) in shipped() {
        for (method, at) in calls(&source) {
            if method != "flags.set" {
                continue;
            }
            // Char-boundary safe: these files carry em dashes in their
            // comments, and a byte slice that lands mid-character panics with
            // an error about the string rather than about the plugin.
            let mut end = source.len().min(at + 240);
            while end > at && !source.is_char_boundary(end) {
                end -= 1;
            }
            let tail = &source[at..end];
            assert!(
                tail.contains("values"),
                "plugins/{id}/main.ts calls flags.set without a values object. \
                 The handler in cordial-plugin-host/src/dispatch.rs refuses \
                 anything else with \"flags.set needs a values object\". \
                 The call reads: {}",
                tail.lines().take(4).collect::<Vec<_>>().join(" ")
            );
        }
    }
}

/// A push carries `event` and no `id`, so a dispatcher that looks every line up by id silently
/// discards pushes. Plugin authors copy these files, so all of them must split the two.
#[test]
fn every_shipped_plugin_tells_a_push_from_a_reply() {
    for (id, source, _) in shipped() {
        assert!(
            source.contains("event"),
            "plugins/{id}/main.ts never mentions the `event` field, so its \
             dispatcher cannot be separating a push from a reply. A plugin \
             with this shape silently discards every event it is sent."
        );
    }
}

/// Valid JSON is not enough: a manifest that does not parse as the struct makes the plugin vanish
/// from Settings.
#[test]
fn every_shipped_manifest_deserialises_as_a_manifest() {
    for (id, _, manifest) in shipped() {
        let text = std::fs::read_to_string(&manifest).expect("readable");
        let parsed: Result<cordial_plugins::manifest::Manifest, _> = serde_json::from_str(&text);
        let m = parsed.unwrap_or_else(|e| {
            panic!("plugins/{id}/plugin.json is not a Manifest: {e}");
        });
        assert_eq!(m.id, id, "a plugin's id must match its directory name");
        assert!(!m.entry.is_empty(), "plugins/{id} has an entry module and should declare it");
    }
}

/// An unparseable capability is silently left out of the grant, and of the prompt.
#[test]
fn every_capability_a_shipped_manifest_names_is_real() {
    for (id, _, manifest) in shipped() {
        for name in requested_capabilities(&manifest) {
            assert!(
                cordial_plugins::capability::Capability::parse(&name).is_some(),
                "plugins/{id}/plugin.json asks for {name:?}, which is not a capability"
            );
        }
    }
}

/// A choice default outside its own options (a renamed mode) cannot be selected in the row and
/// hands the plugin a value it would reject.
#[test]
fn a_declared_choice_defaults_to_one_of_its_own_options() {
    use cordial_plugins::preferences::Field;
    for (id, _, manifest) in shipped() {
        let text = std::fs::read_to_string(&manifest).expect("readable");
        let m: cordial_plugins::manifest::Manifest = serde_json::from_str(&text).expect("covered by the test above");
        for field in &m.preferences {
            let Field::Choice { default, options } = &field.field else { continue };
            assert!(
                options.iter().any(|o| &o.value == default),
                "plugins/{id}: preference {:?} defaults to {default:?}, which is not \
                 one of its options {:?}",
                field.key,
                options.iter().map(|o| &o.value).collect::<Vec<_>>()
            );
        }
    }
}

/// `main.ts`'s fallback Discord application id must match `discord_presence_plugin.rs` and the
/// registered one. Discord accepts an unknown id and shows nothing, so a wrong digit is
/// invisible.
#[test]
fn the_presence_plugin_falls_back_to_cordials_real_application_id() {
    let (_, main, _) = shipped()
        .into_iter()
        .find(|(id, _, _)| id == "discord-presence")
        .expect("the shipped discord-presence plugin should be there");
    assert!(
        main.contains(r#"const DEFAULT_CLIENT_ID = "1543200871767212062";"#),
        "plugins/discord-presence/main.ts no longer declares Cordial's registered \
         application id as its fallback"
    );
    assert!(
        !main.contains("1234567890123456"),
        "the placeholder application id is back in plugins/discord-presence/main.ts"
    );
}

/// `preferences.get` sits under `settings.read`, and the answers also arrive in the handshake, so
/// a missing capability fails nowhere: the field is just always null.
#[test]
fn a_plugin_declaring_preferences_also_requests_settings_read() {
    for (id, source, manifest) in shipped() {
        let text = std::fs::read_to_string(&manifest).expect("readable");
        let m: cordial_plugins::manifest::Manifest = serde_json::from_str(&text).expect("covered by the test above");
        if m.preferences.is_empty() || !source.contains("preferences") {
            continue;
        }
        assert!(
            m.capabilities.iter().any(|c| c == "settings.read"),
            "plugins/{id}: reads preferences but does not request settings.read, \
             so the answers arrive as null and the user's choice is silently ignored"
        );
    }
}
