//! The plugin host's environment for a session: no engine, so no asset
//! overlay and no engine flag layers.

use crate::events::Tracker;
use cordial_plugin_host::{FlagEntry, HostEnv};
use cordial_plugins::{enablement, flag_document, manifest};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

/// How large one plugin's own `flags.json` may grow. The same cap
/// `cordial-runtime`'s `flags.rs` applies, for the same reason: a plugin that
/// keeps appending must not fill its directory unnoticed.
const MAX_PLUGIN_FLAGS_BYTES: usize = 256 * 1024;

pub struct SessionEnv {
    profile: PathBuf,
    tracker: Arc<Tracker>,
}

impl SessionEnv {
    pub fn new(profile: PathBuf, tracker: Arc<Tracker>) -> Self {
        SessionEnv { profile, tracker }
    }
}

impl HostEnv for SessionEnv {
    fn profile(&self) -> PathBuf {
        self.profile.clone()
    }

    fn plugin_dirs(&self) -> Vec<PathBuf> {
        vec![manifest::system_plugin_root(), manifest::plugin_root()]
    }

    /// The plugin layers and the user's own file, in that order, later winning.
    ///
    /// **Not the Android runtime's answer.** `cordial-runtime` also folds in
    /// its built-in and performance layers, which are tuned for the Android
    /// engine's flag set; there is no measurement that they mean anything to
    /// the macOS client, so they are not carried over. What a flag here
    /// reports is what a plugin or the user wrote, nothing about what the
    /// engine does with it.
    fn resolved_flags(&self) -> Vec<FlagEntry> {
        let mut out: BTreeMap<String, FlagEntry> = BTreeMap::new();
        let mut seen = std::collections::BTreeSet::new();
        let mut layers: Vec<(String, PathBuf)> = Vec::new();
        for root in self.plugin_dirs() {
            for plugin in manifest::discover(&root) {
                let id = plugin.manifest.id.clone();
                // System first, and a user plugin may not shadow it
                // (`flags.rs`'s rule, restated here because it is the same
                // impersonation argument).
                if !seen.insert(id.clone()) || !enablement::is_enabled(&self.profile, &id) {
                    continue;
                }
                layers.push((format!("plugin:{id}"), plugin.dir.join("flags.json")));
            }
        }
        layers.push(("user".into(), flag_document::path_in(&self.profile)));
        for (source, path) in layers {
            let Ok(text) = std::fs::read_to_string(&path) else { continue };
            let Ok(values) = flag_document::parse(&text) else { continue };
            for (key, value) in values {
                out.insert(key.clone(), FlagEntry { key, value, source: source.clone() });
            }
        }
        out.into_values().collect()
    }

    fn write_plugin_flags(&self, id: &str, values: &BTreeMap<String, String>) -> Result<(), String> {
        if !manifest::is_valid_id(id) {
            return Err(format!("{id:?} is not a usable plugin id"));
        }
        let text = serde_json::to_string_pretty(values).map_err(|e| e.to_string())?;
        if text.len() > MAX_PLUGIN_FLAGS_BYTES {
            return Err(format!("{} bytes of flags is more than the {MAX_PLUGIN_FLAGS_BYTES} byte limit", text.len()));
        }
        let dir = manifest::plugin_root().join(id);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join("flags.json");
        let tmp = path.with_extension("json.new");
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
    }

    fn session_state(&self) -> cordial_plugins::state::SessionState {
        self.tracker.state()
    }

    /// There is no asset layer to overlay on a runtime that does not expose
    /// one, so this does nothing, and `assets.override` answers `ok` as it does
    /// for every registration. Reporting the gap to the plugin would need the
    /// protocol's `assets.overlay.set`, which `cordial-rosemary` does not offer.
    fn register_overlay(&self, _id: &str, _dir: PathBuf) {}
    fn unregister_overlay(&self, _id: &str) {}

    /// Nothing mirrors: the launcher's own channel to the runtime is the
    /// protocol this session consumes, so there is no second one to feed.
    fn mirror_core_event(&self, _name: &str, _payload: &serde_json::Value) {}
}
