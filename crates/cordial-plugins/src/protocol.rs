//! The wire protocol between Cordial and a plugin.
//!
//! Newline-delimited JSON over stdin and stdout: debuggable by eye, usable from any language, and
//! no shared memory, which would be the first step back to the memory access ADR-003 rules out.
//!
//! Every method maps to a capability, which the broker checks before dispatch.

use crate::capability::Capability;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Request {
    /// Correlates the response. Plugins may have several calls in flight.
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum Response {
    Ok {
        id: u64,
        result: serde_json::Value,
    },
    /// The call was refused. `denied` is distinct from `error` on purpose: a
    /// plugin author needs to tell "I was not allowed" from "it went wrong",
    /// and collapsing them produces bug reports about the wrong thing.
    Denied {
        id: u64,
        capability: String,
    },
    Error {
        id: u64,
        message: String,
    },
}

impl Response {
    pub fn id(&self) -> u64 {
        match self {
            Response::Ok { id, .. } | Response::Denied { id, .. } | Response::Error { id, .. } => *id,
        }
    }
}

/// A message the host sends unasked, such as a lifecycle or published event. A `Response` carries
/// `status` and a request `id`; a `Push` carries neither, which is how a plugin tells them apart.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Push {
    pub event: String,
    pub payload: serde_json::Value,
}

/// Which capability a method requires, or `None` if unknown. A closed mapping, not a "flags.*"
/// convention: a typo must fail as unknown, not fall through to a check that passes.
pub fn required_capability(method: &str) -> Option<Capability> {
    Some(match method {
        "flags.list" => Capability::FlagsRead,
        "flags.get" => Capability::FlagsRead,
        "flags.set" => Capability::FlagsWrite,
        "flags.setDynamic" => Capability::FlagsWriteDynamic,
        "log.write" => Capability::Log,
        "lifecycle.subscribe" => Capability::LifecycleRead,
        // A snapshot, so a plugin that starts mid-session is not blind until
        // the next event. See `state::SessionState`.
        "state.get" => Capability::StateRead,
        "presence.set" => Capability::PresenceSet,
        "presence.clear" => Capability::PresenceSet,
        "notify.send" => Capability::NotifySend,
        "url.open" => Capability::UrlOpen,
        "assets.override" => Capability::AssetsOverride,
        "settings.get" => Capability::SettingsRead,
        // Under `SettingsRead`: the answers are the plugin's own, and a separately deniable
        // permission would leave it asking questions it cannot hear. There is deliberately no
        // `preferences.set`; Cordial is the only writer (ADR-020).
        "preferences.get" => Capability::SettingsRead,
        "settings.set" => Capability::SettingsWrite,
        "events.declare" => Capability::EventsDeclare,
        "events.publish" => Capability::EventsPublish,
        "events.subscribe" => Capability::EventsSubscribe,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_round_trips() {
        let r = Request { id: 7, method: "flags.get".into(), params: serde_json::json!({"k": "v"}) };
        let line = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), r);
    }

    #[test]
    fn params_may_be_omitted() {
        let r: Request = serde_json::from_str(r#"{"id":1,"method":"flags.list"}"#).unwrap();
        assert_eq!(r.params, serde_json::Value::Null);
    }

    #[test]
    fn denied_is_not_an_error() {
        let d = Response::Denied { id: 3, capability: "flags.write".into() };
        let line = serde_json::to_string(&d).unwrap();
        assert!(line.contains(r#""status":"denied""#));
        assert_eq!(serde_json::from_str::<Response>(&line).unwrap(), d);
    }

    #[test]
    fn presence_is_one_capability_covering_set_and_clear() {
        // Clearing presence is not a lesser power than setting it — both say
        // something about what the user is doing — so they share a capability
        // rather than inviting a plugin to ask for two.
        assert_eq!(required_capability("presence.set"), Some(Capability::PresenceSet));
        assert_eq!(required_capability("presence.clear"), Some(Capability::PresenceSet));
    }

    #[test]
    fn each_brokered_effect_is_its_own_capability() {
        // Brokered over similar host resources, which is why they must not share a capability.
        assert_eq!(required_capability("notify.send"), Some(Capability::NotifySend));
        assert_eq!(required_capability("url.open"), Some(Capability::UrlOpen));
        assert_ne!(required_capability("notify.send"), required_capability("url.open"));
        assert_ne!(required_capability("notify.send"), required_capability("presence.set"));
    }

    #[test]
    fn registering_an_asset_overlay_needs_its_own_capability() {
        // An unrelated grant must not let a plugin shadow Roblox's files.
        assert_eq!(required_capability("assets.override"), Some(Capability::AssetsOverride));
    }

    #[test]
    fn reading_a_plugins_own_settings_is_a_different_capability_from_rewriting_them() {
        // The read/write split has to hold at the method mapping too, or `settings.read` could
        // discard configuration.
        assert_eq!(required_capability("settings.get"), Some(Capability::SettingsRead));
        assert_eq!(required_capability("settings.set"), Some(Capability::SettingsWrite));
        assert_ne!(required_capability("settings.get"), required_capability("settings.set"));
    }

    #[test]
    fn an_unknown_method_maps_to_no_capability() {
        assert!(required_capability("flags.delete_everything").is_none());
        assert!(required_capability("flags").is_none());
    }

    #[test]
    fn setting_a_live_flag_needs_its_own_capability() {
        assert_eq!(required_capability("flags.set"), Some(Capability::FlagsWrite));
        assert_eq!(required_capability("flags.setDynamic"), Some(Capability::FlagsWriteDynamic));
    }

    #[test]
    fn declaring_publishing_and_subscribing_are_three_separate_capabilities() {
        // ADR-006 is explicit that these three must not collapse into one: a
        // plugin that can only subscribe must not thereby be able to publish,
        // and a plugin that can publish must have declared first.
        assert_eq!(required_capability("events.declare"), Some(Capability::EventsDeclare));
        assert_eq!(required_capability("events.publish"), Some(Capability::EventsPublish));
        assert_eq!(required_capability("events.subscribe"), Some(Capability::EventsSubscribe));
        assert_ne!(required_capability("events.declare"), required_capability("events.publish"));
        assert_ne!(required_capability("events.publish"), required_capability("events.subscribe"));
    }

    #[test]
    fn a_push_is_shaped_differently_from_a_response_on_the_wire() {
        // A plugin's dispatcher tells a push from a reply by shape alone —
        // no `status`, no `id` — so this must never accidentally grow either
        // field and become ambiguous with a `Response`.
        let push = Push { event: "flag-manager/profile-changed".into(), payload: serde_json::json!({"slot": 2}) };
        let line = serde_json::to_string(&push).unwrap();
        assert!(!line.contains(r#""status""#), "{line}");
        assert!(!line.contains(r#""id""#), "{line}");
        assert_eq!(serde_json::from_str::<Push>(&line).unwrap(), push);
    }
}
