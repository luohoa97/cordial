use super::*;

// ---- what the host needs from the process it is in --------------------------

/// One flag as a plugin sees it through `flags.list` and `flags.get`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FlagEntry {
    pub key: String,
    pub value: String,
    /// The layer that won, in the words `flags.list` has always used
    /// (`plugin:<id>`, `user`, and so on).
    pub source: String,
}

/// The seam to the Android runtime, so the plugin host can run in a process with
/// no engine, linker or GTK: `cordial-session` for Rosemary, `cordial-runtime`
/// for Android (ADR-070). The host's globals are per process, so [`install`]
/// once, before anything else here is called.
pub trait HostEnv: Send + Sync + 'static {
    /// The profile directory grants, settings and the health file live in.
    fn profile(&self) -> PathBuf;
    /// The two plugin roots in precedence order: the system one, then the user's.
    fn plugin_dirs(&self) -> [PathBuf; 2];
    /// The flags in force, resolved across every layer.
    fn resolved_flags(&self) -> Vec<FlagEntry>;
    /// A plugin's contribution to its own `flags.json` (`flags.set`).
    /// `false` if the plugin's layer already held exactly these values.
    fn write_plugin_flags(&self, id: &str, values: &BTreeMap<String, String>) -> Result<bool, String>;
    /// What `state.get` answers.
    fn session_state(&self) -> cordial_plugins::state::SessionState;
    /// An asset overlay root for a plugin. A runtime that cannot serve it says
    /// why, and the plugin is given that rather than told it was registered.
    fn register_overlay(&self, id: &str, dir: PathBuf) -> Result<(), String>;
    fn unregister_overlay(&self, id: &str);
    /// Told of every core event on its way past, so a launcher on the other
    /// end of `cordial.runtime/1` hears what the plugins do.
    fn mirror_core_event(&self, name: &str, payload: &serde_json::Value);
}

static ENV: OnceLock<Box<dyn HostEnv>> = OnceLock::new();

/// Install the process's environment. The first call wins and returns `true`;
/// a second is ignored, because two environments in one process would mean two
/// answers to "which profile" for plugins already running.
pub fn install(env: Box<dyn HostEnv>) -> bool {
    ENV.set(env).is_ok()
}

pub(super) fn env() -> &'static dyn HostEnv {
    ENV.get().map(|b| b.as_ref()).expect("cordial_plugin_host::install must be called before the plugin host is used")
}
