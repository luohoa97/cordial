//! Running plugins alongside the Android client: this runtime's `HostEnv` for
//! `cordial-plugin-host` (ADR-070). The functions install it on first call.

use cordial_plugin_host as host;
use cordial_plugin_host::{FlagEntry, HostEnv};
use cordial_plugins::host::Delivered;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Once;

pub use host::Undelivered;

struct AndroidEnv;

impl HostEnv for AndroidEnv {
    fn profile(&self) -> PathBuf {
        crate::profile::active()
    }

    fn plugin_dirs(&self) -> [PathBuf; 2] {
        crate::flags::plugin_dirs()
    }

    fn resolved_flags(&self) -> Vec<FlagEntry> {
        crate::flags::resolve(crate::flags::collect())
            .into_iter()
            .map(|(key, r)| FlagEntry { key, value: r.value, source: r.source.describe() })
            .collect()
    }

    fn write_plugin_flags(&self, id: &str, values: &BTreeMap<String, String>) -> Result<bool, String> {
        crate::flags::write_plugin_layer(id, values)
    }

    fn session_state(&self) -> cordial_plugins::state::SessionState {
        crate::game_log::session_state()
    }

    fn register_overlay(&self, id: &str, dir: PathBuf) -> Result<(), String> {
        crate::android::asset::register_plugin_root(id, dir);
        Ok(())
    }

    fn unregister_overlay(&self, id: &str) {
        crate::android::asset::unregister_plugin_root(id);
    }

    fn mirror_core_event(&self, name: &str, payload: &serde_json::Value) {
        crate::control::mirror_core_event(name, payload);
    }
}

fn ready() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        host::install(Box::new(AndroidEnv));
    });
}

/// Start every approved plugin. Returns how many are running.
pub fn start_all() -> usize {
    ready();
    host::start_all()
}

/// Register every enabled plugin's overlay before the engine opens an asset.
pub fn register_static_overlays() -> usize {
    ready();
    host::register_static_overlays()
}

/// Reconcile running plugins against what is installed and approved.
pub fn start_reconciler() {
    ready();
    host::start_reconciler()
}

/// Publish a core event to every plugin holding its capability, and to the
/// launcher over `cordial.runtime/1`.
pub fn publish_core(name: &'static str, payload: serde_json::Value) -> Delivered {
    ready();
    host::publish_core(name, payload)
}

/// Wait, bounded, for queued core events to reach their plugins.
pub fn flush_core_events(limit: std::time::Duration) -> Vec<String> {
    ready();
    host::flush_core_events(limit)
}

/// Events a plugin never received.
pub fn undelivered_core_events() -> Vec<Undelivered> {
    ready();
    host::undelivered_core_events()
}

/// Where plugins are installed, exposed so the loader can report it.
pub fn root() -> PathBuf {
    host::root()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An overlay registered through the environment must be consulted ahead of
    /// the APK, and unregistering must stop it.
    #[test]
    fn the_android_environment_registers_and_clears_asset_overlays() {
        let dir = std::env::temp_dir().join("cordial-plugin-host-android-env-overlay");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("textures")).unwrap();
        std::fs::write(dir.join("textures/wood.png"), b"fake texture bytes").unwrap();

        AndroidEnv.register_overlay("themer", dir.clone()).unwrap();
        assert_eq!(crate::android::asset::explain("textures/wood.png"), Some("plugin:themer".to_string()));

        AndroidEnv.unregister_overlay("themer");
        assert_eq!(crate::android::asset::explain("textures/wood.png"), None);
    }
}
