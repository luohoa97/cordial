use super::*;

/// Serve one authorised request. The broker has already decided this may
/// proceed, so this only has to do the work.
pub(super) fn dispatch(
    id: &str,
    req: &Request,
    store: &Store,
    presence: &mut DiscordPresence,
    shared: &Shared,
    plugin_dir: &Path,
    declared: &[preferences::Declaration],
) -> Response {
    match req.method.as_str() {
        // `id` is this thread's own plugin and the only id the settings broker is
        // given, so a plugin naming another in its params reaches its own
        // document.
        "settings.get" | "settings.set" => settings::serve(Some(store), id, req),
        // ADR-096. Read-only, as the answers belong to the user. The declarations
        // come from this plugin's manifest, never from the request, so it cannot
        // claim a range it does not have.
        "preferences.get" => {
            let prefs = preferences::Store::new(store.profile_dir());
            preferences::serve(Some(&prefs), declared, id, req)
        }
        // ADR-007's worked example. `DiscordPresence` is reused so only one place
        // knows where Discord's IPC socket may be.
        "presence.set" => match PresencePayload::parse(&req.params) {
            Ok(payload) => respond(req.id, presence.set(&payload)),
            Err(message) => Response::Error { id: req.id, message },
        },
        "presence.clear" => respond(req.id, presence.clear()),
        // An acknowledgement only: delivery is gated on the capability, not on
        // this call. `publish_core` sends every core event to every plugin
        // holding its capability, subscribed or not.
        "lifecycle.subscribe" => Response::Ok { id: req.id, result: serde_json::Value::Null },
        // A snapshot, so a plugin that starts mid-session is not blind to what is
        // true now (`cordial_plugins::state`). Cheap enough to poll.
        "state.get" => Response::Ok {
            id: req.id,
            result: serde_json::to_value(env().session_state()).unwrap_or(serde_json::Value::Null),
        },
        "flags.list" => {
            let list: Vec<_> = env()
                .resolved_flags()
                .into_iter()
                .map(|f| serde_json::json!({ "key": f.key, "value": f.value, "source": f.source }))
                .collect();
            Response::Ok { id: req.id, result: serde_json::Value::Array(list) }
        }
        "flags.get" => {
            let key = req.params.get("key").and_then(|v| v.as_str()).unwrap_or_default();
            let value = env()
                .resolved_flags()
                .into_iter()
                .find(|f| f.key == key)
                .map(|f| serde_json::json!({ "value": f.value, "source": f.source }));
            Response::Ok { id: req.id, result: value.unwrap_or(serde_json::Value::Null) }
        }
        "log.write" => {
            let msg = req.params.get("message").and_then(|v| v.as_str()).unwrap_or("");
            for line in msg.lines() {
                tracing::info!(target: "plugins", "[{id}] {line}");
            }
            append_plugin_log(store.profile_dir(), id, msg);
            Response::Ok { id: req.id, result: serde_json::Value::Null }
        }
        // ADR-007's other two brokered effects: the plugin sends a payload,
        // Cordial owns the D-Bus connection. Neither call learns anything
        // about the bus it went over.
        "notify.send" => {
            let summary = req.params.get("summary").and_then(|v| v.as_str());
            let body = req.params.get("body").and_then(|v| v.as_str()).unwrap_or("");
            match summary {
                Some(summary) => respond(req.id, notify::send(summary, body)),
                None => Response::Error { id: req.id, message: "notify.send needs a summary".into() },
            }
        }
        "url.open" => match req.params.get("url").and_then(|v| v.as_str()) {
            Some(url) => respond(req.id, urlopen::open(url)),
            None => Response::Error { id: req.id, message: "url.open needs a url".into() },
        },
        "assets.override" => assets_override(id, req, plugin_dir),
        "flags.set" => flags_set(id, req),
        // ADR-006. `id` namespaces `declare` and gates `publish` the same way
        // it gates `settings.*` above: it is Cordial's own record of which
        // process is on the pipe, never a field the request could set.
        "events.declare" => match req.params.get("name").and_then(|v| v.as_str()) {
            Some(name) => {
                let mut events = shared.events.lock().unwrap_or_else(|e| e.into_inner());
                match events.declare(id, name) {
                    Ok(event_type) => Response::Ok { id: req.id, result: serde_json::json!({"type": event_type}) },
                    Err(message) => Response::Error { id: req.id, message },
                }
            }
            None => Response::Error { id: req.id, message: "events.declare needs a name".into() },
        },
        "events.subscribe" => match req.params.get("type").and_then(|v| v.as_str()) {
            Some(event_type) => {
                let mut events = shared.events.lock().unwrap_or_else(|e| e.into_inner());
                match events.subscribe(id, event_type) {
                    Ok(()) => Response::Ok { id: req.id, result: serde_json::Value::Null },
                    Err(message) => Response::Error { id: req.id, message },
                }
            }
            None => Response::Error { id: req.id, message: "events.subscribe needs a type".into() },
        },
        "events.publish" => events_publish(id, req, shared),
        // Authorised but not implemented, which is distinct from `denied`.
        // `flags.setDynamic` stays here: it would need a live write into the
        // engine's `DFFlag` table, which ADR-001 and ADR-003 rule out.
        other => Response::Error { id: req.id, message: format!("{other} is not implemented yet") },
    }
}

/// ADR-010: a subdirectory of the plugin's own installed directory, never an
/// arbitrary path (`resolve_within`). Registration lasts only while the plugin's
/// thread lives, since `serve` unregisters it when the process ends.
fn assets_override(id: &str, req: &Request, plugin_dir: &Path) -> Response {
    if req.params.get("clear").and_then(|v| v.as_bool()) == Some(true) {
        env().unregister_overlay(id);
        return Response::Ok { id: req.id, result: serde_json::Value::Null };
    }
    let rel = req.params.get("dir").and_then(|v| v.as_str()).unwrap_or("overlay");
    match resolve_within(plugin_dir, rel) {
        Ok(resolved) => {
            let shown = resolved.display().to_string();
            match env().register_overlay(id, resolved) {
                Ok(()) => Response::Ok { id: req.id, result: serde_json::json!({"registered": shown}) },
                Err(message) => Response::Error { id: req.id, message },
            }
        }
        Err(message) => Response::Error { id: req.id, message },
    }
}

/// `flags.write`: a plugin's contribution to its own machine-global
/// `flags.json` (ADR-013). It takes effect at the next launch, because
/// `FFlag`/`FInt`/`FString` are read once at startup (ADR-005), which is why
/// `flags.write.dynamic` is a separate capability.
fn flags_set(id: &str, req: &Request) -> Response {
    let Some(values) = req.params.get("values").and_then(|v| v.as_object()) else {
        return Response::Error { id: req.id, message: "flags.set needs a values object".into() };
    };
    let flat: BTreeMap<String, String> = values
        .iter()
        .map(|(k, v)| {
            let s = match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            (k.clone(), s)
        })
        .collect();
    match env().write_plugin_flags(id, &flat) {
        Ok(changed) => Response::Ok { id: req.id, result: serde_json::json!({"changed": changed}) },
        Err(message) => Response::Error { id: req.id, message },
    }
}

fn events_publish(id: &str, req: &Request, shared: &Shared) -> Response {
    let Some(event_type) = req.params.get("type").and_then(|v| v.as_str()) else {
        return Response::Error { id: req.id, message: "events.publish needs a type".into() };
    };
    let subscribers = {
        let events = shared.events.lock().unwrap_or_else(|e| e.into_inner());
        if !events.may_publish(id, event_type) {
            return Response::Error {
                id: req.id,
                message: format!(
                    "{id:?} may not publish on {event_type:?}; it must declare that type before publishing on it"
                ),
            };
        }
        events.subscribers(event_type).into_iter().map(str::to_string).collect::<Vec<_>>()
    };
    let payload = req.params.get("payload").cloned().unwrap_or(serde_json::Value::Null);
    // Asked for once and kept, so checked against what each may have now.
    let subscribers: Vec<String> = {
        let listeners = shared.listeners.lock().unwrap_or_else(|e| e.into_inner());
        let allowed = |s: &String| listeners.get(s).is_some_and(|l| l.granted.contains(&Capability::EventsSubscribe));
        subscribers.into_iter().filter(allowed).collect()
    };
    // Straight down the `Writer`, not through a `Pump`: blocking the publisher's own
    // serving thread holds up nothing else, and publishes stay lossless. Writers are
    // cloned out so a subscriber that stops reading cannot hold the map's lock against
    // every start, exit and publish.
    let writers: Vec<_> = {
        let writers = shared.writers.lock().unwrap_or_else(|e| e.into_inner());
        subscribers.iter().filter_map(|subscriber| writers.get(subscriber).cloned()).collect()
    };
    for writer in writers {
        // Best effort: a dead subscriber must not fail the publisher's call.
        let _ = writer.push(&Push { event: event_type.to_string(), payload: payload.clone() });
    }
    Response::Ok { id: req.id, result: serde_json::Value::Null }
}

/// `plugin.log` past this is renamed to `plugin.log.1`, replacing any earlier
/// one, so a plugin that logs in a loop costs a profile two of these at most.
const PLUGIN_LOG_BYTES: u64 = 1024 * 1024;

/// Append one `log.write` message to `plugin.log` in the profile, because a
/// packaged or Flatpak launch has no terminal. One size cap, best effort.
pub(super) fn append_plugin_log(profile_dir: &Path, id: &str, message: &str) {
    append_plugin_log_capped(profile_dir, id, message, PLUGIN_LOG_BYTES);
}

pub(super) fn append_plugin_log_capped(profile_dir: &Path, id: &str, message: &str, most: u64) {
    use std::io::Write;
    // Every plugin is served on its own thread. One `write_all` keeps a message
    // whole: `writeln!` on a bare file is a write per fragment, and two plugins
    // logging at once left lines starting `[[`. The lock is for the rename.
    static LOG: Mutex<()> = Mutex::new(());
    let mut text: String = message.lines().map(|line| format!("[{id}] {line}\n")).collect();
    // One request may be 4 MiB, which would make the cap a fiction.
    if text.len() as u64 > most {
        let end = (0..most as usize).rev().find(|&end| text.is_char_boundary(end)).unwrap_or(0);
        text.truncate(end);
        text.push('\n');
    }
    let path = profile_dir.join("plugin.log");
    let _one_at_a_time = LOG.lock().unwrap_or_else(|e| e.into_inner());
    if std::fs::metadata(&path).is_ok_and(|m| m.len() + text.len() as u64 > most) {
        let _ = std::fs::rename(&path, profile_dir.join("plugin.log.1"));
    }
    let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(&path) else {
        return;
    };
    let _ = file.write_all(text.as_bytes());
}

/// A subdirectory of `base`. `rel` comes from a plugin's `assets.override`, so anything
/// naming somewhere else is refused, not rewritten, as in `manifest::Plugin::entry_path`,
/// including a link out, which would root the overlay outside the plugin.
pub(super) fn resolve_within(base: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() || rel_path.components().any(|c| c.as_os_str() == "..") {
        return Err(format!("{rel:?} must be a path inside the plugin's own directory"));
    }
    let path = base.join(rel_path);
    // One that is not there names nothing to serve, and whoever registers it says so.
    if let (Ok(real), Ok(base)) = (path.canonicalize(), base.canonicalize())
        && !real.starts_with(base)
    {
        return Err(format!("{rel:?} is a link out of the plugin's own directory"));
    }
    Ok(path)
}

/// A broker effect's `Result` as the wire `Response`.
fn respond(id: u64, result: Result<(), String>) -> Response {
    match result {
        Ok(()) => Response::Ok { id, result: serde_json::Value::Null },
        Err(message) => Response::Error { id, message },
    }
}
