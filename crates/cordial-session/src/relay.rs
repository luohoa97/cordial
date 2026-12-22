//! The session's own `cordial.runtime/1` server, which the launcher connects to
//! in place of the runtime's (ADR-070 decision 5).
//!
//! **The launcher needs one codec and no new verbs**, so this is the protocol
//! the runtime speaks, re-served: the events the session heard from the runtime
//! are published again, and the one request that must reach the runtime,
//! `lifecycle.stop`, is passed on. Everything else is answered here, because
//! this process is the only controller the runtime has and a launcher that
//! also connected to it would supersede the session and silence its plugins.
//!
//! Settings are declared unsupported for the same reason the Rosemary runtime
//! declares them so: nothing applies one, and saying otherwise is the stub that
//! lies.

use cordial_protocol::msg::{self, names, ClientIdent, RuntimeIdent};
use cordial_protocol::settings::{Applies, Update};
use cordial_protocol::Event;
use cordial_runtime_core::{Backend, Server};
use cordial_runtime_link::Link;
use serde_json::Value;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// What the launcher's `lifecycle.stop` becomes: a flag the supervising loop
/// reads, and, once the link is up, the same request to the runtime.
pub struct Relay {
    runtime_id: String,
    stop: AtomicBool,
    link: Mutex<Option<Arc<Link>>>,
    session_state: Mutex<msg::SessionState>,
}

impl Relay {
    pub fn new(runtime_id: String) -> Arc<Relay> {
        Arc::new(Relay {
            runtime_id,
            stop: AtomicBool::new(false),
            link: Mutex::new(None),
            session_state: Mutex::new(msg::SessionState { signed_in: false, user_id: None }),
        })
    }

    /// The stop flag, for a signal handler to set: the launcher ending the
    /// process the way it ends any client must end the game, not orphan it.
    pub fn stop_flag(&self) -> &AtomicBool {
        &self.stop
    }

    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    pub fn attach(&self, link: Arc<Link>) {
        *self.link.lock().unwrap_or_else(|e| e.into_inner()) = Some(link);
    }

    /// Pass the stop on to the runtime. `false` when there is no link to pass it
    /// over, which the caller answers by ending the process itself.
    pub fn forward_stop(&self, grace: Duration) -> bool {
        let link = self.link.lock().unwrap_or_else(|e| e.into_inner()).clone();
        link.is_some_and(|l| l.stop(grace).is_ok())
    }

    /// Publish what the runtime said, again, on this server.
    pub fn republish(&self, server: &Server, ev: &Event) {
        match ev.ev.as_str() {
            names::ENGINE_VERSION => {
                if let Ok(v) = ev.payload::<msg::EngineVersion>() {
                    server.publish_engine_version(v.version);
                }
            }
            names::GAME_PRESENCE => {
                if let Ok(p) = ev.payload::<msg::GamePresence>() {
                    server.publish_game_presence(p);
                }
            }
            names::SESSION_STATE => {
                if let Ok(s) = ev.payload::<msg::SessionState>() {
                    *self.session_state.lock().unwrap_or_else(|e| e.into_inner()) = s;
                }
            }
            names::GAME_JOINED => {
                if let Ok(j) = ev.payload::<msg::GameJoined>() {
                    let s = self.session_state.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    server.publish_game_joined(j, s);
                }
            }
            names::GAME_LEFT => {
                if let Ok(l) = ev.payload::<msg::GameLeft>() {
                    server.publish_game_left(l);
                    // "Quit when you leave a game" is a launcher-level setting
                    // (ADR-071): the session ends the game for any runtime that
                    // reports leaving, instead of each runtime carrying its own
                    // copy. Same gate the Android client uses.
                    if close_on_leave(std::env::var("CORDIAL_CLOSE_ON_LEAVE").ok().as_deref()) {
                        self.stop.store(true, Ordering::SeqCst);
                    }
                }
            }
            _ => {}
        }
    }
}

impl Backend for Relay {
    fn apply(&self, update: &Update) -> Option<String> {
        Some(format!("{} is not supported through a session", update.key()))
    }

    fn current(&self) -> BTreeMap<String, Value> {
        BTreeMap::new()
    }

    fn declared(&self) -> BTreeMap<String, Applies> {
        cordial_protocol::settings::KEYS.iter().map(|k| (k.to_string(), Applies::Unsupported)).collect()
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    fn client(&self) -> ClientIdent {
        let link = self.link.lock().unwrap_or_else(|e| e.into_inner()).clone();
        match link {
            Some(l) => l.established().client.clone(),
            None => ClientIdent { name: "Roblox".into(), version: "unknown".into(), build: "unknown".into() },
        }
    }

    /// The wrapped runtime's id, from the manifest the launcher read, because
    /// the launcher checks the handshake against it (spec section 1). The
    /// version is the session's own: the runtime's is not known before the
    /// link opens, and the launcher trusts the id and not the version.
    fn runtime(&self) -> RuntimeIdent {
        RuntimeIdent { id: self.runtime_id.clone(), version: env!("CARGO_PKG_VERSION").into() }
    }
}

/// The gate `CORDIAL_CLOSE_ON_LEAVE` has always had: "1", "true" or "yes" is on
/// and everything else, including absent, is off.
fn close_on_leave(value: Option<&str>) -> bool {
    matches!(value, Some("1" | "true" | "yes"))
}

#[cfg(test)]
mod close_on_leave_tests {
    use super::close_on_leave;

    #[test]
    fn only_the_three_spellings_turn_it_on() {
        assert!(close_on_leave(Some("1")) && close_on_leave(Some("true")) && close_on_leave(Some("yes")));
        assert!(
            !close_on_leave(None)
                && !close_on_leave(Some("0"))
                && !close_on_leave(Some(""))
                && !close_on_leave(Some("on"))
        );
    }
}
