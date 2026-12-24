//! Runtime events in, plugin core events out (ADR-026, `cordial.runtime/1`).
//!
//! The Android runtime publishes core events itself from the engine's log, and
//! mirrors some of them to the launcher. Here the direction is reversed: the
//! runtime speaks the protocol and the session turns what it hears into the
//! events plugins subscribe to. The payload shapes are the ones
//! `cordial-runtime`'s `game_log` publishes, so a plugin written against
//! Android reads Rosemary's the same way.

use cordial_plugins::core_events as core;
use cordial_plugins::state::SessionState;
use cordial_protocol::msg::{self, names};
use cordial_protocol::Event;
use serde_json::{json, Value};
use std::sync::Mutex;

/// What the session has learned about the running game, folded from events.
/// It answers `state.get` for plugins and fills `place_id` and `job_id` into a
/// presence, which the wire's presence does not carry.
#[derive(Default)]
pub struct Tracker {
    state: Mutex<SessionState>,
}

impl Tracker {
    pub fn state(&self) -> SessionState {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    fn with<R>(&self, f: impl FnOnce(&mut SessionState) -> R) -> R {
        f(&mut self.state.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

/// The core event a runtime event becomes, if any, updating `tracker` on the
/// way. `None` for an event with no plugin counterpart and for one that does
/// not validate.
pub fn core_event_for(tracker: &Tracker, ev: &Event) -> Option<(&'static str, Value)> {
    match ev.ev.as_str() {
        names::ENGINE_VERSION => {
            let v = ev.payload::<msg::EngineVersion>().ok()?;
            Some((core::ENGINE_VERSION, json!({ "version": v.version })))
        }
        names::LIFECYCLE_READY => Some((core::CLIENT_READY, Value::Null)),
        names::GAME_JOINED => {
            let j = ev.payload::<msg::GameJoined>().ok()?;
            tracker.with(|s| {
                s.place_id = Some(j.place_id);
                s.universe_id = j.universe_id;
                s.job_id = j.job_id.clone();
                s.joined_at = Some(j.at / 1000);
            });
            // The join itself is not a core event; the presence that follows
            // it is, and carries these ids.
            None
        }
        names::GAME_LEFT => {
            tracker.with(|s| s.left());
            None
        }
        names::SESSION_STATE => {
            let st = ev.payload::<msg::SessionState>().ok()?;
            tracker.with(|s| s.user_id = st.user_id);
            None
        }
        names::GAME_PRESENCE => {
            let p = ev.payload::<msg::GamePresence>().ok()?;
            let mut map = serde_json::Map::new();
            let mut put = |k: &str, v: Option<Value>| {
                if let Some(v) = v {
                    map.insert(k.into(), v);
                }
            };
            put("details", p.details.map(Value::from));
            put("state", p.state.map(Value::from));
            put("start", p.start.map(Value::from));
            put("end", p.end.map(Value::from));
            put("large_image_key", p.large_image_key.map(Value::from));
            put("large_text", p.large_text.map(Value::from));
            put("small_image_key", p.small_image_key.map(Value::from));
            put("small_text", p.small_text.map(Value::from));
            let s = tracker.state();
            if let Some(place) = s.place_id {
                map.insert("place_id".into(), json!(place));
                if let Some(job) = s.job_id {
                    map.insert("job_id".into(), json!(job));
                }
            }
            Some((core::GAME_PRESENCE, Value::Object(map)))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ev(name: &str, p: Value) -> Event {
        Event::new(name, 1, p)
    }

    #[test]
    fn an_engine_version_becomes_the_core_event_with_the_same_payload_shape() {
        let t = Tracker::default();
        let out = core_event_for(&t, &ev(names::ENGINE_VERSION, json!({ "version": "0.700.1" })));
        assert_eq!(out, Some((core::ENGINE_VERSION, json!({ "version": "0.700.1" }))));
    }

    #[test]
    fn a_presence_carries_the_place_and_job_from_the_join_before_it() {
        let t = Tracker::default();
        let joined = ev(names::GAME_JOINED, json!({ "place_id": 42, "job_id": "abc", "at": 5000 }));
        assert_eq!(core_event_for(&t, &joined), None);
        assert_eq!(t.state().place_id, Some(42));
        assert_eq!(t.state().joined_at, Some(5), "milliseconds on the wire, seconds in the state");

        let (name, payload) = core_event_for(&t, &ev(names::GAME_PRESENCE, json!({ "details": "Obby" }))).unwrap();
        assert_eq!(name, core::GAME_PRESENCE);
        assert_eq!(payload["details"], "Obby");
        assert_eq!(payload["place_id"], 42);
        assert_eq!(payload["job_id"], "abc");
    }

    #[test]
    fn leaving_forgets_the_game() {
        let t = Tracker::default();
        core_event_for(&t, &ev(names::GAME_JOINED, json!({ "place_id": 1, "at": 1000 })));
        core_event_for(&t, &ev(names::GAME_LEFT, json!({ "at": 2000 })));
        assert_eq!(t.state().place_id, None);
    }

    #[test]
    fn an_event_that_does_not_validate_reaches_nobody() {
        let t = Tracker::default();
        assert_eq!(core_event_for(&t, &ev(names::ENGINE_VERSION, json!({ "version": 3 }))), None);
    }

    #[test]
    fn events_with_no_plugin_counterpart_are_ignored() {
        let t = Tracker::default();
        assert_eq!(core_event_for(&t, &ev(names::HEALTH, json!({ "state": "stalled" }))), None);
    }
}
