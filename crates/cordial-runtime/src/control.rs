//! The Android runtime's end of `cordial.runtime/1` (ADR-055,
//! `docs/runtime-spec.md`). The server is `cordial-protocol-runtime` (ADR-066); what
//! is here is the settings table, the quit door and the publishers.
//!
//! JSON lines on `ctl.sock` in a `0700` session directory under the profile. **The
//! runtime listens and the launcher connects**, so a restarted launcher finds the
//! same runtime.
//!
//! `settings.set`/`get` go through [`crate::live_settings::apply`], the one
//! implementation per setting. `lifecycle.stop` sets
//! [`crate::android::looper::request_quit`]. Only events something publishes are
//! declared, since a declared event nothing sends is a stub that lies.
//!
//! **Events never block an engine thread**: they go into a bounded `EventQueue`
//! that drops and counts (`events.dropped`), and a pump thread does the writing
//! with a timeout.
//!
//! **Closing the socket does not stop the runtime** (ADR-031); a newer controller
//! supersedes an older one. A line that does not parse closes the connection; an
//! out-of-range value is dropped and counted (spec section 9).
//!
//! The verb set is closed: nothing here runs code, reads a file on a peer's
//! say-so or reaches the engine (ADR-001, ADR-003). It is not `devctl` (ADR-019).

use cordial_protocol::msg::{self, ClientIdent, RuntimeIdent};
use cordial_protocol::settings::{Applies, Update};
use cordial_protocol::socket;
pub use cordial_protocol_runtime::{bound, now_ms, serve_in, Backend, Server, SESSION_DIR_ENV};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

/// This runtime's handshake id. The launcher trusts a manifest's `id`, not this
/// (spec section 1); the built-in runtime has no manifest, so both share a
/// constant.
pub use cordial_protocol_launcher::BUILTIN_RUNTIME_ID as RUNTIME_ID;

/// The real thing: this process.
struct Engine;

impl Backend for Engine {
    fn apply(&self, update: &Update) -> Option<String> {
        crate::live_settings::apply(update)
    }

    fn current(&self) -> BTreeMap<String, Value> {
        crate::live_settings::current()
    }

    fn declared(&self) -> BTreeMap<String, Applies> {
        declared_settings()
    }

    fn stop(&self) {
        tracing::info!(target: "ctl", "lifecycle.stop: asking the pump to stop");
        crate::android::looper::request_quit();
    }

    fn client(&self) -> ClientIdent {
        ClientIdent {
            name: "Roblox".into(),
            // Set once the engine's version has been read from the binary, which
            // is after the socket is listening; a launcher that asks sooner is
            // told so rather than given a guess, and `engine.version` follows.
            version: std::env::var("CORDIAL_ENGINE_VERSION")
                .ok()
                .filter(|v| !v.is_empty())
                .unwrap_or_else(|| "unknown".into()),
            build: format!("android-{}", std::env::consts::ARCH),
        }
    }

    fn runtime(&self) -> RuntimeIdent {
        RuntimeIdent { id: RUNTIME_ID.into(), version: env!("CARGO_PKG_VERSION").into() }
    }
}

/// ADR-044's classification. Wire keys are live; the launch-environment ones are
/// listed so the launcher can say "next launch", and `settings.set` reports them
/// in `ignored`.
pub fn declared_settings() -> BTreeMap<String, Applies> {
    let mut m: BTreeMap<String, Applies> =
        cordial_protocol::settings::KEYS.iter().map(|k| (k.to_string(), Applies::Live)).collect();
    for key in NEXT_LAUNCH_KEYS {
        m.insert(key.to_string(), Applies::NextLaunch);
    }
    m
}

/// Keys read from the launch environment that a running game cannot take. A test
/// holds this to the launcher's `settings_table`.
pub const NEXT_LAUNCH_KEYS: [&str; 11] = [
    "graphics",
    "graphics_optimization_mode",
    "present_mode",
    "mangohud",
    "vkbasalt",
    "unpacked_plugins",
    "touchscreen",
    "sound_delay",
    "render_scale",
    "gpu",
    "frame_spacing",
];

static SERVER: OnceLock<Server> = OnceLock::new();

/// Start serving. Failure is logged and ignored: the game still runs.
///
/// Call no earlier than after the profile has latched and its lock is claimed,
/// since a stale session directory is cleaned out.
pub fn start() {
    if SERVER.get().is_some() {
        return;
    }
    let dir = cordial_protocol_runtime::session_dir(&crate::profile::active());
    match serve_in(&dir, Arc::new(Engine)) {
        Ok(server) => {
            tracing::debug!(target: "ctl", "cordial.runtime/1 listening on {}", socket::socket_path(&dir).display());
            let _ = SERVER.set(server);
        }
        Err(e) => {
            tracing::warn!(target: "ctl", "could not listen in {} ({e}); the launcher has no channel to this client", dir.display())
        }
    }
}

// ---- the process-wide publishers --------------------------------------------

/// Called from the log watcher when the engine's log says a game was joined.
/// A no-op when no server is running, so it can sit in `game_log` without
/// caring whether this process is one.
pub fn game_joined(state: &cordial_plugins::state::SessionState) {
    let (Some(server), Some(place_id)) = (SERVER.get(), state.place_id) else { return };
    let joined = msg::GameJoined {
        place_id,
        universe_id: state.universe_id,
        job_id: state.job_id.clone(),
        // The log watcher keeps seconds; the wire is milliseconds.
        at: state.joined_at.map(|s| s * 1000).unwrap_or_else(now_ms),
    };
    // The log line that says a game was joined names the user, which is the
    // only way this runtime ever learns somebody is signed in. There is no
    // source for "signed out", so it is never claimed.
    let session = msg::SessionState { signed_in: state.user_id.is_some(), user_id: state.user_id };
    server.publish_game_joined(joined);
    server.publish_session_state(session);
}

pub fn game_left() {
    if let Some(server) = SERVER.get() {
        server.publish_game_left(msg::GameLeft { at: now_ms() });
    }
}

/// Mirror a core event plugins also receive, called from
/// `plugin_host::publish_core`, which every producer goes through.
pub fn mirror_core_event(name: &str, payload: &Value) {
    let Some(server) = SERVER.get() else { return };
    match name {
        cordial_plugins::core_events::ENGINE_VERSION => {
            if let Some(v) = payload.get("version").and_then(Value::as_str).filter(|v| !v.is_empty()) {
                server.publish_engine_version(bound(v));
            }
        }
        cordial_plugins::core_events::GAME_PRESENCE => server.publish_game_presence(presence_from(payload)),
        cordial_plugins::core_events::CLIENT_SHUTDOWN => server.shut_down(),
        _ => {}
    }
}

/// The wire's presence from the plugin payload, typed and truncated to the
/// protocol's 512 bytes so one long `details` does not lose the whole presence.
fn presence_from(payload: &Value) -> msg::GamePresence {
    let text = |k: &str| payload.get(k).and_then(Value::as_str).map(bound);
    msg::GamePresence {
        details: text("details"),
        state: text("state"),
        start: payload.get("start").and_then(Value::as_i64),
        end: payload.get("end").and_then(Value::as_i64),
        large_image_key: text("large_image_key"),
        large_text: text("large_text"),
        small_image_key: text("small_image_key"),
        small_text: text("small_text"),
    }
}
#[cfg(test)]
mod tests;
