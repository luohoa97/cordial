//! The facts Cordial observes at the platform boundary, and who may hear them.
//!
//! **Cordial knows what the engine is doing without hooking it**: the linker, libc shim, JNI
//! VM, looper, surface, sockets and input are all its own, so an event here is Cordial
//! reporting what it was asked to do. That is what makes this bus possible under
//! [ADR-001](../../../docs/adr/ADR-001-in-process-hooking.md). The design is
//! [ADR-026](../../../docs/adr/ADR-026-the-core-event-bus.md).
//!
//! ## Events are observations. They are never cancellable
//!
//! A cancellable platform event would be in-process control of the client through a callback: a
//! plugin returning "handled" from a socket event could cut the engine's network, one vetoing a
//! path event could deny it a file. So delivery is one-way with no return value. A plugin that
//! wants an effect asks for one through a capability Cordial performs (ADR-007).
//!
//! Cordial's *own* decisions (whether it shows a toast or opens a URL) are not covered here. If
//! those are ever made vetoable it needs its own name and ADR.
//!
//! ## Delivery is lossy, and the loss is counted
//!
//! A push is a blocking write into a plugin's stdin; a plugin that stops reading fills the pipe
//! (64 KiB on Linux) and then whoever published blocks, which for a platform event is a thread
//! the client is waiting on. So each plugin has a bounded queue and its own writer, and a
//! publish that finds it full **drops the event and counts it**.
//!
//! Requests and their responses do **not** go through here and are not lossy: an answer nobody
//! receives is a plugin hung waiting for it.
//!
//! ## Names are closed, and the prefix cannot be forged
//!
//! Every event is a `&'static str` from the table in this file, never assembled from anything a
//! plugin said. All sit under `cordial/`, which [`crate::events`] reserves as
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

/// The client was asked to start. Published by `bin/load/` once the plugins are
/// running, which is the first moment there is anybody to tell.
pub const CLIENT_LAUNCH: &str = "client.launch";
/// The engine reported itself ready.
///
/// **Declared, and published by nothing.** A plugin holding the capability
/// will never receive it, and `plugins/discord-presence` has a branch on it
/// that cannot be reached. Said here rather than left for somebody to find,
/// because a name in this table reads as a promise: the honest signal is the
/// engine's own `APP_READY` notification or its first present, and neither has
/// a publisher yet. Whoever adds one deletes this paragraph and the note in
/// `Capability::LifecycleRead`'s arm at the same time.
pub const CLIENT_READY: &str = "client.ready";
/// The client stopped, however it stopped. Published by `bin/load/` on the way
/// out, and waited for -- see `plugin_host::flush_core_events`.
pub const CLIENT_SHUTDOWN: &str = "client.shutdown";
/// The engine's version, once it is known. Published by `bin/load/` beside
/// `CLIENT_LAUNCH`.
pub const ENGINE_VERSION: &str = "engine.version";
/// The window Roblox draws into changed size.
///
/// **Declared, and published by nothing**, for the same reason as
/// `CLIENT_READY` and one of its own: the only place that knows is
/// `android::window::dispatch_configure`, which the compositor drives and
/// which runs on every actual size change -- a stream of them through an
/// interactive drag. A publish there is bounded and would not stall it, but
/// nobody has measured what a plugin receiving a drag's worth of these does,
/// so it is left unwired rather than wired on the assumption.
pub const WINDOW_RESIZED: &str = "window.resized";

/// A running experience set its own Rich Presence, through BloxstrapRPC.
///
/// **The game is the author of this, not Cordial.** An experience `print`s a `[BloxstrapRPC]`
/// marker, the engine writes it to its own log, and `cordial_runtime::game_log` and
/// `bloxstrap_rpc` read and parse it. Nothing is injected or hooked.
///
/// Gated on `PresenceSet` rather than `LifecycleRead`: a plugin granted `lifecycle.read` to
/// know the client started must not thereby learn what the player is doing inside an
/// experience.
///
/// The payload is the merged presence so far; BloxstrapRPC is a stream of partial updates and
/// folding them is `bloxstrap_rpc::Presence`'s job.
pub const GAME_PRESENCE: &str = "game.presence";

/// Every core event, with the capability that gates it.
///
/// **A closed table rather than a prefix convention**, for the reason
/// [`crate::protocol::required_capability`] gives about methods: a typo has to
/// fail as unknown rather than fall through to a check that happens to pass.
/// A new event with no entry here is delivered to nobody, which is the safe
/// direction and is asserted by a test.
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
/// **The capability is per event family, not one grant for the whole bus.**
/// That matters more as the table grows: the events worth adding next are the
/// ones Cordial is uniquely placed to see -- which paths the engine opened,
/// which addresses it connected to, what it typed into -- and those are exactly
/// the ones nobody should receive because they were once granted
/// `lifecycle.read` to show a Discord status. A family that needs a new
/// permission gets one.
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

    /// **An event with no entry in the table reaches nobody.**
    ///
    /// The failure this prevents is the quiet one: somebody adds an event,
    /// forgets the table, and it is delivered under whatever check the code
    /// happened to fall through to. `None` here means "no capability admits
    /// this", and `publish` sends it to no one.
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
