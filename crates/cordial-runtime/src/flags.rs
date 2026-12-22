//! Layered FastFlag overrides, with provenance.
//!
//! Flags come from Roblox's own settings document, the user and plugins. Merging
//! them into one file would let a plugin silently overwrite a value the user
//! chose, leave an uninstalled plugin's flags behind, and leave "why is this flag
//! set to that?" with no answer. So each source owns its own file, resolved in a
//! fixed order, recording where every effective value came from.
//!
//! ```text
//! <profile>/flags.json                                user      (wins)
//! ~/.local/share/cordial/plugins/<id>/flags.json      plugin
//! the client-settings document from Roblox            base
//! ```
//!
//! **The user always wins.** An explicit setting must not be overridable by
//! software the user installed to do something else.
//!
//! **The user's file is per profile** (ADR-013), so a flag set on a test account
//! does not follow to the one someone plays; `migrate_legacy_user_file` moves an
//! old machine-wide one in. A plugin's `flags.json` stays beside its code, which
//! is global, so an installed plugin contributes in every profile (ADR-013's open
//! question).
//!
//! **Plugin-against-plugin conflicts are reported, not resolved.** Both are named
//! and the first-loaded wins.
//!
//! `FFlag`, `FInt` and `FString` are read once during engine startup, so a plugin
//! can only influence them if its flags are resolved *before the process starts*.
//! Only the `DFFlag`/`DFInt`/`DFString` family is re-read while the client runs.
//!
//! **Being re-read is a cost, not a capability.** The engine fetches Roblox's
//! document itself, about two seconds in and then about every two minutes, and
//! reverts every `DF*` key that document contains
//! (`client_settings::apply_overrides`). `flag_reapply` hands the engine the
//! document again, with these overrides merged, once each refresh has finished
//! (ADR-051), which is why a flag set here holds for the whole run.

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
    /// The engine worker-pool flags the chosen [`Performance`] mode asks for.
    ///
    /// A source of its own rather than folded into [`Source::Builtin`],
    /// because the two answer different questions and the report is read to
    /// find out why a flag has the value it has. `Builtin` means "Cordial
    /// always sets this"; this means "you chose a mode in Settings and it set
    /// this". Sitting immediately above `Builtin` and below every plugin, it
    /// is a default a plugin or the user may still overrule -- which is right
    /// for a mode whose tables nothing on this project's hardware has
    /// measured.
    Performance,
    /// The engine's scheduler target raised to a display above 60 Hz, which the
    /// engine does not follow by itself. Sits just above the built-in defaults
    /// and below every plugin and the user's file, so a FastFlags override of
    /// `DFIntTaskSchedulerTargetFps` always wins; Cordial offers no frame limit
    /// of its own and leaves the cap to Roblox's in-game Max Frame Rate.
    /// Kept apart from [`Source::Builtin`] because the rate is only known once
    /// the window is on an output, and the report should say where it came from.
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

/// Read a flat JSON object of flag -> value.
///
/// Roblox stores every setting as a string, so booleans and numbers are
/// converted rather than refused. Returns `None` when the file is absent, and
/// reports and skips when it is malformed: a typo should not stop the client.
///
/// **An `FLog`/`DFLog` override that appears to do nothing, or to silence a
/// channel, is not this conversion's fault.** Some channels are declared as a
/// bare number (`FLogNetwork = "7"`), others as a severity name
/// (`FLogAudio = "Info"`), and the engine's parser fails to *silent* on the wrong
/// shape. Check the shape first (`docs/analysis/flag-init.md` §22).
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

/// Resolve layers into one set of effective values.
///
/// `layers` is in precedence order, lowest first, so the user's layer goes last.
/// Everything a losing layer wanted is kept on the winner rather than discarded,
/// which is what makes the result explainable afterwards.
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

/// The user's overrides file, inside `profile_dir`.
///
/// `CORDIAL_FLAGS` still overrides it outright, which is how a one-off
/// experiment points at a file of its own. That override is global by nature —
/// it makes one file serve every profile — so it is a development switch, not a
/// supported arrangement.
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

/// Move a pre-existing global overrides file into `profile_dir`, once.
///
/// Same guard and the same reasoning as `profile::migrate_legacy_layout` and
/// `cordial_plugins::grants::migrate_legacy_into`: only when the old file
/// exists and the new one does not, so it can never overwrite overrides already
/// made in this profile. Moved rather than copied, and into whichever profile
/// first goes looking, because there is no record of which profile a global
/// file was meant for — it was meant for all of them, which is the thing being
/// fixed. In practice that is `default`, where ADR-012's migration lands
/// existing storage.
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

/// The **writable** plugin directory: where a plugin's own overrides live, one
/// subdirectory per plugin id. A plugin owns its file and nothing else writes
/// to it, so removing the plugin removes its flags.
///
/// This is the user's directory specifically, and the write path uses it
/// directly rather than searching — [`plugin_dirs`] is for *discovery*, and its
/// first entry is read-only.
pub fn plugin_dir() -> PathBuf {
    std::env::var_os("CORDIAL_PLUGIN_DIR").map(PathBuf::from).unwrap_or_else(|| data_dir().join("cordial/plugins"))
}

/// Where first-party plugins ship, read-only, installed alongside the binary.
///
/// Delegates to [`cordial_plugins::manifest::system_plugin_root`], which is now
/// the single definition: the settings window has to list built-in plugins
/// beside user ones, and it reaches `cordial-plugins` rather than this crate.
/// This wrapper stays so the two-tier search path below still reads as one
/// idea in one place.
pub fn system_plugin_dir() -> PathBuf {
    cordial_plugins::manifest::system_plugin_root()
}

/// Every directory plugins are discovered from, **system first**.
///
/// **A user plugin may not shadow a first-party one, deliberately**, against the
/// usual XDG convention: a first-party plugin ships a trusted opinion, and a
/// same-id directory in a writable location replacing it would be impersonation.
/// On a collision the system copy is used and the conflict is **reported by
/// name**; see [`collect`].
///
/// Disabling is separate: `cordial_plugins::enablement` records it per profile,
/// and [`collect`] skips a disabled plugin's layer.
pub fn plugin_dirs() -> Vec<PathBuf> {
    vec![system_plugin_dir(), plugin_dir()]
}

/// How large one plugin's own `flags.json` may grow.
///
/// Nothing here validates the *keys* a plugin sends — only Roblox's own C++
/// knows which FastFlag names are real, and an unrecognised one simply
/// resolves to nothing, harmlessly. The size cap exists for the reason
/// `settings.rs`'s does: an ordinary bug that keeps appending values must not
/// be able to fill a plugin's directory silently just because nothing else
/// was watching.
const MAX_PLUGIN_FLAGS_BYTES: usize = 256 * 1024;

/// Replace plugin `id`'s own `flags.json` with `values`: the effect behind
/// the `flags.write` capability (`plugin_host.rs`'s `dispatch`).
///
/// A whole-document replace, not a merge: the plugin is the only writer of its
/// file, and a merge would give it no way to withdraw a flag. Written to a
/// sibling file and renamed in, so a process killed mid-write leaves the previous,
/// valid document.
///
/// Takes effect at the **next launch only**: `collect` reads this layer before the
/// engine starts, which is why `flags.write` and `flags.write.dynamic` are two
/// capabilities (ADR-005).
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

/// Parse the text of a user flags document, the way [`read_layer`] would.
///
/// Delegates to [`cordial_plugins::flag_document::parse`], which is where the
/// format lives so that the settings window can use the identical rule --
/// the launcher does not depend on the runtime (ADR-055), so the window cannot
/// depend on this crate. That module's header has the argument in full; the
/// short version is that two implementations of "is this document valid" is
/// how a window comes to say "Saved 40 flags" about a file the client then
/// ignores.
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

/// Flags Cordial sets for itself, at the bottom of the stack.
///
/// **An `INFERRED` change does not go here.** A TextureManager2 deny taken from
/// another project's commit title was once a default and broke lobby rendering
/// for everybody (`docs/analysis/mocktail-backlog.md` T1). An inference belongs
/// behind a switch somebody chooses; add here only what was measured on this
/// project's own hardware.
///
/// ## The one entry, and why it is Cordial's rather than a plugin's
///
/// `FFlagUserLaunchedWithBloxstrap` is how a game finds out that the launcher it
/// is running under implements BloxstrapRPC
/// (`UserSettings():IsUserFeatureEnabled("UserLaunchedWithBloxstrap")`); a game
/// that gates on it prints no presence without it.
///
/// **It is not an engine flag**: the name is not in `libroblox.so`. The engine
/// takes names it does not define (`client_settings`'s call table).
///
/// It belongs here and not to `discord-presence` because the claim is about the
/// launcher: `bloxstrap_rpc` parses the protocol and `game_log` publishes
/// `cordial/game.presence` with no presence plugin involved.
///
/// **The name is a small lie**, a de-facto handshake named after the launcher that
/// invented it, and it lets a game tell it is running under a third-party
/// launcher, which is a fingerprinting signal. It is the lowest-precedence layer,
/// so `"FFlagUserLaunchedWithBloxstrap": "False"` in `flags.json` turns it off.
///
/// **INFERRED that it takes effect.** That a game's `IsUserFeatureEnabled` then
/// answers true has not been seen here; Bloxstrap's RPC test place is the
/// instrument.
const BUILTIN: &[(&str, &str)] = &[("FFlagUserLaunchedWithBloxstrap", "True")];

/// How hard to push the engine's own worker pools, as a choice rather than a
/// default.
///
/// The policy shape is adapted from mocktail's
/// `src/runtime/performance_policy.cc` (Apache-2.0; not its code). They are modes
/// for the reason [`BUILTIN`] gives.
///
/// **None of these are measured on this project's hardware yet.**
/// `FIntTaskSchedulerAutoThreadLimit` and `FIntTaskSchedulerThreadMin` did not
/// move CPU, but CPU is not what they are for and the frame rate was never
/// measured. So [`Performance::Balanced`] sets nothing and is the default.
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

/// The flags a mode asks for, given how many *physical* cores the machine has.
///
/// Physical rather than logical: on a hybrid part, sizing a render worker pool by
/// thread count spreads work onto cores that are slower per thread. An i7-13620H
/// is 6P+4E, ten physical cores and sixteen threads.
///
/// Pure, so the table can be tested without a machine to run it on.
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
            owned("FFlagGcInParallelWithRenderPrepare3", "True".into()),
            owned("DFIntSimMidPhaseContactPipelineBatchSize", "128".into()),
        ],
        Performance::Latency => vec![
            owned("DFIntSimMidPhaseContactPipelineBatchSize", "128".into()),
            owned("FIntTaskSchedulerThreadMin", "0".into()),
        ],
    }
}

/// The environment variable the shell sets to choose a [`Performance`] mode.
///
/// Named and passed the same way [`DEVICE_PROFILE_ENV`] and `CORDIAL_GRAPHICS`
/// are, and for the same reason all three are environment rather than a file:
/// `FInt`/`FFlag` overrides are read once during engine startup, so the mode
/// has to be settled before the process starts. `crates/cordial-shell`'s
/// `launch.rs` sets it, and omits it entirely for the default -- an absent
/// variable is what leaves a plugin room to have an opinion, which is the
/// argument that block already makes about `CORDIAL_GRAPHICS`.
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

/// Which mode is in force, from [`PERFORMANCE_ENV`].
///
/// An unparseable value is reported and treated as [`Performance::Balanced`]
/// rather than silently ignored, matching `graphics::resolve` and
/// [`device_profile`]: a switch that looks set and does nothing is the failure
/// this project keeps writing rules against.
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
///
/// **Until this existed, [`performance_flags`] had no callers at all** — the
/// table, its tests and its whole doc comment were in the tree and nothing
/// ever asked for a flag from it, so choosing a mode was not possible by any
/// route. That is the "control that reports success and does not act" shape
/// this codebase keeps finding in its own settings pages, one layer down.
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

/// `DFIntTaskSchedulerTargetFps` for a display above 60 Hz, and nothing
/// otherwise. There is no user-facing frame limit: the engine's own in-game Max
/// Frame Rate decides how fast it runs, and a power user who wants a fixed
/// target sets `DFIntTaskSchedulerTargetFps` in the FastFlags editor, which
/// beats this layer.
///
/// **This used to set nothing and the engine did not follow the display.**
/// On a 120 Hz output with `nativePassCurrentDisplayRefreshRate 120` in the log
/// (`refresh.rs`), a 2.742 client sat at 60; the engine takes the rate as
/// information, and its scheduler target is a separate flag. Above 60 the
/// target is now the rate itself; at 60 or below, or before the rate is known,
/// it is nothing.
pub fn display_refresh_flags(display_hz: Option<f32>) -> Vec<(String, String)> {
    match crate::refresh::target_fps_for(display_hz) {
        Some(fps) => vec![("DFIntTaskSchedulerTargetFps".to_string(), fps.to_string())],
        None => Vec::new(),
    }
}

/// The layer [`display_refresh_flags`] contributes. See [`collect`] for where it
/// sits: above Cordial's defaults, below plugins and the user's file.
fn display_refresh_layer() -> Layer {
    let values: BTreeMap<String, String> = display_refresh_flags(crate::refresh::announced()).into_iter().collect();
    Layer { source: Source::DisplayRefresh, values }
}

/// Physical cores, counted from the kernel's own topology.
///
/// `available_parallelism` reports threads, which is the wrong number here. Each
/// CPU's `topology/core_id` is unique per physical core within a package, so the
/// distinct (package, core) pairs are the count. Falls back to the thread count
/// when `sysfs` is unreadable, which is the only honest answer available then.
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
    Layer { source: Source::Builtin, values: BUILTIN.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
}

/// Every layer, in precedence order: Cordial's own defaults first so anything
/// can overrule them, then plugins (alphabetically, so the outcome does not
/// depend on directory iteration order), then the user.
pub fn collect() -> Vec<Layer> {
    // The move happens here because this is the one path every reader of the
    // user's overrides goes through, and the runtime has no single startup hook
    // that a launcher-started client and a hand-started one both pass. Once per
    // process: `collect` runs again for every `flags.list` a plugin makes, and
    // re-stating a file that has already moved on each of those is noise in a
    // log people read.
    static MIGRATED: std::sync::Once = std::sync::Once::new();
    MIGRATED.call_once(|| {
        migrate_legacy_user_file(&crate::profile::active());
    });

    let mut layers = vec![builtin_layer(), performance_layer(), display_refresh_layer()];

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
                tracing::warn!(
                    target: "plugins",
                    "ignoring {} because the id {id} is already \
                     provided by {} -- a user plugin may not replace a \
                     first-party one, only be disabled",
                    root.join(&id).display(),
                    kept.display()
                );
                continue;
            }
            seen.insert(id, root.clone());
        }
    }

    // A plugin switched off in Settings contributes no flags either. This was
    // the half the disable switch did not cover: `plugin_host::start_all`
    // consulted `enablement` and refused to spawn the process, while this
    // function went on reading the same plugin's `flags.json` and handing its
    // overrides to the engine -- so "off" meant "its code does not run, but its
    // opinions about the renderer still do". Nobody looking at the switch could
    // have guessed that, which makes it the same class of defect as a stub that
    // reports success.
    let profile = crate::profile::active();
    for (id, root) in seen {
        if !cordial_plugins::enablement::is_enabled(&profile, &id) {
            tracing::debug!(target: "plugins", "{id} is switched off; its flags.json is not read");
            continue;
        }
        let shipped = root.join(&id).join("flags.json");
        let path = if shipped.is_file() { shipped } else { plugin_dir().join(&id).join("flags.json") };
        if let Some(layer) = read_layer(&path, Source::Plugin(id)) {
            layers.push(layer);
        }
    }

    if let Some(layer) = read_layer(&user_path(), Source::User) {
        layers.push(layer);
    }
    layers
}

/// Which device Cordial claims to be when the engine asks: the Android tablet
/// identity, or the PC one an experiment wants to try.
///
/// mocktail presents `pc-windows-11` and stays connected where Cordial, as a
/// tablet, was disconnected with reason 304; that this is the cause is **not
/// established** (`docs/analysis/flag-init.md` §13), so it is a switch with a
/// control rather than a rewrite.
///
/// The `Cordial`-prefixed key rides this module's layering, and
/// `client_settings.rs::is_roblox_flag` filters it out before anything reaches
/// Roblox's settings document.
///
/// **The gap this does not close.** Nothing turns a resolved
/// `CordialDeviceProfile` into something `native/init_params.cpp` can see. Only
/// the environment variable [`DEVICE_PROFILE_ENV`] reaches the engine, read by
/// `native/init_params.cpp`. Wiring `flags.json` through belongs in
/// `crates/cordial-runtime/src/bin/load/`.
pub const DEVICE_PROFILE_KEY: &str = "CordialDeviceProfile";

/// The environment variable that actually reaches the engine today, read
/// directly by `native/init_params.cpp`. Named to match [`DEVICE_PROFILE_KEY`]
/// so the two are recognisably the same switch, not two different ones.
pub const DEVICE_PROFILE_ENV: &str = "CORDIAL_DEVICE_PROFILE";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceProfile {
    /// The bare Roblox app token and nothing else, the shape Sober sends —
    /// `RobloxApp/<version>(GlobalDist; Cordial)`, with no `Mozilla`, no
    /// WebKit clause, no platform words and no device block.
    ///
    /// **Not the default.** It is the only one of the three that does not claim
    /// a form factor Cordial has not got, and that is an argument rather than a
    /// measurement; the default stays `PcWindows11` until a frame rate says
    /// otherwise. See
    /// `native/init_params.cpp`'s `device_identity` for the measurement that
    /// says what each identity makes roblox.com serve, and for the
    /// `WebViewUserAgent` value it was copied from.
    RobloxApp,
    /// An Android tablet: `ROBLOX Android App … Tablet Hybrid()`, plus the
    /// device block, plus `InitParams.isTablet = true`.
    ///
    /// **The only identity that asserts a mobile form factor to the engine**,
    /// through `isTablet` — which is a field the engine reads, unlike the
    /// User-Agent, whose effect on graphics tiering nothing here has
    /// established. Reach for this one when mobile-tier defaults are what is
    /// actually wanted, and measure it.
    AndroidTablet,
    /// mocktail's identity, spelled `pc-windows-11` to match its own log line
    /// verbatim rather than a name invented here. **The default, since
    /// 2026-08-20.**
    ///
    /// Worth knowing before choosing it: roblox.com reads this one as
    /// `data-app-type="uwp"` — a Microsoft Store app, which Cordial is not.
    PcWindows11,
    /// The Quest build behind an OpenXR session: platform name `MetaOS`, no
    /// keyboard or mouse, the bare app token for a User-Agent. **The default
    /// under `cordial-run --guest-arm64`**, which sets
    /// [`DEVICE_PROFILE_ENV`] to it unless it is already set; under the PC
    /// identity the engine was told it ran on Windows beside `isVrDevice`,
    /// and games asking `UserInputService.VREnabled` got false.
    MetaQuest,
}

impl DeviceProfile {
    pub fn parse(text: &str) -> Option<DeviceProfile> {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "pc" | "pc-windows-11" | "windows" | "windows-11" => Some(DeviceProfile::PcWindows11),
            "roblox-app" | "app" | "roblox" => Some(DeviceProfile::RobloxApp),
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
    /// **`PcWindows11` since 2026-08-20**, `AndroidTablet` before that.
    ///
    /// `RobloxApp` was added on 2026-08-22 and deliberately did **not** take
    /// the default with it: a user had already reported a tablet identity
    /// breaking PC features, and nothing has measured what the bare token does
    /// to a frame rate.
    ///
    /// This must stay in step with `device_identity()` in
    /// `native/init_params.cpp`, which is the one that actually reaches the
    /// engine -- see [`DEVICE_PROFILE_KEY`] for why the flag layer does not.
    /// Two defaults that disagree is the same drift `cordial_build_user_agent`
    /// exists to prevent, and it would be invisible: this side would report one
    /// identity in the log while the engine sent the other.
    fn default() -> Self {
        DeviceProfile::PcWindows11
    }
}

/// What the flag layers say about [`DEVICE_PROFILE_KEY`], if anything.
///
/// Split from [`device_profile`] so a test can supply a resolved map directly
/// rather than writing through the filesystem, matching how this file's other
/// tests exercise `resolve` on synthetic layers.
fn device_profile_from_resolved(resolved: &BTreeMap<String, Resolved>) -> Option<DeviceProfile> {
    resolved.get(DEVICE_PROFILE_KEY).and_then(|r| DeviceProfile::parse(&r.value))
}

/// Resolve which device identity is in force.
///
/// The environment variable wins, because it is the one thing that reliably
/// reaches `native/init_params.cpp` today (see [`DEVICE_PROFILE_KEY`]'s
/// doc for why the flag-layer path does not, yet) — checking it first rather
/// than only in C++ means a caller in this crate gets the same answer the
/// engine will. An unparseable value is reported and treated as the default
/// rather than silently ignored, matching `graphics::resolve`'s reasoning: a
/// switch that looks set but does nothing is the failure this exists to
/// avoid.
pub fn device_profile() -> DeviceProfile {
    if let Ok(text) = std::env::var(DEVICE_PROFILE_ENV) {
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            match DeviceProfile::parse(trimmed) {
                Some(p) => return p,
                None => {
                    // The wording and the fallback both match
                    // `native/init_params.cpp`'s `device_identity` exactly.
                    // They used to disagree -- this side fell back to
                    // android-tablet while the C++ fell back to the PC
                    // identity -- so a misspelt value produced a client whose
                    // own log named one identity while the engine was sent
                    // another. Both now name pc-windows-11 and both mean it.
                    tracing::warn!(
                        target: "flags",
                        "{DEVICE_PROFILE_ENV}={text:?} is not a device profile; \
                         using pc-windows-11. Known: roblox-app, android-tablet, \
                         pc-windows-11, meta-quest"
                    );
                    return DeviceProfile::PcWindows11;
                }
            }
        }
    }
    device_profile_from_resolved(&resolve(collect())).unwrap_or_default()
}

/// Report what was resolved, naming every conflict.
///
/// Printed rather than silent because a flag doing nothing — because something
/// else set it — is otherwise indistinguishable from a flag that had no effect.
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

    /// **Cordial tells games it speaks BloxstrapRPC, and the user can retract
    /// it.** Both halves matter. Without the flag a game that gates its
    /// presence output on it prints nothing and the whole BloxstrapRPC reader
    /// idles; and because the claim is a fingerprinting signal -- a game can
    /// tell it is under a third-party launcher -- somebody who does not want
    /// to make it must be able to say so, which works only if this sits in the
    /// lowest-precedence layer.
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

    /// **What the editor writes, the loader reads back identically.**
    ///
    /// The one test that has to live here rather than beside the parser in
    /// `cordial_plugins::flag_document`: it spans both crates. The window
    /// validates and writes through that module; the client reads through
    /// `read_layer` in this one. Nothing else asserts that those two agree,
    /// and them disagreeing is the failure the shared module exists to stop --
    /// a page that says "Saved 40 flags" about a file the client then reports
    /// as malformed and ignores.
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

    /// `read_layer` must not prefer one value shape over another: an `FLog`
    /// channel's own type, bare number or severity name, is not something
    /// this function can see (see its doc comment). A bare digit and a
    /// severity name written as a JSON string both have to survive
    /// unchanged, or a future "helpful" normalisation could reintroduce
    /// exactly the confusion `docs/analysis/flag-init.md` §22 records.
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
        // client_settings.rs's `is_roblox_flag` keeps this out of Roblox's
        // settings document by checking exactly this prefix. If this constant
        // ever drifted from "Cordial", the key would silently start reaching
        // the engine's own FastFlag document instead of staying Cordial's.
        assert!(DEVICE_PROFILE_KEY.starts_with("Cordial"));
    }

    #[test]
    fn device_profile_parses_every_spelling_and_nothing_else() {
        // The empty string means "the default", and the default is the PC
        // identity -- this used to assert the tablet, which was the drift
        // against `native/init_params.cpp` that the same change fixed.
        assert_eq!(DeviceProfile::parse(""), Some(DeviceProfile::PcWindows11));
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
        // `native/init_params.cpp`'s `device_identity` returns PcWindows11 for
        // an absent `CORDIAL_DEVICE_PROFILE`, and this side must agree or the
        // client's own log names one identity while the engine is sent
        // another -- which is exactly what happened for unrecognised values
        // until 2026-08-22.
        assert_eq!(DeviceProfile::default(), DeviceProfile::PcWindows11);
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
    fn the_environment_variable_is_the_one_that_actually_reaches_the_engine_today() {
        // Mutex'd for the same reason `scratch` is: env vars are process-wide
        // and cargo runs tests in parallel threads of the one process. Only
        // the set-variable cases are exercised here — with it unset,
        // `device_profile` falls through to `collect()`, which reads real
        // profile directories; that fallthrough is already covered without
        // touching the filesystem by `device_profile_from_resolved` above, so
        // this test never needs to depend on what happens to be on disk.
        let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());

        std::env::set_var(DEVICE_PROFILE_ENV, "pc-windows-11");
        assert_eq!(device_profile(), DeviceProfile::PcWindows11);

        std::env::set_var(DEVICE_PROFILE_ENV, "roblox-app");
        assert_eq!(device_profile(), DeviceProfile::RobloxApp);

        // An unparseable value falls back to the **default**, which is what
        // the C++ does. It used to fall back to the tablet here while
        // `device_identity` fell back to the PC identity, so `amiga-500`
        // produced a client whose log and whose engine disagreed.
        std::env::set_var(DEVICE_PROFILE_ENV, "amiga-500");
        assert_eq!(device_profile(), DeviceProfile::PcWindows11);

        std::env::remove_var(DEVICE_PROFILE_ENV);
    }

    /// `XDG_CONFIG_HOME`, `CORDIAL_FLAGS` and `CORDIAL_PLUGIN_DIR` are
    /// process-wide, and cargo runs these in parallel threads of one process.
    /// Same reasoning as `profile`'s own test mutex, which records that the
    /// unserialised version passed anyway on its first run.
    ///
    /// `pub(crate)` so `plugin_host.rs`'s tests can take the same lock before
    /// touching `CORDIAL_PLUGIN_DIR` themselves — two module-local mutexes
    /// guarding one process-wide variable would not actually exclude each
    /// other, which is the flake this is written to avoid rather than repeat.
    pub(crate) static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

    // `pub(crate)` so `display_refresh_tests` (this file, below) can share the
    // same scratch-and-lock helper rather than a second copy of it -- the same
    // reasoning `ENV`'s own `pub(crate)` already gives for `plugin_host.rs`.
    pub(crate) fn scratch(tag: &str) -> (PathBuf, std::sync::MutexGuard<'static, ()>) {
        let guard = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let root = std::env::temp_dir().join(format!("cordial-flags-test-{tag}"));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        std::env::remove_var("CORDIAL_FLAGS");
        std::env::set_var("XDG_CONFIG_HOME", root.join("config"));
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
        std::env::set_var("CORDIAL_PLUGIN_DIR", &root);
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

    /// A user plugin may not take an id a first-party plugin already provides.
    ///
    /// The failure guarded here is not a wrong flag value; it is a plugin the
    /// user did not install answering as one they trust. Cordial ships the
    /// web-view interceptor that decides a Studio link means the software
    /// centre, and a same-id directory in a writable location must not become
    /// that. Disabling a first-party plugin stays a separate, legitimate thing.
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
        // A pool sized zero would ask the engine for no threads at all, which
        // is a worse failure than a small pool. Every *sized* pool therefore
        // floors at one.
        //
        // `FIntTaskSchedulerThreadMin` is exempt and its zero is deliberate:
        // it is a floor rather than a size, and zero means "no floor, let the
        // scheduler decide", which is what mocktail's throughput policy sets.
        // This test asserted otherwise on its first run and was wrong -- the
        // distinction between a pool size and a pool floor is exactly the kind
        // of thing a copied table loses.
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
            assert!(display_refresh_flags(hz).is_empty(), "{hz:?}");
        }
    }

    #[test]
    fn above_60_hz_the_target_is_the_display_rate() {
        let v = |hz| display_refresh_flags(Some(hz));
        let want = |n: &str| vec![("DFIntTaskSchedulerTargetFps".to_string(), n.to_string())];
        assert_eq!(v(120.0), want("120"));
        assert_eq!(v(143.98), want("144"));
    }

    #[test]
    fn the_removed_environment_variable_is_ignored() {
        let (root, _g) = super::tests::scratch("display-refresh-ignores-env");
        std::env::set_var("CORDIAL_PROFILE_ROOT", &root);
        std::env::set_var("CORDIAL_FRAME_RATE_LIMIT", "30");
        let resolved = resolve(collect());
        assert_ne!(
            resolved.get("DFIntTaskSchedulerTargetFps").map(|r| r.value.as_str()),
            Some("30"),
            "an old launcher's variable must not cap the engine"
        );
        std::env::remove_var("CORDIAL_FRAME_RATE_LIMIT");
        std::env::remove_var("CORDIAL_PROFILE_ROOT");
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
