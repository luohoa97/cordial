//! Cordial's plugin host.
//!
//! Plugins are separate processes speaking newline-delimited JSON over stdio, with every call
//! gated by a named capability
//! ([ADR-003](../../../docs/adr/ADR-003-plugin-isolation.md)); flag writes are split across two
//! ([ADR-005](../../../docs/adr/ADR-005-flag-service.md)). Grants and what a plugin remembers
//! belong to the profile, not the machine
//! ([ADR-013](../../../docs/adr/ADR-013-per-profile-configuration.md)).

// `forbid` rather than `deny`, so no local `#[allow(unsafe_code)]` can reopen it. Removing this
// line needs its own justification
// ([ADR-036](../../../docs/adr/ADR-036-unsafe-is-a-boundary-not-a-convention.md)).
#![forbid(unsafe_code)]

pub mod broker;
pub mod capability;
pub mod consent;
pub mod core_events;
pub mod denials;
pub mod enablement;
pub mod events;
pub mod flag_document;
pub mod grants;
pub mod health;
pub mod host;
pub mod mac_stage;
pub mod manifest;
pub mod marketplace;
pub mod notify;
pub mod plugin_data;
pub mod preferences;
pub mod presence;
pub mod protocol;
pub mod reconcile;
pub mod registry;
pub mod resolve;
pub mod sandbox;
pub mod settings;
pub mod sign;
pub mod source;
pub mod state;
pub mod unpack;
pub mod urlopen;

/// An empty directory under the temp dir for one test. Stable per test, so nothing piles up in a
/// RAM `/tmp`, and distinct per checkout, so two test runs cannot empty each other's.
#[cfg(test)]
pub(crate) fn scratch(tag: &str) -> std::path::PathBuf {
    use std::hash::{Hash, Hasher};
    let mut checkout = std::collections::hash_map::DefaultHasher::new();
    env!("CARGO_MANIFEST_DIR").hash(&mut checkout);
    let test = std::thread::current().name().unwrap_or("main").replace("::", ".");
    let dir = std::env::temp_dir().join(format!("cordial-plugins-tests-{:x}", checkout.finish())).join(test).join(tag);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
