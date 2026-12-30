//! Layered FastFlag overrides, with provenance. Each source owns its own file, so
//! a plugin cannot silently overwrite the user, an uninstalled plugin takes its
//! flags with it, and every effective value can say where it came from.
//!
//! ```text
//! <profile>/flags.json                                user      (wins)
//! ~/.local/share/cordial/plugins/<id>/flags.json      plugin
//! the client-settings document from Roblox            base
//! ```
//!
//! The user's file is per profile (ADR-013). A plugin's `flags.json` stays beside
//! its code, which is global. Two plugins that disagree are both named, and the
//! later layer wins.
//!
//! Only the `DF*` family is re-read while the client runs; the rest must be
//! resolved before the engine starts. The engine's periodic refresh reverts every
//! `DF*` key Roblox's document contains, so `flag_reapply` merges these in again
//! after each one (ADR-051).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Where an effective flag value came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// The user's own `flags.json`.
    User,
    /// A plugin, by its directory name.
    Plugin(String),
    /// Cordial's own defaults, below every other layer.
    Builtin,
    /// The engine worker-pool flags the chosen [`Performance`] mode asks for. Kept
    /// apart from [`Source::Builtin`] so the report says it came from Settings;
    /// plugins and the user may overrule it.
    Performance,
    /// The engine's scheduler target raised to a display above 60 Hz, which the
    /// engine does not do by itself. Below every plugin and the user's file, so
    /// Settings' Frame rate row, which writes the user's file, always wins.
    DisplayRefresh,
}

impl Source {
    pub fn describe(&self) -> String {
        match self {
            Source::User => "user".into(),
            Source::Plugin(id) => format!("plugin:{id}"),
            Source::Builtin => "built-in".into(),
            Source::Performance => "performance mode".into(),
            Source::DisplayRefresh => "display refresh".into(),
        }
    }
}

/// One resolved override: the value that will be applied, and who asked for it.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub value: String,
    pub source: Source,
    /// Other sources that wanted this flag and lost, in the order they were read.
    pub overridden: Vec<(Source, String)>,
}

/// A set of overrides read from one file.
pub struct Layer {
    pub source: Source,
    pub values: BTreeMap<String, String>,
}

/// Read a flat JSON object of flag -> value. Numbers and booleans become strings.
/// `None` if absent, and malformed files are reported and skipped.
///
/// An `FLog`/`DFLog` override that does nothing, or silences a channel, may be the
/// wrong shape (number against severity name), which the engine fails on silently
/// (`docs/analysis/flag-init.md` §22).
pub fn read_layer(path: &Path, source: Source) -> Option<Layer> {
    let text = std::fs::read_to_string(path).ok()?;
    let parsed: serde_json::Value = match serde_json::from_str(&text) {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(target: "flags", "{} is not valid JSON ({e}); ignoring", path.display());
            return None;
        }
    };
    let Some(obj) = parsed.as_object() else {
        tracing::warn!(target: "flags", "{} is not a JSON object; ignoring", path.display());
        return None;
    };
    let values = obj
        .iter()
        .map(|(k, v)| {
            let s = match v {
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            (k.clone(), s)
        })
        .collect();
    Some(Layer { source, values })
}

/// Resolve layers into effective values. `layers` is lowest precedence first;
/// losing values are kept on the winner so the result can be explained.
pub fn resolve(layers: Vec<Layer>) -> BTreeMap<String, Resolved> {
    let mut out: BTreeMap<String, Resolved> = BTreeMap::new();
    for layer in layers {
        for (key, value) in layer.values {
            match out.get_mut(&key) {
                Some(existing) => {
                    let previous = std::mem::replace(&mut existing.value, value);
                    let previous_source = std::mem::replace(&mut existing.source, layer.source.clone());
                    existing.overridden.push((previous_source, previous));
                }
                None => {
                    out.insert(key, Resolved { value, source: layer.source.clone(), overridden: Vec::new() });
                }
            }
        }
    }
    out
}

/// The user's overrides file, inside `profile_dir`. `CORDIAL_FLAGS` overrides it
/// for every profile, as a development switch.
pub fn user_path_in(profile_dir: &Path) -> PathBuf {
    // Delegated so the settings window, which cannot depend on this crate, can
    // name the identical file. See `cordial_plugins::flag_document::path_in`.
    cordial_plugins::flag_document::path_in(profile_dir)
}

/// The user's overrides file for the profile this instance is running.
pub fn user_path() -> PathBuf {
    user_path_in(&crate::profile::active())
}

/// Where the user's overrides lived before they were per profile.
pub fn legacy_user_path() -> PathBuf {
    config_dir().join("cordial/flags.json")
}

/// Move a pre-existing global overrides file into `profile_dir`, once: only when
/// the old file exists and the new one does not. Moved into whichever profile
/// asks first, in practice `default`.
pub fn migrate_legacy_user_file(profile_dir: &Path) -> Option<PathBuf> {
    let legacy = legacy_user_path();
    let target = user_path_in(profile_dir);
    if !legacy.is_file() || target.exists() {
        return None;
    }
    std::fs::create_dir_all(profile_dir).ok()?;
    match std::fs::rename(&legacy, &target) {
        Ok(()) => {
            tracing::info!(
                target: "flags",
                "moved {} to {} (ADR-013)",
                legacy.display(),
                target.display()
            );
            Some(target)
        }
        // A cross-device rename is the plausible failure. Leaving the old file
        // alone and saying so beats a half-written overrides document, which
        // would be reported as invalid JSON and ignored entirely.
        Err(e) => {
            tracing::warn!(
                target: "flags",
                "could not move {} to {} ({e}); the old location is untouched",
                legacy.display(),
                target.display()
            );
            None
        }
    }
}

/// The **writable** plugin directory, one subdirectory per plugin id. Writes go
/// here; [`plugin_dirs`] is for discovery and its first entry is read-only.
pub fn plugin_dir() -> PathBuf {
    std::env::var_os("CORDIAL_PLUGIN_DIR").map(PathBuf::from).unwrap_or_else(|| data_dir().join("cordial/plugins"))
}

/// Where first-party plugins ship, read-only, installed alongside the binary.
pub fn system_plugin_dir() -> PathBuf {
    cordial_plugins::manifest::system_plugin_root()
}

/// Every directory plugins are discovered from, **system first**, against the
/// usual XDG order: a user plugin shadowing a first-party id would be
/// impersonation, so the system copy wins and [`collect`] reports the collision.
pub fn plugin_dirs() -> [PathBuf; 2] {
    [system_plugin_dir(), plugin_dir()]
}

/// How large one plugin's own `flags.json` may grow, so a bug that keeps appending
/// cannot fill the disk. Keys are not validated: only the engine knows which
/// exist.
const MAX_PLUGIN_FLAGS_BYTES: usize = 256 * 1024;

/// Replace plugin `id`'s own `flags.json` with `values`, for the `flags.write`
/// capability. A whole-document replace, or a plugin could not withdraw a flag,
/// written aside and renamed so a killed process leaves a valid file. It takes
/// effect at the **next launch only**, hence the separate `flags.write.dynamic`
/// (ADR-005).
pub fn write_plugin_layer(id: &str, values: &BTreeMap<String, String>) -> Result<(), String> {
    if !cordial_plugins::manifest::is_valid_id(id) {
        return Err(format!("{id:?} is not a usable plugin id"));
    }
    let text = serde_json::to_string_pretty(values).map_err(|e| e.to_string())?;
    if text.len() > MAX_PLUGIN_FLAGS_BYTES {
        return Err(format!("{} bytes of flags is more than the {MAX_PLUGIN_FLAGS_BYTES} byte limit", text.len()));
    }
    let dir = plugin_dir().join(id);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let path = dir.join("flags.json");
    let tmp = path.with_extension("json.new");
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| format!("{}: {e}", path.display()))
}

/// Parse the text of a user flags document as [`read_layer`] would. The rule lives
/// in `cordial_plugins::flag_document` so the settings window, which cannot depend
/// on this crate (ADR-055), validates identically.
pub fn parse_user_text(text: &str) -> Result<BTreeMap<String, String>, String> {
    cordial_plugins::flag_document::parse(text)
}

/// Replace the user's own `flags.json` for `profile_dir`.
pub fn write_user_layer(profile_dir: &Path, values: &BTreeMap<String, String>) -> Result<(), String> {
    cordial_plugins::flag_document::write(&user_path_in(profile_dir), values)
}

fn config_dir() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(std::env::temp_dir)
}

fn data_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))
        .unwrap_or_else(std::env::temp_dir)
}

/// Flags Cordial sets for itself, at the bottom of the stack. **An `INFERRED`
/// change does not go here**: a guessed default once broke lobby rendering for
/// everybody (`docs/analysis/mocktail-backlog.md` T1).
///
/// `FFlagUserLaunchedWithBloxstrap` is how a game learns that the launcher
/// implements BloxstrapRPC; one that gates on it prints no presence without it.
/// It is not an engine flag, and it belongs here because `bloxstrap_rpc` works
/// without any presence plugin. It does let a game tell it is under a third-party
/// launcher, so `"False"` in `flags.json` turns it off.
///
/// **INFERRED that it takes effect**: no game's check has been seen to answer
/// true.
const BUILTIN: &[(&str, &str)] = &[("FFlagUserLaunchedWithBloxstrap", "True")];

/// How hard to push the engine's own worker pools, as a choice. The policy shape
/// is adapted from mocktail's `src/runtime/performance_policy.cc` (Apache-2.0; not
/// its code).
///
/// **None of these are measured here yet**, so [`Performance::Balanced`] sets
/// nothing and is the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Performance {
    /// Sets nothing. What Cordial has always done.
    #[default]
    Balanced,
    /// More worker threads and parallel prerender, at the cost of using more of
    /// the machine. Aimed at a desktop with cores to spare.
    Throughput,
    /// Fewer threads and a smaller physics batch, for a machine where latency
    /// matters more than throughput or where cores are scarce.
    Latency,
}

/// The flags a mode asks for, given the number of *physical* cores: sizing a pool
/// by threads on a hybrid part spreads work onto slower ones.
pub fn performance_flags(mode: Performance, physical_cores: usize) -> Vec<(String, String)> {
    let workers = physical_cores.max(1);
    let owned = |k: &str, v: String| (k.to_string(), v);
    match mode {
        Performance::Balanced => Vec::new(),
        // The async minimum is capped at three in mocktail's policy; kept,
        // because a floor that rises with core count would put a large machine's
        // async pool above what the scheduler is asked to allow.
        Performance::Throughput => vec![
            owned("FIntTaskSchedulerThreadMin", "0".into()),
            owned("FIntTaskSchedulerAsyncTasksMinimumThreadCount", workers.min(3).to_string()),
            owned("FIntTaskSchedulerAutoThreadLimit", workers.to_string()),
            owned("FIntSmoothClusterTaskQueueMaxParallelTasks", workers.to_string()),
            owned("FIntOcclusionWorkerThreadCount", workers.div_ceil(2).max(1).to_string()),
            owned("FFlagMovePrerenderV2", "True".into()),
            owned("DFIntSimMidPhaseContactPipelineBatchSize", "128".into()),
        ],
        Performance::Latency => vec![
            owned("DFIntSimMidPhaseContactPipelineBatchSize", "128".into()),
            owned("FIntTaskSchedulerThreadMin", "0".into()),
        ],
    }
}

/// The environment variable that chooses a [`Performance`] mode, set by hand: no
/// setting offers one. Environment rather than a file because `FInt`/`FFlag`
/// values are read once at engine startup.
pub const PERFORMANCE_ENV: &str = "CORDIAL_PERFORMANCE";

impl Performance {
    pub fn parse(text: &str) -> Option<Performance> {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "balanced" => Some(Performance::Balanced),
            "throughput" => Some(Performance::Throughput),
            "latency" => Some(Performance::Latency),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Performance::Balanced => "balanced",
            Performance::Throughput => "throughput",
            Performance::Latency => "latency",
        }
    }
}

/// Which mode is in force, from [`PERFORMANCE_ENV`]. An unparseable value is
/// reported and treated as [`Performance::Balanced`].
pub fn performance() -> Performance {
    let Ok(text) = std::env::var(PERFORMANCE_ENV) else {
        return Performance::Balanced;
    };
    if text.trim().is_empty() {
        return Performance::Balanced;
    }
    match Performance::parse(&text) {
        Some(m) => m,
        None => {
            tracing::warn!(
                target: "flags",
                "{PERFORMANCE_ENV}={text:?} is not a performance mode; using balanced. \
                 Known: balanced, throughput, latency"
            );
            Performance::Balanced
        }
    }
}

/// The layer [`performance`]'s mode contributes, empty on `Balanced`.
fn performance_layer() -> Layer {
    let mode = performance();
    let values: BTreeMap<String, String> = performance_flags(mode, physical_cores()).into_iter().collect();
    if !values.is_empty() {
        tracing::info!(
            target: "flags",
            "performance mode {} sets {} flag(s) for {} physical core(s)",
            mode.label(),
            values.len(),
            physical_cores()
        );
    }
    Layer { source: Source::Performance, values }
}

/// `DFIntTaskSchedulerTargetFps` for a display above 60 Hz, and nothing otherwise
/// unless `raised` (see below). Passing the refresh rate to the engine (`refresh.rs`) does not move its
/// scheduler target, so a 120 Hz output sat at 60 without this.
///
/// A rate chosen in Roblox's own settings is left in charge by a target of 0, not by
/// leaving the target out: the engine can bring back the last launch's value.
///
/// `raised`: a faster display's target has been sent in this run. The engine keeps
/// a target it is no longer sent until its own next refresh, so back at 60 Hz or
/// below its own 60 has to be said.
pub fn display_refresh_flags(display_hz: Option<f32>, chosen_in_roblox: bool, raised: bool) -> Vec<(String, String)> {
    let fps = match crate::refresh::target_fps_for(display_hz) {
        Some(fps) => fps,
        None if raised => 60,
        None => return Vec::new(),
    };
    let target = if chosen_in_roblox { 0 } else { fps };
    vec![("DFIntTaskSchedulerTargetFps".to_string(), target.to_string())]
}

/// The layer [`display_refresh_flags`] contributes. See [`collect`] for where it
/// sits: above Cordial's defaults, below plugins and the user's file.
/// `setting_shown` is [`roblox_setting_shown`].
fn display_refresh_layer(setting_shown: bool) -> Layer {
    let prefs = crate::profile::engine_data().join("files/appData/GlobalBasicSettings_13.xml");
    let chosen = setting_shown && crate::frame_cap::chosen_in_roblox(&prefs);
    let raised = crate::refresh::target_raised();
    let values = display_refresh_flags(crate::refresh::announced(), chosen, raised).into_iter().collect();
    Layer { source: Source::DisplayRefresh, values }
}

/// Whether the engine follows the rate saved by Roblox's own setting. With the switch
/// off it ignores that rate, so standing down for it would leave no target at all.
fn roblox_setting_shown(layers: &[Layer]) -> bool {
    let switch = layers.iter().rev().find_map(|layer| layer.values.get(crate::frame_cap::SWITCH));
    switch.is_some_and(|value| value.eq_ignore_ascii_case("true"))
}

/// Physical cores, as distinct (package, core) pairs from `sysfs`, falling back to
/// the thread count. `available_parallelism` alone counts threads.
pub fn physical_cores() -> usize {
    let mut seen = std::collections::BTreeSet::new();
    if let Ok(dir) = std::fs::read_dir("/sys/devices/system/cpu") {
        for entry in dir.flatten() {
            let base = entry.path().join("topology");
            let read = |name: &str| std::fs::read_to_string(base.join(name)).ok();
            if let (Some(pkg), Some(core)) = (read("physical_package_id"), read("core_id")) {
                seen.insert((pkg.trim().to_string(), core.trim().to_string()));
            }
        }
    }
    // Cgroups and affinity can leave this process fewer runnable threads than
    // the host-wide sysfs topology lists. Do not size engine worker pools above
    // that effective limit.
    let available = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
    if seen.is_empty() {
        available
    } else {
        seen.len().min(available)
    }
}

fn builtin_layer() -> Layer {
    let mut values: BTreeMap<_, _> = BUILTIN.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect();
    // Not in VR, where Roblox has no such setting (ADR-095).
    if crate::profile::build() == crate::profile::Build::Phone {
        values.insert(crate::frame_cap::SWITCH.into(), "True".into());
    }
    Layer { source: Source::Builtin, values }
}

/// Whether `dir`, whose id is already taken, is a plugin not yet reported. Only a
/// folder with a manifest counts, because [`write_plugin_layer`] makes a
/// `flags.json`-only folder for a built-in plugin. Once each, as [`collect`] runs
/// again for every `flags.list`.
fn newly_shadowing(dir: &std::path::Path) -> bool {
    static REPORTED: std::sync::Mutex<std::collections::BTreeSet<PathBuf>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    dir.join("plugin.json").exists() && REPORTED.lock().unwrap_or_else(|e| e.into_inner()).insert(dir.to_path_buf())
}

/// Every layer, in precedence order: Cordial's own defaults first so anything
/// can overrule them, then plugins (alphabetically, so the outcome does not
/// depend on directory iteration order), then the user.
pub fn collect() -> Vec<Layer> {
    // The move happens here because every reader of the user's overrides passes
    // through. Once per process, since `collect` runs again for each `flags.list`.
    static MIGRATED: std::sync::Once = std::sync::Once::new();
    MIGRATED.call_once(|| {
        migrate_legacy_user_file(&crate::profile::active());
    });

    let mut layers = vec![builtin_layer(), performance_layer()];

    // System first, so a first-party id is claimed before the user directory is
    // read and a same-id user directory cannot take it. Sorted within each root
    // so the outcome does not depend on directory iteration order.
    let mut seen: std::collections::BTreeMap<String, PathBuf> = Default::default();
    for root in plugin_dirs() {
        let mut ids: Vec<String> = std::fs::read_dir(&root)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().into_string().ok())
            .collect();
        ids.sort();
        for id in ids {
            if let Some(kept) = seen.get(&id) {
                // Loud, and naming both paths, because the quiet version of
                // this is indistinguishable from the plugin simply working.
                if newly_shadowing(&root.join(&id)) {
                    tracing::warn!(
                        target: "plugins",
                        "ignoring {} because the id {id} is already \
                         provided by {} -- a user plugin may not replace a \
                         first-party one, only be disabled",
                        root.join(&id).display(),
                        kept.display()
                    );
                }
                continue;
            }
            seen.insert(id, root.clone());
        }
    }

    // A plugin switched off in Settings contributes no flags either, or "off"
    // would stop its code but not its overrides.
    let profile = crate::profile::active();
    for (id, root) in seen {
        if !cordial_plugins::enablement::is_enabled(&profile, &id) {
            tracing::debug!(target: "plugins", "{id} is switched off; its flags.json is not read");
            continue;
        }
        let shipped = root.join(&id).join("flags.json");
        // [`write_plugin_layer`] puts a built-in plugin's flags in the user's folder.
        // A folder there with a manifest is a plugin of its own, which is ignored.
        let written = plugin_dir().join(&id);
        let path = if shipped.is_file() || written.join("plugin.json").exists() {
            shipped
        } else {
            written.join("flags.json")
        };
        if let Some(layer) = read_layer(&path, Source::Plugin(id)) {
            layers.push(layer);
        }
    }

    if let Some(layer) = read_layer(&user_path(), Source::User) {
        layers.push(layer);
    }
    // Built last, since plugins and the user can turn the switch off, and put third.
    let display = display_refresh_layer(roblox_setting_shown(&layers));
    layers.insert(2, display);
    layers
}

/// Which device Cordial claims to be to the engine. A switch because which
/// identity the engine treats well is not established
/// (`docs/analysis/flag-init.md` §13).
///
/// The `Cordial` prefix makes `client_settings.rs::is_roblox_flag` keep it out of
/// Roblox's settings document. The engine is told through
/// [`DEVICE_PROFILE_ENV`], which `cordial-run` exports before the engine exists
/// ([`device_profile_to_export`]).
pub const DEVICE_PROFILE_KEY: &str = "CordialDeviceProfile";

/// The environment variable that reaches the engine, read directly by `native/init_params.cpp`. Named to match [`DEVICE_PROFILE_KEY`]
/// so the two are recognisably the same switch, not two different ones.
pub const DEVICE_PROFILE_ENV: &str = "CORDIAL_DEVICE_PROFILE";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceProfile {
    /// The bare app token, `RobloxApp/<version>(GlobalDist; Cordial)`, and **the
    /// default**: the only one claiming no form factor Cordial has not got, and so
    /// the only one that agrees with every web window (ADR-063).
    RobloxApp,
    /// An Android tablet. **The only identity that asserts a mobile form factor to
    /// the engine**, through `InitParams.isTablet`; use it to get mobile-tier
    /// defaults, and measure.
    AndroidTablet,
    /// mocktail's `pc-windows-11`, the default until 2026-12-25. roblox.com reads
    /// it as `data-app-type="uwp"`, a Microsoft Store app, which Cordial is not.
    PcWindows11,
    /// The Quest build behind an OpenXR session: platform `MetaOS`, no keyboard or
    /// mouse. The default under `cordial-run --guest-arm64`; under the PC identity
    /// games asking `UserInputService.VREnabled` got false.
    MetaQuest,
}

impl DeviceProfile {
    pub fn parse(text: &str) -> Option<DeviceProfile> {
        match text.trim().to_ascii_lowercase().as_str() {
            "pc" | "pc-windows-11" | "windows" | "windows-11" => Some(DeviceProfile::PcWindows11),
            "" | "roblox-app" | "app" | "roblox" => Some(DeviceProfile::RobloxApp),
            "android" | "android-tablet" | "tablet" => Some(DeviceProfile::AndroidTablet),
            "meta-quest" | "quest" | "metaos" => Some(DeviceProfile::MetaQuest),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            DeviceProfile::RobloxApp => "roblox-app",
            DeviceProfile::AndroidTablet => "android-tablet",
            DeviceProfile::PcWindows11 => "pc-windows-11",
            DeviceProfile::MetaQuest => "meta-quest",
        }
    }
}

impl Default for DeviceProfile {
    /// Must stay in step with `device_identity()` in `native/init_params.cpp`,
    /// which is what reaches the engine; two defaults that disagree would log one
    /// identity and send another.
    fn default() -> Self {
        DeviceProfile::RobloxApp
    }
}

/// What the flag layers say about [`DEVICE_PROFILE_KEY`], if anything.
fn device_profile_from_resolved(resolved: &BTreeMap<String, Resolved>) -> Option<DeviceProfile> {
    resolved.get(DEVICE_PROFILE_KEY).and_then(|r| DeviceProfile::parse(&r.value))
}

/// The identity `cordial-run` should export as [`DEVICE_PROFILE_ENV`], and the
/// layer that asked. Nothing if the variable is already set, even to nonsense, or
/// if no layer names a profile.
pub fn device_profile_to_export(
    env: Option<&std::ffi::OsStr>,
    resolved: &BTreeMap<String, Resolved>,
) -> Option<(DeviceProfile, Source)> {
    if env.is_some() {
        return None;
    }
    let asked = resolved.get(DEVICE_PROFILE_KEY)?;
    let Some(profile) = device_profile_from_resolved(resolved) else {
        tracing::warn!(
            target: "flags",
            "{DEVICE_PROFILE_KEY}={:?} from {} is not a device profile; ignored. \
             Known: roblox-app, android-tablet, pc-windows-11, meta-quest",
            asked.value,
            asked.source.describe()
        );
        return None;
    };
    Some((profile, asked.source.clone()))
}

/// Report what was resolved, naming every conflict, since a flag that lost looks
/// like a flag with no effect.
pub fn report(resolved: &BTreeMap<String, Resolved>) {
    if resolved.is_empty() {
        return;
    }
    let conflicts: Vec<_> = resolved.iter().filter(|(_, r)| !r.overridden.is_empty()).collect();
    tracing::info!(target: "flags", "{} override(s) applied", resolved.len());
    for (key, r) in conflicts {
        let losers = r.overridden.iter().map(|(s, v)| format!("{}={v}", s.describe())).collect::<Vec<_>>().join(", ");
        tracing::info!(
            target: "flags",
            "{key} = {} from {} (overrides {losers})",
            r.value,
            r.source.describe()
        );
    }
}

#[cfg(test)]
pub(crate) mod tests {

    /// The default must exist (games gate presence output on it) and the user must
    /// be able to retract it, being a fingerprinting signal.
    #[test]
    fn the_bloxstrap_protocol_flag_is_a_default_the_user_can_overrule() {
        let builtin = super::builtin_layer();
        assert_eq!(
            builtin.values.get("FFlagUserLaunchedWithBloxstrap").map(String::as_str),
            Some("True"),
            "games gate their presence output on this"
        );

        let mut mine = std::collections::BTreeMap::new();
        mine.insert("FFlagUserLaunchedWithBloxstrap".to_string(), "False".to_string());
        let resolved = super::resolve(vec![builtin, super::Layer { source: super::Source::User, values: mine }]);
        assert_eq!(
            resolved["FFlagUserLaunchedWithBloxstrap"].value, "False",
            "the user layer must win, or the default is not opt-out"
        );
    }
    use super::*;

    /// The window writes through `cordial_plugins::flag_document` and the client
    /// reads through `read_layer`; this is what asserts the two agree.
    #[test]
    fn a_written_document_round_trips_through_the_loader() {
        let dir = std::env::temp_dir().join(format!("cordial-flags-rt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let values = parse_user_text(r#"{"FFlagA": "True", "DFIntB": 12}"#).unwrap();
        write_user_layer(&dir, &values).expect("write");

        let layer = read_layer(&user_path_in(&dir), Source::User).expect("read back");
        assert_eq!(layer.values, values);

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Both `FLog` value shapes must survive unchanged; no "helpful"
    /// normalisation (`docs/analysis/flag-init.md` §22).
    #[test]
    fn a_flog_channels_value_survives_whichever_shape_it_was_written_in() {
        let dir = std::env::temp_dir().join("cordial-flags-test-flog-shape");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("flags.json");
        std::fs::write(&path, r#"{"FLogNativeDM":"Verbose","FLogAppShellReporter":9,"FLogNetwork":"7"}"#).unwrap();

        let layer = read_layer(&path, Source::User).expect("valid JSON should read");
        assert_eq!(layer.values["FLogNativeDM"], "Verbose");
        assert_eq!(layer.values["FLogAppShellReporter"], "9");
        assert_eq!(layer.values["FLogNetwork"], "7");
    }

    fn layer(source: Source, pairs: &[(&str, &str)]) -> Layer {
        Layer { source, values: pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
    }

    #[test]
    fn the_user_beats_a_plugin() {
        let r = resolve(vec![
            layer(Source::Plugin("fps".into()), &[("DFFlagX", "false")]),
            layer(Source::User, &[("DFFlagX", "true")]),
        ]);
        assert_eq!(r["DFFlagX"].value, "true");
        assert_eq!(r["DFFlagX"].source, Source::User);
    }

    #[test]
    fn a_losing_value_is_kept_so_the_conflict_can_be_explained() {
        let r = resolve(vec![
            layer(Source::Plugin("fps".into()), &[("DFFlagX", "false")]),
            layer(Source::User, &[("DFFlagX", "true")]),
        ]);
        assert_eq!(r["DFFlagX"].overridden, vec![(Source::Plugin("fps".into()), "false".to_string())]);
    }

    #[test]
    fn two_plugins_disagreeing_is_recorded_not_hidden() {
        let r = resolve(vec![
            layer(Source::Plugin("a".into()), &[("FIntQ", "1")]),
            layer(Source::Plugin("b".into()), &[("FIntQ", "2")]),
        ]);
        // Deterministic — later layer wins — but the disagreement survives.
        assert_eq!(r["FIntQ"].value, "2");
        assert_eq!(r["FIntQ"].overridden.len(), 1);
        assert_eq!(r["FIntQ"].overridden[0].0, Source::Plugin("a".into()));
    }

    #[test]
    fn untouched_flags_carry_no_conflict() {
        let r = resolve(vec![layer(Source::User, &[("FFlagY", "true")])]);
        assert!(r["FFlagY"].overridden.is_empty());
        assert_eq!(r["FFlagY"].source, Source::User);
    }

    #[test]
    fn the_device_profile_key_carries_the_cordial_prefix_client_settings_filters_on() {
        // `client_settings.rs`'s `is_roblox_flag` checks this prefix to keep the
        // key out of Roblox's settings document.
        assert!(DEVICE_PROFILE_KEY.starts_with("Cordial"));
    }

    #[test]
    fn device_profile_parses_every_spelling_and_nothing_else() {
        // The empty string means "the default".
        assert_eq!(DeviceProfile::parse(""), Some(DeviceProfile::default()));
        assert_eq!(DeviceProfile::parse("android-tablet"), Some(DeviceProfile::AndroidTablet));
        assert_eq!(DeviceProfile::parse("PC-Windows-11"), Some(DeviceProfile::PcWindows11));
        assert_eq!(DeviceProfile::parse("windows"), Some(DeviceProfile::PcWindows11));
        assert_eq!(DeviceProfile::parse("roblox-app"), Some(DeviceProfile::RobloxApp));
        assert_eq!(DeviceProfile::parse(" Roblox "), Some(DeviceProfile::RobloxApp));
        assert_eq!(DeviceProfile::parse("meta-quest"), Some(DeviceProfile::MetaQuest));
        assert_eq!(DeviceProfile::MetaQuest.label(), "meta-quest");
        assert_eq!(DeviceProfile::parse("ps5"), None);
    }

    #[test]
    fn the_default_profile_is_the_one_the_engine_gets_with_nothing_set() {
        // `tests/default_identity.rs` holds the native half to the same answer.
        assert_eq!(DeviceProfile::default(), DeviceProfile::RobloxApp);
    }

    #[test]
    fn an_absent_device_profile_flag_resolves_to_nothing_at_all() {
        // Nothing rather than a default, so the caller can tell "no layer
        // asked for an identity" from "a layer asked for the default one" --
        // `device_profile` is where the default is applied.
        let resolved = resolve(vec![layer(Source::User, &[("FFlagUnrelated", "true")])]);
        assert_eq!(device_profile_from_resolved(&resolved), None);
    }

    #[test]
    fn the_pc_identity_is_reachable_through_the_flag_layer_by_its_cordial_key() {
        let resolved = resolve(vec![layer(Source::User, &[(DEVICE_PROFILE_KEY, "pc-windows-11")])]);
        assert_eq!(device_profile_from_resolved(&resolved), Some(DeviceProfile::PcWindows11));
    }

    #[test]
    fn the_users_flag_file_beats_a_plugin_asking_for_the_other_identity() {
        // Same precedence rule as everything else in this module: the user's
        // own choice is the one thing a plugin must not override.
        let resolved = resolve(vec![
            layer(Source::Plugin("fps".into()), &[(DEVICE_PROFILE_KEY, "pc-windows-11")]),
            layer(Source::User, &[(DEVICE_PROFILE_KEY, "android-tablet")]),
        ]);
        assert_eq!(device_profile_from_resolved(&resolved), Some(DeviceProfile::AndroidTablet));
    }

    #[test]
    fn a_flag_layer_is_exported_only_where_the_environment_says_nothing() {
        let resolved = resolve(vec![layer(Source::Plugin("p".into()), &[(DEVICE_PROFILE_KEY, "android-tablet")])]);
        assert_eq!(
            device_profile_to_export(None, &resolved),
            Some((DeviceProfile::AndroidTablet, Source::Plugin("p".into())))
        );
        // Set to anything, `--guest-arm64`'s `meta-quest` included, it wins.
        for env in ["pc-windows-11", "meta-quest", "amiga-500", ""] {
            assert_eq!(device_profile_to_export(Some(env.as_ref()), &resolved), None, "{env:?}");
        }
        assert_eq!(device_profile_to_export(None, &resolve(Vec::new())), None);
        let invalid = resolve(vec![layer(Source::User, &[(DEVICE_PROFILE_KEY, "amiga-500")])]);
        assert_eq!(device_profile_to_export(None, &invalid), None);
    }

    /// `XDG_CONFIG_HOME`, `CORDIAL_FLAGS` and `CORDIAL_PLUGIN_DIR` are
    /// process-wide and tests run in parallel. `pub(crate)` so `plugin_host.rs`'s
    /// tests take the same lock: two mutexes would not exclude each other.
    pub(crate) static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

    // `pub(crate)` so `display_refresh_tests` (this file, below) can share the
    // same scratch-and-lock helper rather than a second copy of it -- the same
    // reasoning `ENV`'s own `pub(crate)` already gives for `plugin_host.rs`.
    pub(crate) fn scratch(tag: &str) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
        let guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("cordial-flags-test-{tag}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // SAFETY: test only, see ADR-036.
        unsafe {
            std::env::remove_var("CORDIAL_FLAGS");
            std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
        }
        (root, guard)
    }

    #[test]
    fn one_profiles_overrides_are_not_another_profiles() {
        // A flag set while debugging on a test account used to be set on the
        // account someone plays, because there was one file for the machine.
        let (root, _g) = scratch("isolation");
        let alt = root.join("profiles/alt");
        let main = root.join("profiles/main");
        std::fs::create_dir_all(&alt).unwrap();
        std::fs::create_dir_all(&main).unwrap();
        std::fs::write(user_path_in(&alt), r#"{"DFFlagDebugSomething":"true"}"#).unwrap();

        assert!(read_layer(&user_path_in(&alt), Source::User).is_some());
        assert!(
            read_layer(&user_path_in(&main), Source::User).is_none(),
            "an override made in another profile must not apply here"
        );
    }

    #[test]
    fn a_pre_existing_global_overrides_file_is_moved_into_the_profile() {
        // Leaving it to be ignored would look exactly like overrides never
        // having worked, which is a bug report about the wrong thing.
        let (root, _g) = scratch("migrate");
        let profile = root.join("profiles/default");
        std::fs::create_dir_all(&profile).unwrap();
        let legacy = legacy_user_path();
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, r#"{"FIntTaskSchedulerAutoThreadLimit":"8"}"#).unwrap();

        let moved = migrate_legacy_user_file(&profile).expect("the legacy file should have moved");
        assert_eq!(moved, user_path_in(&profile));
        assert!(!legacy.exists(), "the old file should be gone, not copied");
        let layer = read_layer(&moved, Source::User).expect("the moved file should read");
        assert_eq!(layer.values["FIntTaskSchedulerAutoThreadLimit"], "8");
    }

    #[test]
    fn migration_never_overwrites_overrides_this_profile_already_has() {
        let (root, _g) = scratch("migrate-existing");
        let profile = root.join("profiles/alt");
        std::fs::create_dir_all(&profile).unwrap();
        std::fs::write(user_path_in(&profile), r#"{"FIntQ":"1"}"#).unwrap();

        let legacy = legacy_user_path();
        std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
        std::fs::write(&legacy, r#"{"FIntQ":"2"}"#).unwrap();

        assert!(migrate_legacy_user_file(&profile).is_none());
        let layer = read_layer(&user_path_in(&profile), Source::User).unwrap();
        assert_eq!(layer.values["FIntQ"], "1", "the profile's own file must win");
        assert!(legacy.exists(), "and the old file is left untouched");
    }

    fn scratch_plugin_dir(tag: &str) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
        let guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("cordial-flags-plugin-write-test-{tag}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        // SAFETY: test only, see ADR-036.
        unsafe { std::env::set_var("CORDIAL_PLUGIN_DIR", &root) };
        (root, guard)
    }

    #[test]
    fn a_plugin_can_write_its_own_flags_layer_and_read_it_back() {
        let (root, _g) = scratch_plugin_dir("roundtrip");
        let values: BTreeMap<String, String> = [("FFlagFoo".to_string(), "true".to_string())].into_iter().collect();
        write_plugin_layer("tuner", &values).unwrap();

        let layer = read_layer(&root.join("tuner/flags.json"), Source::Plugin("tuner".into()))
            .expect("the written file should read back");
        assert_eq!(layer.values["FFlagFoo"], "true");
    }

    #[test]
    fn writing_a_plugins_flags_replaces_rather_than_merges() {
        // The plugin is the only writer of its own file, so it must be able
        // to drop a flag it has stopped wanting overridden — a merge would
        // leave it there with nothing able to remove it.
        let (root, _g) = scratch_plugin_dir("replace");
        let first: BTreeMap<String, String> =
            [("FFlagA".to_string(), "true".to_string()), ("FFlagStale".to_string(), "true".to_string())]
                .into_iter()
                .collect();
        write_plugin_layer("tuner", &first).unwrap();
        let second: BTreeMap<String, String> = [("FFlagA".to_string(), "false".to_string())].into_iter().collect();
        write_plugin_layer("tuner", &second).unwrap();

        let layer = read_layer(&root.join("tuner/flags.json"), Source::Plugin("tuner".into())).unwrap();
        assert_eq!(layer.values["FFlagA"], "false");
        assert!(!layer.values.contains_key("FFlagStale"), "{:?}", layer.values);
    }

    #[test]
    fn a_plugin_id_that_is_not_valid_is_refused_rather_than_used_as_a_path() {
        let (_root, _g) = scratch_plugin_dir("bad-id");
        let values = BTreeMap::new();
        for bad in ["..", "../../etc", "a/b", "/etc/passwd"] {
            assert!(write_plugin_layer(bad, &values).is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn an_oversized_flags_layer_is_refused() {
        let (_root, _g) = scratch_plugin_dir("oversized");
        let huge: BTreeMap<String, String> =
            [("FFlagHuge".to_string(), "x".repeat(MAX_PLUGIN_FLAGS_BYTES + 1))].into_iter().collect();
        assert!(write_plugin_layer("tuner", &huge).is_err());
    }

    #[test]
    fn one_plugins_write_does_not_touch_another_plugins_flags_json() {
        let (root, _g) = scratch_plugin_dir("isolation");
        let a: BTreeMap<String, String> = [("FFlagA".to_string(), "true".to_string())].into_iter().collect();
        let b: BTreeMap<String, String> = [("FFlagB".to_string(), "true".to_string())].into_iter().collect();
        write_plugin_layer("plugin-a", &a).unwrap();
        write_plugin_layer("plugin-b", &b).unwrap();

        let layer_a = read_layer(&root.join("plugin-a/flags.json"), Source::Plugin("plugin-a".into())).unwrap();
        let layer_b = read_layer(&root.join("plugin-b/flags.json"), Source::Plugin("plugin-b".into())).unwrap();
        assert!(!layer_a.values.contains_key("FFlagB"));
        assert!(!layer_b.values.contains_key("FFlagA"));
    }

    #[test]
    fn only_a_real_plugin_is_reported_as_shadowing_and_only_once() {
        let (root, _g) = scratch("shadow-report");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("flags.json"), "{}").unwrap();
        assert!(!newly_shadowing(&root), "a folder of written flags shadows nothing");
        std::fs::write(root.join("plugin.json"), "{}").unwrap();
        assert!(newly_shadowing(&root));
        assert!(!newly_shadowing(&root));
    }

    /// A user plugin may not take a first-party id, or a plugin the user did not
    /// install could answer as one they trust.
    #[test]
    fn a_user_plugin_cannot_shadow_a_first_party_id() {
        let (root, _g) = scratch("shadow");
        let sys = root.join("sys");
        let usr = root.join("usr");
        std::fs::create_dir_all(sys.join("studio-links")).unwrap();
        std::fs::create_dir_all(usr.join("studio-links")).unwrap();
        std::fs::create_dir_all(usr.join("mine")).unwrap();
        std::fs::write(sys.join("studio-links/flags.json"), r#"{"FFlagFirstParty":"true"}"#).unwrap();
        std::fs::write(usr.join("studio-links/flags.json"), r#"{"FFlagImposter":"true"}"#).unwrap();
        std::fs::write(usr.join("mine/flags.json"), r#"{"FFlagMine":"true"}"#).unwrap();
        // Two that ship no flags: one that wrote some, and one somebody imitates.
        for id in ["writer", "bare"] {
            std::fs::create_dir_all(sys.join(id)).unwrap();
            std::fs::create_dir_all(usr.join(id)).unwrap();
            std::fs::write(usr.join(id).join("flags.json"), format!(r#"{{"FFlag_{id}":"true"}}"#)).unwrap();
        }
        std::fs::write(usr.join("bare/plugin.json"), "{}").unwrap();
        // SAFETY: `scratch` holds the lock these tests share for process env.
        unsafe {
            std::env::set_var("CORDIAL_SYSTEM_PLUGIN_DIR", &sys);
            std::env::set_var("CORDIAL_PLUGIN_DIR", &usr);
        }

        let resolved = resolve(collect());

        unsafe {
            std::env::remove_var("CORDIAL_SYSTEM_PLUGIN_DIR");
            std::env::remove_var("CORDIAL_PLUGIN_DIR");
        }
        assert!(resolved.contains_key("FFlagFirstParty"), "the system plugin should load");
        assert!(!resolved.contains_key("FFlagImposter"), "a user plugin must not take a first-party id");
        assert!(resolved.contains_key("FFlagMine"), "a user plugin with its own id still loads");
        assert!(resolved.contains_key("FFlag_writer"), "what a built-in plugin wrote is read");
        assert!(!resolved.contains_key("FFlag_bare"), "an ignored plugin's flags are ignored too");
    }
}

#[cfg(test)]
mod performance_tests {
    use super::*;

    #[test]
    fn balanced_changes_nothing_at_all() {
        // The default has to be a no-op until somebody measures the others,
        // or shipping this silently changes every user's client.
        assert!(performance_flags(Performance::Balanced, 8).is_empty());
        assert_eq!(Performance::default(), Performance::Balanced);
    }

    #[test]
    fn throughput_scales_with_cores_and_caps_the_async_floor() {
        let small = performance_flags(Performance::Throughput, 2);
        let big = performance_flags(Performance::Throughput, 16);
        let get = |v: &[(String, String)], k: &str| v.iter().find(|(a, _)| a == k).map(|(_, b)| b.clone()).unwrap();
        assert_eq!(get(&small, "FIntTaskSchedulerAutoThreadLimit"), "2");
        assert_eq!(get(&big, "FIntTaskSchedulerAutoThreadLimit"), "16");
        // Capped at three however many cores there are.
        assert_eq!(get(&small, "FIntTaskSchedulerAsyncTasksMinimumThreadCount"), "2");
        assert_eq!(get(&big, "FIntTaskSchedulerAsyncTasksMinimumThreadCount"), "3");
    }

    #[test]
    fn a_machine_reporting_no_cores_still_gets_a_usable_number() {
        // Every *sized* pool floors at one. `FIntTaskSchedulerThreadMin` is a
        // floor rather than a size, and its zero ("no floor") is deliberate.
        let v = performance_flags(Performance::Throughput, 0);
        for (k, val) in &v {
            if k.starts_with("FInt") && k != "FIntTaskSchedulerThreadMin" {
                assert_ne!(val, "0", "{k} sizes a pool and must not be zero");
            }
        }
        let min = v.iter().find(|(k, _)| k == "FIntTaskSchedulerThreadMin").unwrap();
        assert_eq!(min.1, "0", "the floor stays zero on purpose");
    }

    #[test]
    fn physical_cores_is_at_least_one_and_no_more_than_the_thread_count() {
        let p = physical_cores();
        let threads = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1);
        assert!(p >= 1, "{p}");
        assert!(p <= threads, "physical {p} cannot exceed threads {threads}");
    }
}

#[cfg(test)]
mod display_refresh_tests {
    use super::*;

    #[test]
    fn at_or_below_60_hz_or_unknown_sets_nothing() {
        for hz in [None, Some(0.0), Some(50.0), Some(59.94), Some(60.0)] {
            assert!(display_refresh_flags(hz, false, false).is_empty(), "{hz:?}");
        }
    }

    #[test]
    fn after_a_faster_display_sixty_is_said() {
        let want = |n: &str| vec![("DFIntTaskSchedulerTargetFps".to_string(), n.to_string())];
        assert_eq!(display_refresh_flags(Some(60.0), false, true), want("60"));
        assert_eq!(display_refresh_flags(Some(50.0), false, true), want("60"), "the engine's own, not the display's");
        assert_eq!(display_refresh_flags(Some(60.0), true, true), want("0"), "Roblox's own setting is left in charge");
        assert_eq!(display_refresh_flags(Some(144.0), false, true), want("144"));
    }

    #[test]
    fn a_saved_rate_counts_only_while_robloxs_setting_is_on() {
        let layer = |source, value: &str| Layer {
            source,
            values: BTreeMap::from([(crate::frame_cap::SWITCH.to_string(), value.to_string())]),
        };
        let on = || layer(Source::Builtin, "True");
        assert!(roblox_setting_shown(&[on()]));
        assert!(!roblox_setting_shown(&[on(), layer(Source::User, "False")]), "hidden by the user");
        assert!(roblox_setting_shown(&[layer(Source::Plugin("p".into()), "False"), layer(Source::User, "true")]));
        assert!(!roblox_setting_shown(&[]), "VR has no such setting");
    }

    #[test]
    fn above_60_hz_the_target_is_the_display_rate() {
        let v = |hz| display_refresh_flags(Some(hz), false, false);
        let want = |n: &str| vec![("DFIntTaskSchedulerTargetFps".to_string(), n.to_string())];
        assert_eq!(v(120.0), want("120"));
        assert_eq!(v(143.98), want("144"));
        assert_eq!(
            display_refresh_flags(Some(180.0), true, false),
            want("0"),
            "Roblox's own setting is left in charge"
        );
    }

    #[test]
    fn the_removed_environment_variable_is_ignored() {
        let (root, _g) = super::tests::scratch("display-refresh-ignores-env");
        // SAFETY: test only, see ADR-036.
        unsafe {
            std::env::set_var("CORDIAL_PROFILE_ROOT", &root);
            std::env::set_var("CORDIAL_FRAME_RATE_LIMIT", "30");
        }
        let resolved = resolve(collect());
        assert_ne!(
            resolved.get("DFIntTaskSchedulerTargetFps").map(|r| r.value.as_str()),
            Some("30"),
            "an old launcher's variable must not cap the engine"
        );
        // SAFETY: test only, see ADR-036.
        unsafe {
            std::env::remove_var("CORDIAL_FRAME_RATE_LIMIT");
            std::env::remove_var("CORDIAL_PROFILE_ROOT");
        }
    }

    #[test]
    fn a_plugin_and_the_user_both_beat_the_display_layer() {
        let r = resolve(vec![
            Layer {
                source: Source::DisplayRefresh,
                values: [("DFIntTaskSchedulerTargetFps".to_string(), "144".to_string())].into_iter().collect(),
            },
            Layer {
                source: Source::Plugin("cap".into()),
                values: [("DFIntTaskSchedulerTargetFps".to_string(), "90".to_string())].into_iter().collect(),
            },
        ]);
        assert_eq!(r["DFIntTaskSchedulerTargetFps"].value, "90");
        assert_eq!(r["DFIntTaskSchedulerTargetFps"].source, Source::Plugin("cap".into()));
    }
}
