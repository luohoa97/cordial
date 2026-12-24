//! The Android runtime's end of `cordial.runtime/1` (ADR-055, `docs/runtime-spec.md`).
//!
//! The server itself -- socket, handshake, event queue, pump -- is
//! `cordial-runtime-core`, shared with the other first-party runtime (ADR-066).
//! What is left here is what only this process can answer: the settings table,
//! the quit door, and the publishers the log watcher and plugin host call.
//!
//! The launcher and this process are two programs, and this is the channel they
//! talk over: JSON lines on a Unix socket, `ctl.sock`, in a `0700` session
//! directory under the profile. **The runtime listens and the launcher
//! connects**, because the launcher can be restarted while a game runs and has
//! to find the same runtime again. That is the whole of why this is a path and
//! not a descriptor handed over at spawn.
//!
//! What it serves, and what it will not:
//!
//! * `hello`, and version negotiation: the live set is the intersection of the
//!   two sides' capabilities, each at the lower version, and a request for
//!   anything outside it is `unsupported`. A request before `hello` is
//!   `not_ready`.
//! * `settings.set` and `settings.get` over the closed key set, through
//!   [`crate::live_settings::apply`], the table that used to sit behind the
//!   version-0 settings socket, so one setting has one implementation.
//!   `settings.get` carries the per-key declaration (`live` or `next-launch`),
//!   which ADR-044's table used to hold only in the launcher.
//! * `lifecycle.stop`, mapped to [`crate::android::looper::request_quit`], the
//!   door the window's close button and `close_on_leave` already use. The grace
//!   is the launcher's: it sends `SIGTERM` after it, and `SIGTERM` lands on the
//!   same flag.
//! * `state.get`: the latest value of each event below, for a launcher that
//!   attached late or reattached.
//! * Events: `game.joined`, `game.left`, `session.state`, `engine.version` and
//!   `game.presence`. Nothing else is declared, because a declared event that
//!   nothing publishes is a stub that lies. `lifecycle.ready` and `health` are
//!   not sent: the engine has no ready signal anyone publishes, and the
//!   launcher's freeze recovery reads the engine's log itself.
//!
//! **Events never block an engine thread.** They are produced on the log
//! watcher's thread and on whichever thread resolves an icon, and go into
//! [`EventQueue`], whose `push` takes a lock for a `VecDeque` operation and
//! returns. At 256 waiting it drops the newest and counts, and the count goes
//! out as `events.dropped`. A pump thread of this module's own does the
//! blocking write, with a timeout, so a launcher that stops reading costs a
//! dropped connection and not a stalled engine.
//!
//! **Closing the socket does not stop the runtime.** The launcher closing its
//! window is the ordinary case (ADR-031), and a launcher that crashes should
//! not take a game with it. On EOF the connection thread ends and the listener
//! keeps listening; the next `hello` is a reattach. A newer controller replaces
//! an older one, which is sent `bye {reason:"superseded"}`.
//!
//! **A line that does not parse closes the connection, never the runtime.** A
//! frame that parses but carries an out-of-range value is dropped and counted,
//! and the connection stays, which is the split `docs/runtime-spec.md` section 9
//! draws.
//!
//! Nothing here can run anything, read a file on a peer's say-so or reach the
//! engine: the verb set is closed (ADR-001, ADR-003). It is also not `devctl`,
//! which is opt-in and can inject input and capture frames (ADR-019) and is not
//! part of the protocol. Access is by directory: `0700`, inside a profile the
//! plugin sandbox does not bind.

use cordial_protocol::msg::{self, ClientIdent, RuntimeIdent};
use cordial_protocol::settings::{Applies, Update};
use cordial_protocol::socket;
pub use cordial_runtime_core::{bound, now_ms, serve_in, Backend, Server, SESSION_DIR_ENV};
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::{Arc, OnceLock};

/// The id this runtime gives in its handshake, and the one the launcher expects
/// of the built-in runtime. A manifest's `id` is what the launcher trusts for
/// keyring entries and its report, never this one (spec section 1); the built-in
/// runtime has no manifest, so the launcher holds the same constant.
pub use cordial_runtime_link::BUILTIN_RUNTIME_ID as RUNTIME_ID;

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

/// ADR-044's classification, as this runtime declares it.
///
/// The keys the wire carries are live. The rest are the launch-environment
/// settings this process reads once, which a running game cannot take: they are
/// listed so the launcher can say "next launch" from the runtime's own word and
/// not from its private copy of the table, and they are not in
/// `cordial_protocol::settings::KEYS`, so `settings.set` cannot carry them and
/// reports them in `ignored` like any other key it does not take.
pub fn declared_settings() -> BTreeMap<String, Applies> {
    let mut m: BTreeMap<String, Applies> =
        cordial_protocol::settings::KEYS.iter().map(|k| (k.to_string(), Applies::Live)).collect();
    for key in NEXT_LAUNCH_KEYS {
        m.insert(key.to_string(), Applies::NextLaunch);
    }
    m
}

/// The keys this runtime reads from its launch environment and cannot change in
/// a running game. A test holds it to the launcher's `settings_table`: the graphics backend and device
/// profile are settled before engine initialisation, the present mode is a
/// swapchain field only the engine rebuilds, the Vulkan layers load at instance
/// creation, the unpacked-plugin list is built once (ADR-038), and the engine
/// is told about the touchscreen (ADR-079) and its density once.
pub const NEXT_LAUNCH_KEYS: [&str; 8] = [
    "graphics",
    "graphics_optimization_mode",
    "present_mode",
    "mangohud",
    "vkbasalt",
    "unpacked_plugins",
    "touchscreen",
    "render_scale",
];

static SERVER: OnceLock<Server> = OnceLock::new();

/// Start serving for this process. Failure is reported and ignored: a runtime
/// that cannot take a controller still plays, and the launcher then has no
/// channel and says so, rather than the game refusing to start.
///
/// Called where `live_settings::start` was, and nowhere earlier: the profile
/// has latched by then, and the profile lock has been claimed, so no other
/// runtime owns the directory a stale session is cleaned out of.
pub fn start() {
    if SERVER.get().is_some() {
        return;
    }
    let dir = cordial_runtime_core::session_dir(&crate::profile::active());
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

/// Mirror a core event that plugins also receive. Called from
/// `plugin_host::publish_core`, which every producer already goes through, so
/// there is one place that knows which of them the launcher wants. Events with
/// no protocol counterpart (`client.launch` and `client.shutdown` are the
/// launcher's own to synthesise) fall through.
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

/// The wire's presence from the plugin payload. The payload also carries
/// `place_id` and `job_id`, which the wire's presence does not, and strings the
/// protocol bounds at 512 bytes, so the projection is typed and truncated here
/// rather than leaving the launcher to drop a whole presence for one long
/// `details`.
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
