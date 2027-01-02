//! The plugin host's environment for a session: no engine, so no asset
//! overlay and no engine flag layers.

use crate::events::Tracker;
use cordial_plugin_host::{FlagEntry, HostEnv};
use cordial_plugins::{mac_stage, manifest};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

/// How large one plugin's own `flags.json` may grow. The same cap
/// `cordial-runtime`'s `flags.rs` applies, for the same reason: a plugin that
/// keeps appending must not fill its directory unnoticed.
const MAX_PLUGIN_FLAGS_BYTES: usize = 256 * 1024;

pub struct SessionEnv {
    profile: PathBuf,
    plugin_root: PathBuf,
    tracker: Arc<Tracker>,
}

impl SessionEnv {
    pub fn new(profile: PathBuf, plugin_root: PathBuf, tracker: Arc<Tracker>) -> Self {
        SessionEnv { profile, plugin_root, tracker }
    }
}

impl HostEnv for SessionEnv {
    fn profile(&self) -> PathBuf {
        self.profile.clone()
    }

    fn plugin_dirs(&self) -> [PathBuf; 2] {
        [manifest::system_plugin_root(), self.plugin_root.clone()]
    }

    /// The plugin layers then the user's file, later winning. Unlike
    /// `cordial-runtime`, no built-in or performance layers: they are tuned for
    /// the Android engine and unmeasured on macOS.
    fn resolved_flags(&self) -> Vec<FlagEntry> {
        mac_stage::resolve_flags(&self.profile, &self.plugin_dirs())
            .into_iter()
            .map(|r| FlagEntry { key: r.key, value: r.value, source: r.source })
            .collect()
    }

    fn write_plugin_flags(&self, id: &str, values: &BTreeMap<String, String>) -> Result<bool, String> {
        if !manifest::is_valid_id(id) {
            return Err(format!("{id:?} is not a usable plugin id"));
        }
        let text = serde_json::to_string_pretty(values).map_err(|e| e.to_string())?;
        if text.len() > MAX_PLUGIN_FLAGS_BYTES {
            return Err(format!("{} bytes of flags is more than the {MAX_PLUGIN_FLAGS_BYTES} byte limit", text.len()));
        }
        let dir = self.plugin_root.join(id);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join("flags.json");
        if std::fs::read_to_string(&path).is_ok_and(|old| old == text) {
            return Ok(false);
        }
        let tmp = path.with_extension("json.new");
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(true)
    }

    fn session_state(&self) -> cordial_plugins::state::SessionState {
        self.tracker.state()
    }

    /// Refused: `cordial-rosemary` offers no `assets.overlay.set`, and only the
    /// user's own overlay folder is staged, before launch (`mac_stage`).
    fn register_overlay(&self, _id: &str, _dir: PathBuf) -> Result<(), String> {
        Err("the macOS client cannot replace assets from a plugin, so nothing was registered".to_string())
    }
    fn unregister_overlay(&self, _id: &str) {}

    /// Nothing mirrors: the launcher's own channel to the runtime is the
    /// protocol this session consumes, so there is no second one to feed.
    fn mirror_core_event(&self, _name: &str, _payload: &serde_json::Value) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_asset_overlay_is_refused_rather_than_accepted_and_dropped() {
        let env = SessionEnv::new(PathBuf::new(), PathBuf::new(), Arc::new(Tracker::default()));
        let why = env.register_overlay("themer", PathBuf::from("overlay")).expect_err("nothing would serve it");
        assert!(why.contains("nothing was registered"), "{why}");
    }
}
