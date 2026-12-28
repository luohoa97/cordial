//! Session secret storage shared with the launcher.
//!
//! Backend implementation lives in `cordial-host-core`, which both entry points
//! depend on.

use std::sync::OnceLock;

pub use cordial_host_core::secrets::{
    engine_value, erase, load, remove_engine_values, save, set_engine_value, snapshot, usable, where_kept, Kind,
    SnapshotRequest, Store, LOCAL_STORAGE_FILE,
};

/// Decide once, say so once.
pub fn active() -> Store {
    static ACTIVE: OnceLock<Store> = OnceLock::new();
    *ACTIVE.get_or_init(|| cordial_host_core::secrets::configured(&crate::profile::active().join("cookies")))
}
