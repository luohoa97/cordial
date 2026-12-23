//! `GameActivity.bootstrapTheApp()`: delivering the client settings and the flag
//! names to the engine.

use cordial_linker_sys as linker;

use crate::activity::EngineDirs;
use crate::args::Options;

const INIT_SETTINGS: &str = "Java_com_roblox_engine_jni_NativeGLInterface_nativeInitClientSettings";
const POST_SETTINGS: &str =
    "Java_com_roblox_engine_jni_NativeGLInterface_nativePostClientSettingsLoadedInitialization3";
const INIT_FLAGS: &str = "Java_com_roblox_client_flags_FlagJniInterface_nativeInitializeNativeFlags";
const PRELOAD_OVERRIDES: &str = "Java_com_roblox_client_startup_MainGameActivity_nativePreloadFlagOverrides";
const FLAG_NAMES: &str = include_str!("../../native-flag-names.txt");

/// `CORDIAL_EARLY_SETTINGS` or `CORDIAL_NO_BOOTSTRAP`: deliver the client settings
/// before `initializeNativeCode`, from whose thread the engine reports its flags
/// verdict. Skipped by default because `bootstrapTheApp` delivers them, and each
/// delivery registers another flag provider.
pub(crate) fn deliver_settings_early(opt: &Options, lib: linker::Library) {
    let wanted = (std::env::var_os("CORDIAL_NO_BOOTSTRAP").is_some()
        || std::env::var_os("CORDIAL_EARLY_SETTINGS").is_some())
        && std::env::var_os("CORDIAL_LATE_SETTINGS").is_none();
    if !wanted {
        return;
    }
    let Some(f) = lib.symbol(INIT_SETTINGS) else { return };
    let settings = cordial_runtime::client_settings::load(opt.client_settings.as_deref()).unwrap_or_default();
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    match unsafe { linker::game_activity::init_client_settings(f, &settings, "", "") } {
        Ok(code) => {
            tracing::debug!(target: "flags", "early client settings ({} bytes) -> {code}", settings.len())
        }
        Err(e) => tracing::warn!(target: "flags", "early client settings failed: {e}"),
    }

    // `CORDIAL_SETTLE_MS=5000` puts seconds between the settings and the verdict,
    // which otherwise arrive milliseconds apart.
    if let Some(ms) = std::env::var("CORDIAL_SETTLE_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
        tracing::info!(target: "startup", "settling for {ms} ms before initializeNativeCode");
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

/// Install what the engine gets when it calls `bootstrapTheApp`.
///
/// `initializeNativeCode` makes that call and reads the flags verdict right after
/// it, so it has to be in place before. `CORDIAL_NO_BOOTSTRAP=1` leaves nothing
/// behind the hook, as a control; `CORDIAL_LATE_SETTINGS=1` moves the delivery to
/// after the app bridge (docs/analysis/flag-init.md §45.4, §46).
///
/// Returns whether it was installed.
pub(crate) fn install(opt: &Options, lib: linker::Library, dirs: &EngineDirs) -> bool {
    let cache = &dirs.cache;
    let native = |name: &str| lib.symbol(name).map_or(0, |p| p as usize);
    let late = std::env::var_os("CORDIAL_LATE_SETTINGS").is_some();
    // `wait_for_settings_delivery` needs to know whether `run_bootstrap` will ever
    // set `SETTINGS_DELIVERED`, and this is exactly that condition.
    let bootstrap_installed = std::env::var_os("CORDIAL_NO_BOOTSTRAP").is_none() && !late;
    if bootstrap_installed {
        // One call, because the document and its source come from the same read.
        let (settings_body, settings_source) =
            cordial_runtime::client_settings::load_reporting(opt.client_settings.as_deref());
        let plan = BootstrapPlan {
            settings_native: native(INIT_SETTINGS),
            post_native: native(POST_SETTINGS),
            flags_native: native(INIT_FLAGS),
            preload_native: native(PRELOAD_OVERRIDES),
            cached_native: native(
                "Java_com_roblox_engine_jni_NativeGLInterface_nativeInitClientSettingsCachedCompressed",
            ),
            library: cordial_update::engine::library_in(std::path::Path::new(&opt.lib_dir)).display().to_string(),
            cache_file: format!("{cache}/cache/flag_cache.dat"),
            settings: settings_body.unwrap_or_default(),
            settings_source: settings_source.to_string(),
            flag_names: FLAG_NAMES.to_string(),
        };
        let _ = BOOTSTRAP.set(plan);
        linker::game_activity::set_bootstrap(Some(run_bootstrap));
        tracing::debug!(target: "startup", "bootstrapTheApp installed");
    } else {
        tracing::info!(target: "startup", "bootstrapTheApp NOT installed (CORDIAL_NO_BOOTSTRAP)");
    }
    bootstrap_installed
}

/// Whether the settings and flags have been, or will be, delivered by
/// `run_bootstrap`. Delivering them twice registers a second flag provider, which
/// the real client never does.
pub(crate) fn already_delivered() -> bool {
    let already =
        BOOTSTRAP_RAN.load(std::sync::atomic::Ordering::SeqCst) || std::env::var_os("CORDIAL_LATE_SETTINGS").is_some();
    if already {
        tracing::debug!(target: "flags", "settings and flags already delivered by bootstrapTheApp");
    }
    already
}

/// Deliver the client settings and make the post call from this thread, for a launch
/// on which `bootstrapTheApp` did not run. Before the flag names: the engine reports
/// its flags verdict once, early.
///
/// The app fetches this document, not the engine. The code the native returns is a
/// better signal than `onFlagsLoaded` or `onFlagsFailed`, which come from an
/// unrelated asynchronous path.
pub(crate) fn deliver_settings_now(opt: &Options, lib: linker::Library) {
    if let Some(f) = lib.symbol(INIT_SETTINGS) {
        // Cached on disk, so a repeat launch is not a repeat request.
        let settings = cordial_runtime::client_settings::load(opt.client_settings.as_deref()).unwrap_or_default();
        tracing::info!(
            target: "flags",
            "client settings: {} bytes",
            settings.len()
        );
        // The descriptor is `(String,String,String)I`. `CORDIAL_CS_POS` puts the
        // document in another place than the first.
        let pos = std::env::var("CORDIAL_CS_POS").ok().and_then(|v| v.parse::<u8>().ok()).unwrap_or(0);
        let (a, b, c) = match pos {
            1 => ("", settings.as_str(), ""),
            2 => ("", "", settings.as_str()),
            // The document goes first; 0 comes back. See client_settings.rs.
            _ => (settings.as_str(), "", ""),
        };
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::init_client_settings(f, a, b, c) } {
            Ok(code) => tracing::info!(
                target: "flags",
                "nativeInitClientSettings -> {code}"
            ),
            Err(e) => tracing::error!(
                target: "flags",
                "nativeInitClientSettings failed: {e}"
            ),
        }
    }
    // Only after the settings have been accepted: without them this crashes inside
    // the engine (docs/analysis/flag-init.md).
    if let Some(f) = lib.symbol(POST_SETTINGS) {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::post_client_settings_loaded(f) } {
            Ok(()) => tracing::debug!(
                target: "startup",
                "postClientSettingsLoadedInitialization3 ok"
            ),
            Err(e) => tracing::warn!(
                target: "startup",
                "postClientSettingsLoadedInitialization3 failed: {e}"
            ),
        }
    }
}

/// `CORDIAL_FLOG_PROBE=Name,Name`: read each `FLog<Name>` back through
/// `nativeGetFInt`. The sentinel separates "set to 0" from "not a registered flag",
/// which the engine's log cannot do (docs/analysis/flag-init.md §22).
pub(crate) fn probe_flags(lib: linker::Library) {
    if let (Some(probe), Some(f)) = (
        std::env::var("CORDIAL_FLOG_PROBE").ok(),
        lib.symbol("Java_com_roblox_client_flags_FlagJniInterface_nativeGetFInt"),
    ) {
        const ABSENT: i32 = -424242;
        for name in probe.split(',').filter(|n| !n.is_empty()) {
            let full = if name.starts_with("FLog")
                || name.starts_with("DFLog")
                || name.starts_with("FInt")
                || name.starts_with("DFInt")
            {
                name.to_string()
            } else {
                format!("FLog{name}")
            };
            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            match unsafe { linker::game_activity::get_fint(f, &full, ABSENT) } {
                Ok(v) if v == ABSENT => {
                    tracing::info!(target: "flags", "flog probe: {full} = <not a registered flag>")
                }
                Ok(v) => {
                    tracing::info!(target: "flags", "flog probe: {full} = {v}")
                }
                Err(e) => {
                    tracing::warn!(target: "flags", "flog probe: {full} failed: {e}")
                }
            }
        }
    }
}

/// Tell the engine which flags to resolve. It reports `onFlagsFailed` without this.
pub(crate) fn send_flag_names(opt: &Options, lib: linker::Library) {
    let Some(f) = lib.symbol(INIT_FLAGS) else { return };
    // Flag names and not the settings document: the engine loads the values itself.
    // The real client always passes such a list (docs/traces/README.md). A
    // `--client-settings` file replaces it.
    let settings = opt
        .client_settings
        .as_deref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_else(|| FLAG_NAMES.to_string());
    tracing::debug!(
        target: "flags",
        "flag names: {}",
        settings.lines().filter(|l| !l.trim().is_empty()).count()
    );
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    match unsafe { linker::game_activity::init_flags(f, &settings) } {
        Ok(()) => tracing::debug!(target: "flags", "flags initialised"),
        Err(e) => tracing::warn!(target: "flags", "flag init failed: {e}"),
    }
}

/// `--flag-overrides`: hand the file's JSON to `nativePreloadFlagOverrides`. A
/// diagnostic for comparing payload shapes.
pub(crate) fn preload_flag_overrides(opt: &Options, lib: linker::Library) {
    let Some(json) = opt.flag_overrides.as_deref() else { return };
    // Already the file's contents, read when the arguments were parsed, not a path.
    let Some(f) = lib.symbol(PRELOAD_OVERRIDES) else {
        tracing::warn!(target: "flags", "nativePreloadFlagOverrides not exported");
        return;
    };
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    match unsafe { linker::game_activity::preload_flag_overrides(f, json) } {
        Ok(()) => tracing::info!(
            target: "flags",
            "flag overrides preloaded ({} bytes)",
            json.len()
        ),
        Err(e) => tracing::warn!(
            target: "flags",
            "nativePreloadFlagOverrides failed: {e}"
        ),
    }
}

/// Have the engine read the flag defaults it has on disk. Nothing on Android's
/// `ActivityNativeMain` chain makes this call.
pub(crate) fn read_local_flags(lib: linker::Library) {
    if let Some(f) = lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_readLocalFlags") {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::read_local_flags(f) } {
            Ok(()) => tracing::debug!(target: "flags", "local flags read"),
            Err(e) => tracing::warn!(target: "flags", "readLocalFlags failed: {e}"),
        }
    }
}

/// What `GameActivity.bootstrapTheApp()` runs.
///
/// On Android this is Kotlin: the app fetches its client settings and its flags and
/// hands both to the engine, which asks for them from inside `initializeNativeCode`.
/// Cordial is the host application, so it does the same.
///
/// Addresses rather than anything borrowed, because the callback crosses into C++
/// and back on the engine's own thread.
struct BootstrapPlan {
    settings_native: usize,
    post_native: usize,
    flags_native: usize,
    /// `MainGameActivity.nativePreloadFlagOverrides(String)V`, for `CORDIAL_PRELOAD`:
    /// the engine's `getFlags` consumes preloaded overrides, so they have to arrive
    /// with the settings to be tried at all.
    preload_native: usize,
    /// `nativeInitClientSettingsCachedCompressed`, and the `flag_cache.dat` it is
    /// fed with `CORDIAL_CACHED_SETTINGS`.
    cached_native: usize,
    cache_file: String,
    settings: String,
    /// Where `settings` came from, or why it is empty; see `client_settings::Source`.
    settings_source: String,
    flag_names: String,
    /// The engine object the natives came from, for the command a report about a
    /// missing one is asked to run.
    library: String,
}

static BOOTSTRAP: std::sync::OnceLock<BootstrapPlan> = std::sync::OnceLock::new();
static BOOTSTRAP_RAN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set once `run_bootstrap` has finished its attempt at `nativeInitClientSettings`,
/// whether delivered, refused or not exported. [`wait_for_settings_delivery`] blocks
/// on it.
static SETTINGS_DELIVERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Block until `run_bootstrap` has delivered the client settings or given up, so
/// that the natives called next cannot run ahead of the engine having its flags.
///
/// `bootstrapTheApp` runs on the engine's own thread, concurrently with this one.
/// Without this wait a launch with a warm settings cache can reach
/// `nativeSetBaseDataDirectories` first, and the engine aborts with "Can't initialize
/// the TaskScheduler before flags have been loaded" (#44, #28, #38).
///
/// Bounded, because a libroblox.so may never call `bootstrapTheApp` back.
pub(crate) fn wait_for_settings_delivery(bootstrap_installed: bool) {
    if !bootstrap_installed {
        return;
    }
    let start = std::time::Instant::now();
    let timeout = std::time::Duration::from_secs(5);
    while !SETTINGS_DELIVERED.load(std::sync::atomic::Ordering::SeqCst) {
        if start.elapsed() > timeout {
            // Said rather than silently passed over: this is the state the function exists
            // to prevent.
            tracing::debug!(
                target: "startup",
                "bootstrapTheApp: still no client settings after {timeout:?}; \
                 continuing without having waited for them"
            );
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}

/// `nativeGameGlobalInit` and `nativeUpdateAdapterInit`, the pair the engine wants
/// before the app bridge. `when` says in the log which position a run used.
pub(crate) fn call_globals(lib: &linker::Library, when: &str) {
    // A control, not a setting: whether calling the pair at all is what produces
    // the flags verdict (docs/analysis/flag-init.md §9).
    if std::env::var_os("CORDIAL_NO_GLOBAL_INIT").is_some() {
        tracing::info!(target: "startup", "globals NOT called ({when}, CORDIAL_NO_GLOBAL_INIT)");
        return;
    }
    for name in [
        "Java_com_roblox_engine_jni_NativeGLInterface_nativeGameGlobalInit",
        "Java_com_roblox_engine_jni_NativeGLInterface_nativeUpdateAdapterInit",
    ] {
        let short = name.rsplit('_').next().unwrap_or(name);
        match lib.symbol(name) {
            None => tracing::warn!(target: "startup", "{name} not exported"),
            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            Some(f) => match unsafe { linker::game_activity::appbridge_call_bare(f) } {
                Ok(()) => tracing::debug!(target: "startup", "{short} ok ({when})"),
                Err(e) => tracing::warn!(target: "startup", "{short} failed ({when}): {e}"),
            },
        }
    }
}

/// Deliver settings and flags, from inside the engine's own bootstrap call.
///
/// Logs rather than returning a result because the caller is the engine.
pub(crate) extern "C" fn run_bootstrap() {
    let Some(plan) = BOOTSTRAP.get() else {
        tracing::debug!(target: "startup", "bootstrapTheApp: nothing planned");
        return;
    };
    // The engine calls `bootstrapTheApp` twice per launch, and each delivery
    // registers a flag provider. Sober registers one.
    if BOOTSTRAP_RAN.swap(true, std::sync::atomic::Ordering::SeqCst) {
        tracing::debug!(target: "startup", "bootstrapTheApp: already delivered");
        return;
    }
    tracing::debug!(target: "startup", "bootstrapTheApp: delivering settings and flags");

    // EXPERIMENTAL, off by default, and first because the engine reads preloaded
    // overrides inside `getFlags`. `CORDIAL_PRELOAD=doc` sends the settings
    // document, `=flat` its bare map and `=empty` sends `{}`.
    if plan.preload_native != 0 {
        if let Ok(shape) = std::env::var("CORDIAL_PRELOAD") {
            let body = match shape.as_str() {
                "empty" => "{}".to_string(),
                "flat" => plan
                    .settings
                    .find("\"applicationSettings\"")
                    .and_then(|_| plan.settings.find('{').map(|_| ()))
                    .map(|()| {
                        // Strips the one wrapper key textually: the document is 1.2 MB and this is a
                        // diagnostic.
                        let open = plan.settings.find(':').map(|i| i + 1).unwrap_or(0);
                        let inner = plan.settings[open..].trim();
                        // One brace, the wrapper's. The others close the settings.
                        inner.strip_suffix('}').unwrap_or(inner).trim_end().to_string()
                    })
                    .unwrap_or_else(|| plan.settings.clone()),
                _ => plan.settings.clone(),
            };
            // SAFETY: `plan.preload_native as *mut std::ffi:...` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            match unsafe {
                linker::game_activity::preload_flag_overrides(plan.preload_native as *mut std::ffi::c_void, &body)
            } {
                Ok(()) => tracing::debug!(
                    target: "flags",
                    "nativePreloadFlagOverrides ok ({shape}, {} bytes)",
                    body.len()
                ),
                Err(e) => tracing::warn!(target: "flags", "nativePreloadFlagOverrides failed: {e}"),
            }
        }
    }
    // EXPERIMENTAL, off by default. `CORDIAL_CACHED_SETTINGS=1` hands the engine
    // back its own compressed flag cache before the plain document
    // (docs/analysis/flag-init.md).
    if plan.cached_native != 0 && std::env::var_os("CORDIAL_CACHED_SETTINGS").is_some() {
        match std::fs::read(&plan.cache_file) {
            Err(e) => tracing::debug!(target: "flags", "cached settings: no {} ({e})", plan.cache_file),
            Ok(bytes) => {
                let when = std::fs::metadata(&plan.cache_file)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_millis() as i64);
                // What the three strings and the boolean mean is not known, so
                // `CORDIAL_CACHED_ARGS=a,b,c`, `CORDIAL_CACHED_FLAG=0` and
                // `CORDIAL_CACHED_WHEN=0` sweep them. The result code is the only signal; empty
                // strings, true and the mtime return 3.
                let args = std::env::var("CORDIAL_CACHED_ARGS").unwrap_or_default();
                let mut it = args.split(',');
                let (a1, a2, a3) = (it.next().unwrap_or(""), it.next().unwrap_or(""), it.next().unwrap_or(""));
                let flag = std::env::var("CORDIAL_CACHED_FLAG").map_or(true, |v| v != "0");
                let when =
                    std::env::var("CORDIAL_CACHED_WHEN").ok().and_then(|v| v.parse::<i64>().ok()).unwrap_or(when);
                // SAFETY: `plan.cached_native as *mut std::ffi::...` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                match unsafe {
                    linker::game_activity::init_client_settings_cached_compressed(
                        plan.cached_native as *mut std::ffi::c_void,
                        &bytes,
                        a1,
                        a2,
                        a3,
                        when,
                        flag,
                    )
                } {
                    Ok(code) => tracing::debug!(
                        target: "flags",
                        "nativeInitClientSettingsCachedCompressed ({} bytes, [{a1}|{a2}|{a3}], when {when}, flag {flag}) -> {code}",
                        bytes.len()
                    ),
                    Err(e) => tracing::warn!(target: "flags", "cached settings failed: {e}"),
                }
            }
        }
    }

    // Tells a bad `--client-settings` path, a fetch that never connected and one
    // that was refused apart (#21).
    tracing::info!(
        target: "flags",
        "client settings: {} bytes ({})",
        plan.settings.len(),
        plan.settings_source
    );
    // A native this build does not export has to be announced: the engine aborts a
    // few milliseconds later with nothing in the log to say why
    // (docs/analysis/flag-init.md §53).
    if plan.settings_native == 0 {
        tracing::error!(
            target: "flags",
            "nativeInitClientSettings is NOT EXPORTED by this libroblox.so, so its \
             flags cannot be delivered and the engine will abort with \"Can't initialize \
             the TaskScheduler before flags have been loaded\". This is a Roblox build \
             Cordial does not know how to start."
        );
        // Roblox renaming a JNI method or moving it to another class is the ordinary
        // reason a name stops resolving, and this command shows the new one.
        tracing::error!(
            target: "flags",
            "please report this line, the engine version above, and the output of:\n\
             \x20   readelf --dyn-syms -W {} | grep -i initclientsettings",
            plan.library
        );
        // Nothing is coming, so `wait_for_settings_delivery` must not sit out its
        // timeout on every launch of this build.
        SETTINGS_DELIVERED.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    if plan.settings_native != 0 {
        // SAFETY: `plan.settings_native as *mut std::ffi...` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe {
            linker::game_activity::init_client_settings(
                plan.settings_native as *mut std::ffi::c_void,
                &plan.settings,
                "",
                "",
            )
        } {
            Ok(code) => tracing::info!(target: "flags", "nativeInitClientSettings -> {code}"),
            Err(e) => tracing::error!(target: "flags", "nativeInitClientSettings failed: {e}"),
        }
        // The delivery attempt is over, one way or the other -- this is the
        // signal `wait_for_settings_delivery` blocks on.
        SETTINGS_DELIVERED.store(true, std::sync::atomic::Ordering::SeqCst);

        // Keep the profile's flag overrides in force after the engine's own settings
        // refresh, which puts every `DF*` override back to Roblox's value (ADR-051).
        // Started after the call above, which is the first apply the worker's timing
        // runs from. It calls from its own thread. `CORDIAL_NO_FLAG_REDELIVERY=1` is
        // the control.
        {
            let native = plan.settings_native;
            cordial_runtime::flag_reapply::start(cordial_runtime::flag_reapply::Hooks {
                call: Box::new(move |settings| {
                    // SAFETY: `native` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                    unsafe {
                        linker::game_activity::init_client_settings(native as *mut std::ffi::c_void, settings, "", "")
                    }
                }),
                document: Box::new(cordial_runtime::client_settings::reapply_document),
            });
        }
    }
    // Off by default because it costs a subsystem: with this early post made,
    // `IxpStorageManager` never runs (docs/analysis/flag-init.md). The late post in
    // `late_post.rs` is the one that counts. `CORDIAL_EARLY_POST=1` restores this
    // one for bisecting.
    if plan.post_native != 0 && std::env::var_os("CORDIAL_EARLY_POST").is_some() {
        // SAFETY: `plan.post_native as *mut std::ffi::c_...` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::post_client_settings_loaded(plan.post_native as *mut std::ffi::c_void) } {
            Ok(()) => tracing::debug!(target: "startup", "postClientSettingsLoadedInitialization3 ok"),
            Err(e) => tracing::warn!(target: "startup", "postClientSettingsLoadedInitialization3 failed: {e}"),
        }
    }
    if plan.flags_native == 0 {
        // Not fatal, since the settings are what the engine asserts on, but such a build
        // has a different flag surface from the one Cordial was written against.
        tracing::warn!(target: "flags", "nativeInitializeNativeFlags is not exported by this build; no flag names sent");
    }
    if plan.flags_native != 0 {
        // SAFETY: `plan.flags_native as *mut std::ffi::c...` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::init_flags(plan.flags_native as *mut std::ffi::c_void, &plan.flag_names) }
        {
            Ok(()) => tracing::debug!(target: "flags", "flags initialised"),
            Err(e) => tracing::warn!(target: "flags", "flag init failed: {e}"),
        }
    }
}
