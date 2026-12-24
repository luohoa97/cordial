//! Cordial's plugin host.
//!
//! Plugins are separate processes speaking newline-delimited JSON over stdio,
//! with every call gated by a named capability. See
//! [ADR-003](../../../docs/adr/ADR-003-plugin-isolation.md) for why isolation is
//! by process rather than by a restricted in-process API, and
//! [ADR-005](../../../docs/adr/ADR-005-flag-service.md) for why flag writes are
//! split across two capabilities.
//!
//! What a plugin is allowed to do, and anything it remembers, belong to the
//! profile rather than to the machine — see
//! [ADR-013](../../../docs/adr/ADR-013-per-profile-configuration.md).

// The one `unsafe` this crate ever had was `kill(-pid, SIGKILL)` in `host.rs`,
// and it is gone -- `rustix::process::kill_process_group` now does the same
// syscall safely. `forbid` rather than `deny` so a future contributor cannot
// quietly reopen this with a local `#[allow(unsafe_code)]`; reopening it
// takes removing this line, which is a change
// [ADR-036](../../../docs/adr/ADR-036-unsafe-is-a-boundary-not-a-convention.md)
// asks be justified on its own.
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

/// An empty directory under the temp dir for one test. The same test gets the
/// same one on every run, so that nothing piles up in a `/tmp` that is RAM, and
/// another checkout gets its own, so that two testing at once cannot empty each
/// other's.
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
