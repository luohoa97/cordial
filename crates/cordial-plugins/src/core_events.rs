//! The facts Cordial observes at the platform boundary, and who may hear them.
//!
//! **Cordial knows what the engine is doing without hooking it**: the linker, libc shim, JNI VM,
//! looper, surface, sockets and input are its own, which is what makes this bus possible under
//! [ADR-001](../../../docs/adr/ADR-001-in-process-hooking.md). The design is
//! [ADR-026](../../../docs/adr/ADR-026-the-core-event-bus.md).
//!
//! **Events are observations and are never cancellable.** A plugin able to veto a socket or path
//! event would have in-process control of the client, so delivery is one-way; a plugin that wants
//! an effect asks through a capability Cordial performs (ADR-007). Making Cordial's *own*
//! decisions (a toast, opening a URL) vetoable would need its own name and ADR.
//!
//! **Delivery is lossy, and the loss is counted.** A plugin that stops reading fills its stdin
//! pipe (64 KiB) and would then block the publisher, a thread the client waits on. So each has a
//! bounded queue and writer, and a publish that finds it full drops the event and counts it.
//! Requests and responses do not go this way: a lost answer is a hung plugin.
//!
//! **Names are closed.** Every event is a `&'static str` from this file, never built from anything
//! a plugin said, under `cordial/`, which [`crate::events`] reserves as
//! [`CORE_OWNER`](crate::events::CORE_OWNER) and lets no plugin declare under.

use crate::capability::Capability;

/// One thing Cordial observed.
#[derive(Debug, Clone, PartialEq)]
pub struct CoreEvent {
    /// A name from [`ALL`]. Never constructed from plugin input.
    pub name: &'static str,
    pub payload: serde_json::Value,
}

impl CoreEvent {
    pub fn new(name: &'static str, payload: serde_json::Value) -> Self {
        CoreEvent { name, payload }
    }

    /// The wire name, always namespaced.
    pub fn wire_name(&self) -> String {
        format!("{}/{}", crate::events::CORE_OWNER, self.name)
    }
}

/// The client was asked to start. Published by `bin/cordial-run/` once the plugins are
/// running, which is the first moment there is anybody to tell.
pub const CLIENT_LAUNCH: &str = "client.launch";
/// The engine reported itself ready.
///
/// **Declared, and published by nothing:** `cordial-session` would forward a `lifecycle.ready`,
/// but nothing sends one, so the `discord-presence` branch on this is unreachable. Whoever adds a
/// publisher deletes this and the note in `Capability::LifecycleRead`'s arm.
pub const CLIENT_READY: &str = "client.ready";
/// The client stopped, however it stopped. Published by `bin/cordial-run/` on the way
/// out, and waited for -- see `plugin_host::flush_core_events`.
pub const CLIENT_SHUTDOWN: &str = "client.shutdown";
/// The engine's version, once it is known. Published by `bin/cordial-run/` beside
/// `CLIENT_LAUNCH`.
pub const ENGINE_VERSION: &str = "engine.version";
/// The window Roblox draws into changed size.
///
/// **Declared, and published by nothing.** Only `android::x11::events::dispatch_configure` knows, and
/// it fires in a stream during an interactive drag; what a plugin receiving that does is
/// unmeasured, so it is left unwired.
pub const WINDOW_RESIZED: &str = "window.resized";

/// A running experience set its own Rich Presence, through BloxstrapRPC.
///
/// **The game is the author, not Cordial:** it `print`s a `[BloxstrapRPC]` marker into the
/// engine's log, which `cordial_runtime::game_log` and `bloxstrap_rpc` read. Nothing is injected.
///
/// Gated on `PresenceSet`, not `LifecycleRead`: knowing the client started must not tell a plugin
/// what the player does inside an experience. The payload is the merged presence so far.
pub const GAME_PRESENCE: &str = "game.presence";

/// Every core event, with the capability that gates it. A closed table, not a prefix convention
/// (as [`crate::protocol::required_capability`]): an event with no entry is delivered to nobody.
pub const ALL: &[(&str, Capability)] = &[
    (CLIENT_LAUNCH, Capability::LifecycleRead),
    (CLIENT_READY, Capability::LifecycleRead),
    (CLIENT_SHUTDOWN, Capability::LifecycleRead),
    (ENGINE_VERSION, Capability::LifecycleRead),
    (WINDOW_RESIZED, Capability::LifecycleRead),
    (GAME_PRESENCE, Capability::PresenceSet),
];

/// Which capability a plugin needs to hear `name`, or `None` if unknown.
///
/// **Per event family, not one grant for the whole bus.** Likely additions (paths opened,
/// addresses connected to, text typed) must not reach a plugin granted `lifecycle.read` for a
/// Discord status.
pub fn capability_for(name: &str) -> Option<Capability> {
    ALL.iter().find(|(n, _)| *n == name).map(|(_, c)| *c)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_event_is_namespaced_under_the_reserved_owner() {
        for (name, _) in ALL {
            let e = CoreEvent::new(name, serde_json::Value::Null);
            assert!(e.wire_name().starts_with("cordial/"), "{}", e.wire_name());
        }
    }

    /// An event missing from the table must reach nobody, not fall under whatever check the code
    /// happens to reach.
    #[test]
    fn an_event_that_is_not_in_the_table_is_gated_by_nothing_and_so_goes_nowhere() {
        assert_eq!(capability_for("client.launch"), Some(Capability::LifecycleRead));
        assert_eq!(capability_for("network.connected"), None);
        assert_eq!(capability_for(""), None);
    }

    #[test]
    fn the_table_has_no_duplicate_names() {
        let mut names: Vec<&str> = ALL.iter().map(|(n, _)| *n).collect();
        names.sort_unstable();
        let before = names.len();
        names.dedup();
        assert_eq!(names.len(), before, "two entries share a name");
    }
}
