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
        // `id` is this thread's own plugin — the process on the other end of
        // its pipe — and it is the only id the settings broker is given. A
        // plugin naming another one in its params reads and writes its own
        // document; see cordial_plugins::settings.
        "settings.get" | "settings.set" => settings::serve(Some(store), id, req),
        // ADR-020. Read-only on purpose: the answers belong to the user, so
        // the launcher writes them and the plugin is only told. The
        // declarations come from this plugin's own manifest, held by the
        // serving thread rather than taken from the request, for the reason
        // `id` is -- a plugin that could name its own schema could claim a
        // range it does not have.
        "preferences.get" => {
            let prefs = preferences::Store::new(store.profile_dir());
            preferences::serve(Some(&prefs), declared, id, req)
        }
        // ADR-007's worked example, finally reachable from the host the
        // client actually runs: cordial-plugins already speaks Discord's IPC
        // framing (presence.rs) and cordial_plugins::host::Session already
        // wires it up, but Session is only ever constructed in that crate's
        // own tests. This is the same wiring, once, for the real host —
        // reusing DiscordPresence rather than re-opening the socket search
        // here, so there is exactly one place that knows where Discord's IPC
        // socket might be.
        "presence.set" => match PresencePayload::parse(&req.params) {
            Ok(payload) => respond(req.id, presence.set(&payload)),
            Err(message) => Response::Error { id: req.id, message },
        },
        "presence.clear" => respond(req.id, presence.clear()),
        // An acknowledgement only: delivery is gated on the capability, not on
        // this call. `publish_core` sends every core event to every plugin
        // holding its capability, subscribed or not.
        "lifecycle.subscribe" => Response::Ok { id: req.id, result: serde_json::Value::Null },
        // **A snapshot, so a plugin that starts mid-session is not blind.**
        // The core events say what changed; this says what is true now, and
        // both come from the same updates in `game_log` -- see
        // `cordial_plugins::state`, which argues why Cordial keeps this rather
        // than every plugin folding the event stream into a private copy.
        //
        // Cheap enough to poll: one lock and a clone of six `Option`s.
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
        // ADR-010: a subdirectory of the plugin's own installed directory,
        // never an arbitrary path — `resolve_within` refuses anything that
        // would name somewhere else, the same treatment `manifest::Plugin`
        // gives a manifest's `entry`. Registration only takes effect for as
        // long as this plugin's own thread is alive; `serve` unregisters it
        // unconditionally when the process ends, so a disabled or removed
        // plugin's overlay never outlives it.
        "assets.override" => {
            if req.params.get("clear").and_then(|v| v.as_bool()) == Some(true) {
                env().unregister_overlay(id);
                return Response::Ok { id: req.id, result: serde_json::Value::Null };
            }
            let rel = req.params.get("dir").and_then(|v| v.as_str()).unwrap_or("overlay");
            match resolve_within(plugin_dir, rel) {
                Ok(resolved) => {
                    let shown = resolved.display().to_string();
                    env().register_overlay(id, resolved);
                    Response::Ok { id: req.id, result: serde_json::json!({"registered": shown}) }
                }
                Err(message) => Response::Error { id: req.id, message },
            }
        }
        // `flags.write`: a plugin's contribution to its own, machine-global
        // `flags.json` (ADR-013's open question — this file stays global
        // regardless of which profile granted the capability). Takes effect
        // at the next launch only; there is no live counterpart here because
        // `FFlag`/`FInt`/`FString` are read once at startup (ADR-005), which
        // is the entire reason `flags.write` and `flags.write.dynamic` are
        // two separate capabilities rather than one.
        "flags.set" => {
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
            respond(req.id, env().write_plugin_flags(id, &flat))
        }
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
        "events.publish" => {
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
            // **Straight down the `Writer`, not through the `Pump` the core
            // bus uses, and that asymmetry is deliberate.** The reason a core
            // event may never block is that its publisher is a thread the
            // client is waiting on; the publisher here is a plugin's own
            // serving thread, which exists to wait for exactly this plugin
            // and blocks nothing else in the process. Widening this to the
            // pump would make one plugin's publish lossy to buy a property
            // this path does not need. See `publish_core`.
            // Cloned out so that no write happens under the map's lock. A
            // subscriber that stops reading fills its pipe, and every plugin
            // start, exit and publish then waited behind this one.
            let writers: Vec<_> = {
                let writers = shared.writers.lock().unwrap_or_else(|e| e.into_inner());
                subscribers.iter().filter_map(|subscriber| writers.get(subscriber).cloned()).collect()
            };
            for writer in writers {
                // Best effort, the same as every other push in this
                // project: a subscriber that has already died is not a
                // reason to fail the publisher's call, and the write
                // error here would only repeat what that subscriber's own
                // thread is about to discover reading its closed stdout.
                let _ = writer.push(&Push { event: event_type.to_string(), payload: payload.clone() });
            }
            Response::Ok { id: req.id, result: serde_json::Value::Null }
        }
        // Authorised but not implemented yet. Distinct from `denied`, which
        // would send an author looking for a permission that was never the
        // problem. `flags.setDynamic` lands here permanently rather than
        // temporarily: it needs a live write into the running engine's own
        // `DFFlag` table, and nothing in this project has ever reached into
        // the engine process to do that — ADR-001 and ADR-003 rule out the
        // in-process access that would take, so this is not a gap waiting to
        // be filled, it is a capability whose effect has nowhere to live.
        other => Response::Error { id: req.id, message: format!("{other} is not implemented yet") },
    }
}

/// `plugin.log` past this is renamed to `plugin.log.1`, replacing any earlier
/// one, so a plugin that logs in a loop costs a profile two of these at most.
const PLUGIN_LOG_BYTES: u64 = 1024 * 1024;

/// Append one `log.write` message to `plugin.log` in the plugin's own profile, because a packaged
/// or Flatpak launch has no terminal for the log line to reach.
///
/// Deliberately not a logging subsystem: one size cap, no levels. Best effort: a plugin must not
/// stop because its log file could not be opened.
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

/// A subdirectory of `base`, refusing anything that would name somewhere
/// else. `rel` comes from a plugin's own `assets.override` call and is
/// treated as attacker-controlled the same way `manifest::Plugin::entry_path`
/// treats a manifest's `entry` — both cross a trust boundary from a process
/// Cordial does not control, and both get the same refusal rather than a
/// path that is quietly rewritten into something safe.
pub(super) fn resolve_within(base: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel_path = Path::new(rel);
    if rel_path.is_absolute() || rel_path.components().any(|c| c.as_os_str() == "..") {
        return Err(format!("{rel:?} must be a path inside the plugin's own directory"));
    }
    Ok(base.join(rel_path))
}

/// Turn a broker effect's plain `Result` into the wire `Response` — the
/// success case carries nothing back, so this only exists to spell the
/// error case the same way every time. Copied from
/// `cordial_plugins::host::respond` rather than imported: it is three lines,
/// and pulling it in would mean making it `pub` in a crate whose own doc
/// comment says `Session` is the only thing with a real broker for this.
fn respond(id: u64, result: Result<(), String>) -> Response {
    match result {
        Ok(()) => Response::Ok { id, result: serde_json::Value::Null },
        Err(message) => Response::Error { id, message },
    }
}
