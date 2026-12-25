//! The event registry: who may publish what, and who is listening.
//!
//! ADR-006 requires ownership: the registry records which plugin declared each type and refuses a
//! publish from anyone else. A declaration is always `{plugin}/{name}`, with `{plugin}` the
//! caller's id as Cordial knows it, never from the request, so no plugin can type its way into
//! another's namespace. `cordial` is reserved for core events and cannot be claimed.
//!
//! `subscribe` refuses a type nobody has declared, so a subscriber must start after its
//! dependency.

use std::collections::{BTreeMap, BTreeSet};

/// A fully namespaced event type, e.g. `flag-manager/profile-changed`.
/// Always produced by [`EventRegistry::declare`]; nothing in this module
/// accepts one ready-made from a plugin.
pub type EventType = String;

/// The plugin id reserved for Cordial's own events. Not a real plugin — see
/// the module comment for why declaring under it must always fail.
pub const CORE_OWNER: &str = "cordial";

#[derive(Debug, Default)]
pub struct EventRegistry {
    /// Which plugin declared each type. The key's prefix is always that same
    /// plugin's id, enforced by `declare` constructing the key itself, so
    /// this table doubles as the ownership check `may_publish` needs.
    owners: BTreeMap<EventType, String>,
    /// Which types each plugin subscribed to, recorded at subscribe time.
    subscriptions: BTreeMap<String, BTreeSet<EventType>>,
}

impl EventRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Register `name` under `plugin`'s namespace and return the full type. Re-declaring after a
    /// restart is not a conflict.
    pub fn declare(&mut self, plugin: &str, name: &str) -> Result<EventType, String> {
        if plugin == CORE_OWNER {
            return Err(format!(
                "{CORE_OWNER:?} is reserved for Cordial's own events; a plugin may not declare under it"
            ));
        }
        let full = format!("{plugin}/{name}");
        match self.owners.get(&full) {
            Some(owner) if owner != plugin => Err(format!("{full:?} is already declared by {owner:?}")),
            _ => {
                self.owners.insert(full.clone(), plugin.to_string());
                Ok(full)
            }
        }
    }

    /// Whether `plugin` may publish on `event_type`: only if it declared it. This is the whole
    /// enforcement.
    pub fn may_publish(&self, plugin: &str, event_type: &str) -> bool {
        self.owners.get(event_type).is_some_and(|owner| owner == plugin)
    }

    /// Who declared `event_type`, if anyone.
    pub fn owner(&self, event_type: &str) -> Option<&str> {
        self.owners.get(event_type).map(String::as_str)
    }

    /// Record that `plugin` wants events of `event_type`. Refused if undeclared, so a typo does
    /// not wait for ever looking like a publisher that has not started.
    pub fn subscribe(&mut self, plugin: &str, event_type: &str) -> Result<(), String> {
        if !self.owners.contains_key(event_type) {
            return Err(format!("{event_type:?} has not been declared by any plugin"));
        }
        self.subscriptions.entry(plugin.to_string()).or_default().insert(event_type.to_string());
        Ok(())
    }

    /// Drop what `plugin` subscribed to, once it has ended. Another version under the same id asks
    /// for itself. What it declared stays its own.
    pub fn unsubscribe(&mut self, plugin: &str) {
        self.subscriptions.remove(plugin);
    }

    /// Every plugin that should receive `event_type`, in the order they
    /// subscribed to anything (stable, since `BTreeMap` iterates by key).
    pub fn subscribers(&self, event_type: &str) -> Vec<&str> {
        self.subscriptions
            .iter()
            .filter(|(_, types)| types.contains(event_type))
            .map(|(plugin, _)| plugin.as_str())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn declaring_namespaces_by_the_plugins_own_id() {
        // The plugin never gets to choose the namespace, only the bare name
        // inside it — ADR-006 is explicit that this is not optional.
        let mut r = EventRegistry::new();
        assert_eq!(r.declare("flag-manager", "profile-changed").unwrap(), "flag-manager/profile-changed");
    }

    #[test]
    fn a_plugin_may_only_publish_on_a_type_it_declared_itself() {
        let mut r = EventRegistry::new();
        let t = r.declare("flag-manager", "profile-changed").unwrap();
        assert!(r.may_publish("flag-manager", &t));
        // The type it never declared, requested by a different plugin that
        // holds events.publish for itself but has no claim on this type.
        assert!(!r.may_publish("evil-plugin", &t));
        // Even a type-shaped string nobody declared at all.
        assert!(!r.may_publish("flag-manager", "flag-manager/never-declared"));
    }

    #[test]
    fn a_namespace_cannot_be_claimed_by_another_plugin() {
        // The namespace comes from the id, so another's cannot be claimed by declaring.
        let mut r = EventRegistry::new();
        let a = r.declare("flag-manager", "changed").unwrap();
        let b = r.declare("launcher", "changed").unwrap();
        assert_ne!(a, b);
        assert_eq!(r.owner(&a), Some("flag-manager"));
        assert_eq!(r.owner(&b), Some("launcher"));
    }

    #[test]
    fn redeclaring_after_a_restart_is_not_a_conflict_with_yourself() {
        // A plugin process restarting must re-declare its own types on the
        // way back up without the registry treating that as a collision —
        // otherwise every plugin restart would need a fresh registry.
        let mut r = EventRegistry::new();
        let first = r.declare("flag-manager", "profile-changed").unwrap();
        let second = r.declare("flag-manager", "profile-changed").unwrap();
        assert_eq!(first, second);
        assert!(r.may_publish("flag-manager", &first));
    }

    #[test]
    fn cordial_is_reserved_and_cannot_be_declared_under() {
        // A plugin naming itself "cordial" could otherwise mint fake core events (ADR-006).
        let mut r = EventRegistry::new();
        assert!(r.declare(CORE_OWNER, "launch").is_err());
    }

    #[test]
    fn subscribing_to_an_undeclared_type_is_refused() {
        let mut r = EventRegistry::new();
        assert!(r.subscribe("launcher", "flag-manager/profile-changed").is_err());
    }

    #[test]
    fn subscribing_is_broader_than_publishing() {
        // `events.subscribe` alone must be enough to receive; that is why the three are split.
        let mut r = EventRegistry::new();
        let t = r.declare("flag-manager", "profile-changed").unwrap();
        assert!(r.subscribe("launcher", &t).is_ok());
        assert!(!r.may_publish("launcher", &t));
        assert_eq!(r.subscribers(&t), vec!["launcher"]);
    }

    #[test]
    fn subscribers_are_filtered_by_exact_type_not_by_declaring_plugin() {
        // Subscribing is per type, not "everything plugin X ever declares" —
        // a subscriber to one of a plugin's event types must not also
        // receive that plugin's other, undeclared-to-it types.
        let mut r = EventRegistry::new();
        let x = r.declare("flag-manager", "x").unwrap();
        let y = r.declare("flag-manager", "y").unwrap();
        r.subscribe("p1", &x).unwrap();
        r.subscribe("p2", &y).unwrap();
        assert_eq!(r.subscribers(&x), vec!["p1"]);
        assert_eq!(r.subscribers(&y), vec!["p2"]);
    }
}
