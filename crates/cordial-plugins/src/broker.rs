//! The capability broker: the only thing that decides whether a call proceeds.
//!
//! Grants are per plugin and set from outside: **a plugin cannot request a capability at
//! runtime or widen its own grant**, or the grant would be advisory. The host may call
//! [`Broker::grant`] again to replace them (the serving loop does, when the grants file
//! changes); what is guaranteed is that a grant was never put there by the plugin asking.
//!
//! A refusal is recorded by the host, in [`crate::denials`], so a plugin lacking a capability can
//! be told apart from a broken one.

use crate::capability::Capability;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Default)]
pub struct Broker {
    grants: BTreeMap<String, BTreeSet<Capability>>,
}

impl Broker {
    pub fn new() -> Self {
        Self::default()
    }

    /// Grant a set of capabilities to a plugin, replacing any previous grant.
    pub fn grant(&mut self, plugin: &str, caps: impl IntoIterator<Item = Capability>) {
        self.grants.insert(plugin.to_string(), caps.into_iter().collect());
    }

    /// Whether a call may proceed.
    pub fn allows(&self, plugin: &str, cap: Capability) -> bool {
        self.grants.get(plugin).is_some_and(|g| g.contains(&cap))
    }

    /// The whole grant, for presenting it rather than acting on it.
    pub fn granted(&self, plugin: &str) -> BTreeSet<Capability> {
        self.grants.get(plugin).cloned().unwrap_or_default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_granted_capability_is_allowed() {
        let mut b = Broker::new();
        b.grant("themer", [Capability::Log]);
        assert!(b.allows("themer", Capability::Log));
    }

    #[test]
    fn an_ungranted_capability_is_refused() {
        let mut b = Broker::new();
        b.grant("themer", [Capability::Log]);
        assert!(!b.allows("themer", Capability::FlagsWrite));
    }

    #[test]
    fn an_unknown_plugin_has_nothing() {
        let mut b = Broker::new();
        assert!(!b.allows("nobody", Capability::Log));
        assert!(b.granted("nobody").is_empty());
    }

    #[test]
    fn granting_replaces_rather_than_accumulates() {
        // A plugin must not be able to widen its grant by being granted twice —
        // the second grant is the whole grant.
        let mut b = Broker::new();
        b.grant("p", [Capability::Log, Capability::FlagsWrite]);
        b.grant("p", [Capability::Log]);
        assert!(b.allows("p", Capability::Log));
        assert!(!b.allows("p", Capability::FlagsWrite));
    }

    #[test]
    fn writing_a_static_flag_is_a_different_capability_from_writing_a_live_one() {
        // ADR-005: the static families cannot be changed while running, so a
        // grant to change flags at launch must not imply a grant to change one
        // live, or the runtime API would accept calls it cannot honour.
        let mut b = Broker::new();
        b.grant("tuner", [Capability::FlagsWrite]);
        assert!(b.allows("tuner", Capability::FlagsWrite));
        assert!(!b.allows("tuner", Capability::FlagsWriteDynamic));
    }
}
