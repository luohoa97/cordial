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

/// Everything this crate used to reach for by naming the Android runtime's
/// modules, behind one seam. It exists so the plugin host can run in a process
/// that has no engine, no AOSP linker and no GTK: `cordial-session` for
/// Rosemary, and `cordial-runtime` for Android, which supplies its own.
///
/// ADR-070. The host's globals (`SHARED`, the core queues) are per process, so
/// the environment is too: [`install`] once, before anything else here is
/// called. Every method is something the host already did before the seam
/// existed, with the same arguments; none of them is new behaviour.
pub trait HostEnv: Send + Sync + 'static {
    /// The profile directory grants, settings and the health file live in.
    fn profile(&self) -> PathBuf;
    /// Plugin roots in precedence order, system first.
    fn plugin_dirs(&self) -> Vec<PathBuf>;
    /// The flags in force, resolved across every layer.
    fn resolved_flags(&self) -> Vec<FlagEntry>;
    /// A plugin's contribution to its own `flags.json` (`flags.set`).
    fn write_plugin_flags(&self, id: &str, values: &BTreeMap<String, String>) -> Result<(), String>;
    /// What `state.get` answers.
    fn session_state(&self) -> cordial_plugins::state::SessionState;
    /// An asset overlay root for a plugin. A runtime with no asset layer
    /// accepts and ignores it, which is honest: the plugin is told `ok` only
    /// because registration cannot fail, and nothing claims it took effect.
    fn register_overlay(&self, id: &str, dir: PathBuf);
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
