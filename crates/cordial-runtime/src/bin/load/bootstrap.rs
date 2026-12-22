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

// Client settings before initializeNativeCode.
// The engine's flags verdict is reported from a thread
// that initializeNativeCode starts, and it was arriving
// before any later delivery could possibly matter --
// every ordering tried downstream of this point still
// lost the race, because the decision had already been
// made. This is the last position that is actually
// earlier than the decision.
// Skipped when `bootstrapTheApp` is going to do the
// delivery, which is the default. Both running meant the
// engine registered a flag provider per call: Cordial
// logged `Registered Flag Provider ID from Java:` 0, 1
// and 2 on one launch where Sober logs 0 and nothing
// else. Whether repeated registration is harmful is not
// established, but matching the real client costs
// nothing and an unnecessary difference on the path
// being investigated is worth removing.
pub(crate) fn deliver_settings_early(opt: &Options, lib: linker::Library) {
    // `CORDIAL_EARLY_SETTINGS=1` decouples this from
    // the bootstrap switch, which is a combination
    // nobody has run.
    //
    // The early call was added because the first
    // `flags FAILED` was seen arriving before
    // `nativeInitClientSettings` had been called at
    // all — the settings were being delivered after
    // the decision they were meant to inform. But it
    // was wired behind `CORDIAL_NO_BOOTSTRAP`, so
    // "settings before `initializeNativeCode`" and
    // "no bootstrap" have only ever been true together,
    // and the useful half has never been tested alone.
    //
    // §12 measured the verdict being reached inside
    // `initializeNativeCode`, before any settings call.
    // If the engine wants its flags already present when
    // that runs, this is the shape of the fix and the
    // coupling is why it looked like it had been ruled
    // out. Off by default: it is an experiment, and
    // shipping an inference as a default is a mistake
    // this file has made once already.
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

    // `CORDIAL_SETTLE_MS=5000` holds here before
    // `initializeNativeCode` runs.
    //
    // This exists to kill a hypothesis rather than to
    // ship: the flags verdict arrives 4-6 ms after the
    // engine calls `bootstrapTheApp`, and every reading
    // of that as "the verdict outran the settings"
    // survived because the two were always milliseconds
    // apart. Putting seconds between them settles it in
    // one run instead of another round of inference.
    if let Some(ms) = std::env::var("CORDIAL_SETTLE_MS").ok().and_then(|v| v.parse::<u64>().ok()) {
        tracing::info!(target: "startup", "settling for {ms} ms before initializeNativeCode");
        std::thread::sleep(std::time::Duration::from_millis(ms));
    }
}

// Install the bootstrap before the engine can call it.
// `initializeNativeCode` calls `bootstrapTheApp` and
// reads the flags verdict immediately after, so this is
// the last line at which it can be installed at all.
//
// `CORDIAL_NO_BOOTSTRAP=1` is the control: it leaves the
// hook installed but with nothing behind it, which
// reproduces the old behaviour in the same session.
// `CORDIAL_LATE_SETTINGS=1` moves the whole handshake
// to after the app bridge, which is **not** where Sober
// does it -- that half of this note was wrong and is
// corrected here rather than left to mislead the next
// person into thinking the switch reproduces Sober.
// Sober's own log, read today, has
// `nativeInitClientSettings` at 7.5499,
// `postClientSettingsLoadedInitialization3` at 7.5676,
// `RbxStorage::init [INIT]` at 7.5770 and
// `nativeAppBridgeV2Init` at 7.5873: the handshake runs
// *before* the bridge, by 20 ms, and the store comes up
// between them. mocktail and the Waydroid capture have
// the same order. The rest of the note stands -- Sober's
// bridge does follow `RbxStorage::init`, and Cordial's
// is the first line in its own log file. See
// flag-init.md §45.4 for the three captures side by
// side, and §46 for why that ordering turned out not to
// be the thing that was missing.
///
/// Returns whether it was installed.
pub(crate) fn install(opt: &Options, lib: linker::Library, dirs: &EngineDirs) -> bool {
    let cache = &dirs.cache;
    let native = |name: &str| lib.symbol(name).map_or(0, |p| p as usize);
    let late = std::env::var_os("CORDIAL_LATE_SETTINGS").is_some();
    // Recorded rather than re-derived at the wait site below:
    // `wait_for_settings_delivery` needs to know whether
    // `run_bootstrap` will ever set `SETTINGS_DELIVERED` at
    // all, and the answer is exactly this condition.
    let bootstrap_installed = std::env::var_os("CORDIAL_NO_BOOTSTRAP").is_none() && !late;
    if bootstrap_installed {
        // Read once, ahead of the struct literal, because
        // both `settings` and `settings_source` below come
        // from this one call and a struct literal cannot
        // share a `let` between two of its own fields.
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

// Only when bootstrapTheApp has not
// already delivered. Running both meant
// three registered flag providers on one
// launch -- Cordial logged `Registered
// Flag Provider ID from Java:` 0, 1 and 2
// where Sober logs 0 and nothing else.
// Whether repeated registration harms
// anything is not established; matching
// the real client costs nothing, and an
// unnecessary difference on the path
// under investigation is worth removing.
pub(crate) fn already_delivered() -> bool {
    let already =
        BOOTSTRAP_RAN.load(std::sync::atomic::Ordering::SeqCst) || std::env::var_os("CORDIAL_LATE_SETTINGS").is_some();
    if already {
        tracing::debug!(target: "flags", "settings and flags already delivered by bootstrapTheApp");
    }
    already
}

// Client settings BEFORE the flag
// calls. The engine reports its flags
// verdict once, early, and the first
// "flags FAILED" was arriving before
// nativeInitClientSettings had been
// called at all -- the settings were
// being delivered after the decision
// they were supposed to inform.
// The network counterpart, called the
// way the real app calls it: on
// Android, Cordial's role (the host
// app) is to fetch client settings and
// hand the response to the engine —
// the engine does not fetch its own.
// `--client-settings` supplies that
// real response body; the other two
// string arguments' roles were not
// pinned down with confidence, so
// empty strings are the honest
// starting point. The `int` the
// engine returns is logged directly —
// it is a far more reliable signal
// than the onFlagsFailed/onFlagsLoaded
// print, which comes from an
// unrelated async path.
pub(crate) fn deliver_settings_now(opt: &Options, lib: linker::Library) {
    if let Some(f) = lib.symbol(INIT_SETTINGS) {
        // Cordial is the host app, so
        // Cordial does the fetch the app
        // would do. Cached on disk, so a
        // repeat launch is not a repeat
        // request.
        let settings = cordial_runtime::client_settings::load(opt.client_settings.as_deref()).unwrap_or_default();
        tracing::info!(
            target: "flags",
            "client settings: {} bytes",
            settings.len()
        );
        // Which of the three strings is the
        // settings document is not
        // established — the descriptor is
        // (String,String,String)I and the
        // engine's only clue is a
        // "ParseFailure on overrides" log
        // string, so one of the others is
        // an overrides document. Selectable
        // rather than guessed, so the
        // question can be settled by
        // running it.
        let pos = std::env::var("CORDIAL_CS_POS").ok().and_then(|v| v.parse::<u8>().ok()).unwrap_or(0);
        let (a, b, c) = match pos {
            1 => ("", settings.as_str(), ""),
            2 => ("", "", settings.as_str()),
            // Established by experiment:
            // the document goes first, and
            // 0 comes back. See
            // client_settings.rs.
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
    // NOT called by default: passing an
    // empty `ArrayList` here reproducibly
    // crashes synchronously, on this
    // thread, inside libc's `_IO_fflush`
    // (fault address 0x8 — a near-null
    // pointer a small struct offset in),
    // verified live under lldb. That is
    // worse than the pre-existing
    // asynchronous crash this session set
    // out to leave alone, so this call is
    // wired but disabled pending a real
    // list argument. See the report for
    // detail. It is unconditional now:
    // that crash was a CONSEQUENCE of the
    // settings not being accepted, and with
    // nativeInitClientSettings returning 0
    // this call succeeds.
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

// What the engine actually holds, asked
// rather than inferred.
//
// `CORDIAL_FLOG_PROBE=Name,Name` reads
// each `FLog<Name>` back through
// `nativeGetFInt`. It exists because
// pushing values in and reading the log
// gave contradictory answers: setting
// `FLogNativeDM` silenced that channel
// at every value tried while the same
// mechanism raised `FLogAppShellReporter`
// from nothing to fourteen lines. The
// sentinel separates "set to 0" from
// "not a registered flag", which the log
// cannot do. flag-init.md §22.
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

// Flags before anything else asks for
// them: bootstrapTheApp's whole job is to
// reach this, and the engine reports
// onFlagsFailed without it.
pub(crate) fn send_flag_names(opt: &Options, lib: linker::Library) {
    let Some(f) = lib.symbol(INIT_FLAGS) else { return };
    // Flag NAMES, not the settings
    // document — the engine loads
    // values itself. Feeding the
    // document here was a bug once
    // already, so it is deliberately
    // NOT client_settings::load().
    //
    // The list is built in because the
    // real client always passes it: a
    // Waydroid capture of this APK logs
    // "flagCount = 139" and names each
    // one. See docs/traces/README.md.
    // An explicit --client-settings file
    // still overrides it, for
    // experimenting with other lists.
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

// `--flag-overrides <f>`: JSON handed
// straight through to
// nativePreloadFlagOverrides, so
// candidate payload shapes can be
// compared against their effect on the
// flags verdict and JNI trace. This was
// previously parsed but never actually
// wired to a call — the "no extra
// logging" result recorded earlier in
// docs/analysis/flag-init.md was
// therefore not a real negative
// result; nothing was ever invoked.
pub(crate) fn preload_flag_overrides(opt: &Options, lib: linker::Library) {
    let Some(json) = opt.flag_overrides.as_deref() else { return };
    // `opt.flag_overrides` already holds the
    // *file contents* (read at argument-parsing
    // time, below) — not a path. An earlier
    // version of this call re-read it as if it
    // were a path, which silently failed and
    // passed an empty string through; that is
    // almost certainly why the FLog-channel
    // experiment recorded in
    // docs/analysis/flag-init.md produced no
    // extra logging. Fixed here.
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

// The offline counterpart:
// `readLocalFlags()` makes the engine
// read whatever bundled/cached flag
// defaults it has on disk, with no
// network round trip and nothing
// impersonating Roblox's servers.
// Nothing on the `ActivityNativeMain`
// chain calls this in the real app —
// its only dex caller is a different
// startup path — so it is otherwise
// dead code here.
pub(crate) fn read_local_flags(lib: linker::Library) {
    if let Some(f) = lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_readLocalFlags") {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::read_local_flags(f) } {
            Ok(()) => tracing::debug!(target: "flags", "local flags read"),
            Err(e) => tracing::warn!(target: "flags", "readLocalFlags failed: {e}"),
        }
    }
}

/// What `GameActivity.bootstrapTheApp()` runs, and whether it ran.
///
/// On Android this is Kotlin: the app fetches its client settings and its flag
/// set and hands both to the engine, and the engine calls it from inside
/// `initializeNativeCode`. Cordial is the host application, so this is Cordial's
/// job — it was simply being done in the wrong place. The delivery below used to
/// happen after `initializeNativeCode` returned, and a traced run shows the
/// engine calling `bootstrapTheApp`, getting an unresolved placeholder, and
/// reporting `gameActivity_onFlagsFailed` on the very next line. Nothing
/// delivered afterwards could have changed that verdict.
///
/// Function pointers rather than anything borrowed because the callback crosses
/// into C++ and back on the engine's own thread, with no lifetime to speak of.
struct BootstrapPlan {
    settings_native: usize,
    post_native: usize,
    flags_native: usize,
    /// `MainGameActivity.nativePreloadFlagOverrides(String)V`.
    ///
    /// Here rather than only at the diagnostic call site because the engine has
    /// a `getFlags: ParseFailure on preloaded overrides` error path, which means
    /// `getFlags` *consumes* preloaded overrides -- and Cordial has never
    /// supplied any on the bootstrap path. `docs/analysis/unresolved-java.md`
    /// reads the real Java bootstrap as calling this native on a successful
    /// fetch. Whether it moves the verdict is what `CORDIAL_PRELOAD` is for.
    preload_native: usize,
    /// `nativeInitClientSettingsCachedCompressed`, and the file it is fed.
    ///
    /// The engine writes `flag_cache.dat` itself and Cordial has never handed
    /// one back, so every launch has looked cold to it. Empty path means no
    /// cache was on disk when the plan was built, which is the ordinary first
    /// run.
    cached_native: usize,
    cache_file: String,
    settings: String,
    /// Where `settings` came from, or why it is empty. Printed by
    /// `run_bootstrap`, because the explicit fallback call site already prints
    /// a byte count and the default path did not print anything at all --
    /// see `client_settings::Source` for why that gap mattered.
    settings_source: String,
    flag_names: String,
    /// The engine object this plan resolved its natives against.
    ///
    /// Only used by the missing-native diagnostic, so that the command which
    /// would name the real export can be printed with the reporter's own path
    /// already in it. A report that has to be answered with "now run this" has
    /// cost a round trip, and these arrive from Discord days apart.
    library: String,
}

static BOOTSTRAP: std::sync::OnceLock<BootstrapPlan> = std::sync::OnceLock::new();
static BOOTSTRAP_RAN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set once `run_bootstrap` has finished its attempt at `nativeInitClientSettings`
/// -- delivered, refused, or found not exported. See `wait_for_settings_delivery`
/// for why this exists: nothing previously stopped this file's own thread from
/// racing the engine's bootstrap thread into the engine's other natives before
/// the engine had its flags.
static SETTINGS_DELIVERED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Block until `run_bootstrap` has delivered client settings, or given up
/// trying, so this file's own native calls -- `nativeSetDeviceInfo`, the
/// storage manager, `nativeSetBaseDataDirectories` and the rest -- cannot run
/// ahead of the engine having its flags.
///
/// **Why this exists.** `bootstrapTheApp` runs on the engine's own thread,
/// spawned sometime during `GameActivity.initializeNativeCode`, concurrently
/// with this function continuing on the thread that called `initialize()`.
/// Nothing previously ordered the two, and GitHub issues #44, #28 and the X11
/// arm of #38 are that race: reproduced here by launching twice against a
/// fresh `XDG_DATA_HOME` with `CORDIAL_X11=1` -- the second launch, reading its
/// client-settings document back from a warm on-disk cache instead of
/// fetching it, reaches `nativeSetBaseDataDirectories` and the engine aborts
/// with "Can't initialize the TaskScheduler before flags have been loaded"
/// before `run_bootstrap`'s own call to `nativeInitClientSettings` has
/// returned -- no `nativeInitClientSettings -> N` line ever appears in that
/// log. The identical cache on Wayland, and a freshly-fetched document on
/// either backend, did not reproduce it in repeated runs; running the X11
/// case under gdb (which slows the process enough to change the race) also
/// did not. That is what points at timing rather than the document's content:
/// a cache read finishes fast enough that this thread's own native calls can
/// get ahead of the engine thread's, where a slower network fetch gives the
/// engine thread time to finish first. Sober's own log, quoted earlier in
/// this file, has `nativeInitClientSettings` preceding `RbxStorage::init` by
/// about 100 ms with nothing racing it -- this function's storage manager and
/// app-info calls are exactly the Cordial-side equivalent of that gap, and
/// they were never waiting for it.
///
/// Bounded rather than infinite: a build that never installs `bootstrapTheApp`
/// (`CORDIAL_NO_BOOTSTRAP`, `CORDIAL_LATE_SETTINGS`, or a `libroblox.so` that
/// never calls it back) must not hang here forever, and `bootstrap_installed`
/// is `false` in exactly those cases -- the explicit fallback call site
/// further down does the delivery itself when `bootstrapTheApp` never ran.
pub(crate) fn wait_for_settings_delivery(bootstrap_installed: bool) {
    if !bootstrap_installed {
        return;
    }
    let start = std::time::Instant::now();
    let timeout = std::time::Duration::from_secs(5);
    while !SETTINGS_DELIVERED.load(std::sync::atomic::Ordering::SeqCst) {
        if start.elapsed() > timeout {
            // Printed rather than silently falling through: a launch that
            // proceeds without ever having waited successfully is exactly
            // the state this function exists to prevent, and AGENTS.md's
            // rule about a stub that lies applies just as much to a wait
            // that gives up without saying so.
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

/// `nativeGameGlobalInit` and `nativeUpdateAdapterInit`, the pair the engine
/// wants before the app bridge.
///
/// Factored out because where they go is under test: §9's captured stack shows
/// the flags failure reporter being reached *through* `nativeGameGlobalInit`, so
/// this pair sits on the path that announces the verdict rather than merely
/// before it. `when` is printed so a log makes it obvious which position a run
/// used, which two earlier orderings did not.
pub(crate) fn call_globals(lib: &linker::Library, when: &str) {
    // `CORDIAL_NO_GLOBAL_INIT=1` is the control for the pair, not a setting.
    //
    // §9's captured stack reaches the failure reporter *through*
    // `nativeGameGlobalInit`, and moving the pair earlier changed nothing. The
    // question that leaves is whether calling it at all is what produces the
    // verdict: on Android the app does not call these directly, the engine's own
    // ActivityNativeMain chain does. If the second `onFlagsFailed` disappears
    // when the pair is skipped, the verdict is localised to this call rather
    // than to the settings handshake, which is worth far more than another
    // variation of the handshake.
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
/// Prints rather than returning a result because there is nobody to return one
/// to: the caller is the engine, three frames into `initializeNativeCode`.
pub(crate) extern "C" fn run_bootstrap() {
    let Some(plan) = BOOTSTRAP.get() else {
        tracing::debug!(target: "startup", "bootstrapTheApp: nothing planned");
        return;
    };
    // The engine calls `bootstrapTheApp` twice per launch -- the trace shows two
    // `Call Member Function ... bootstrapTheApp ()V` -- and delivering on both
    // registered two flag providers where Sober registers one. Deliver once.
    if BOOTSTRAP_RAN.swap(true, std::sync::atomic::Ordering::SeqCst) {
        tracing::debug!(target: "startup", "bootstrapTheApp: already delivered");
        return;
    }
    tracing::debug!(target: "startup", "bootstrapTheApp: delivering settings and flags");

    // Preloaded overrides first, because "preloaded" is a claim about ordering:
    // the engine reads them inside `getFlags`, which is upstream of the verdict.
    //
    // `CORDIAL_PRELOAD=doc` hands over the same `{"applicationSettings":{...}}`
    // document the settings call gets; `=flat` unwraps it to the bare map, which
    // is the other shape the endpoint's output can be read as; `=empty` sends
    // `{}` to separate "the engine wanted a well-formed document" from "the
    // engine wanted this particular content". Off unless asked for: this is an
    // experiment and shipping an inference as a default is a mistake this file
    // has made once already.
    if plan.preload_native != 0 {
        if let Ok(shape) = std::env::var("CORDIAL_PRELOAD") {
            let body = match shape.as_str() {
                "empty" => "{}".to_string(),
                "flat" => plan
                    .settings
                    .find("\"applicationSettings\"")
                    .and_then(|_| plan.settings.find('{').map(|_| ()))
                    .map(|()| {
                        // Strip the one wrapper key, leaving the bare map. Done
                        // textually rather than with a JSON parse because the
                        // document is 1.2 MB and this is a diagnostic.
                        let open = plan.settings.find(':').map(|i| i + 1).unwrap_or(0);
                        let inner = plan.settings[open..].trim();
                        inner.trim_end_matches('}').trim_end().to_string()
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
    // `CORDIAL_CACHED_SETTINGS=1` hands the engine back its own compressed flag
    // cache before the plain document, when one exists.
    //
    // Thirteen candidates have varied the plain three-string path and left the
    // verdict exactly where it was. This is a different path rather than a
    // fourteenth variation of the same one: the engine wrote this file, exports
    // a native that takes it, and has never been given it. Off by default until
    // it is shown to do something.
    if plan.cached_native != 0 && std::env::var_os("CORDIAL_CACHED_SETTINGS").is_some() {
        match std::fs::read(&plan.cache_file) {
            Err(e) => tracing::debug!(target: "flags", "cached settings: no {} ({e})", plan.cache_file),
            Ok(bytes) => {
                let when = std::fs::metadata(&plan.cache_file)
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_millis() as i64);
                // The three strings and the boolean are swept rather than
                // guessed. The first attempt -- all empty, flag true, mtime as
                // the long -- returned 3, which is neither the 0 nor the 1 the
                // plain three-string form produces, so the engine is reading
                // these and rejecting them for a reason worth finding. The
                // result code is the signal; the log says nothing about this
                // call at all.
                //
                //   CORDIAL_CACHED_ARGS=AndroidApp,production,
                //   CORDIAL_CACHED_FLAG=0
                //   CORDIAL_CACHED_WHEN=0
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

    // The explicit fallback call site (used when `bootstrapTheApp` is not
    // installed) has always printed "client settings: N bytes" here; this path
    // -- the one every ordinary launch actually takes -- printed nothing at
    // all. GitHub issue #21's reporter A had an empty gap in the log between
    // the early directory setters and the crash, with no way to tell whether
    // the document that produced ten resolved flags out of a hundred and
    // thirty-nine was a bad `--client-settings` path, a fetch that never
    // connected, or a fetch that connected and was refused. This is that line.
    tracing::info!(
        target: "flags",
        "client settings: {} bytes ({})",
        plan.settings.len(),
        plan.settings_source
    );
    // **A native that did not resolve is announced, not skipped in silence.**
    //
    // `settings_native` is `symbol(...).map_or(0, ...)`, so a name this build
    // does not export becomes zero and the `if` below simply does not run. The
    // engine is then never given its flags and aborts a few milliseconds later
    // with `Can't initialize the TaskScheduler before flags have been loaded`
    // -- and nothing in the log says why, because the one line that would have
    // said so is inside the branch that did not execute.
    //
    // That is what a user's Linux Mint log looks like, reported 2026-09-01: the
    // `client settings: 1290012 bytes (cache)` line above is present, the
    // `nativeInitClientSettings -> 0` line below is absent, and the next thing
    // in the file is the abort. There is no other path between those two lines,
    // so the symbol was missing on that machine; stdout could not have eaten it
    // either, because flag-init §52 established Rust's `Stdout` is a
    // `LineWriter` unconditionally and the lines *after* this point all
    // survived.
    //
    // The comment above already records this exact blindness being hit once --
    // issue #21's reporter A, "no way to tell whether the document ... was a
    // bad path, a fetch that never connected, or a fetch that connected and
    // was refused" -- and the fix then was to print the byte count. This is the
    // other half of it. AGENTS.md's rule about stubs applies to an `if` with no
    // `else` just as much as to a function returning success: the engine
    // proceeds on an answer that is not true.
    if plan.settings_native == 0 {
        tracing::error!(
            target: "flags",
            "nativeInitClientSettings is NOT EXPORTED by this libroblox.so, so its \
             flags cannot be delivered and the engine will abort with \"Can't initialize \
             the TaskScheduler before flags have been loaded\". This is a Roblox build \
             Cordial does not know how to start."
        );
        // The one command whose output says what the export is called on this
        // build, with the path already filled in. Roblox renaming a JNI method
        // or moving it to another class is the ordinary reason a name stops
        // resolving, and `readelf` is what AGENTS.md already prescribes for a
        // missing symbol -- the only thing added here is not making somebody
        // work out which file to point it at.
        tracing::error!(
            target: "flags",
            "please report this line, the engine version above, and the output of:\n\
             \x20   readelf --dyn-syms -W {} | grep -i initclientsettings",
            plan.library
        );
        // Nothing is coming: this build cannot be given flags at all, so
        // `wait_for_settings_delivery` must not sit out its full timeout on
        // every single launch of it.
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

        // Keep the profile's flag overrides in force after the engine's own
        // settings refresh (ADR-051). The engine refetches Roblox's document
        // about every two minutes and applies it over the top, which puts every
        // `DF*` override back to Roblox's value; `flag_reapply` hands the
        // engine the document again, with the overrides merged, once the
        // engine's log says the refresh has finished. Started here, after the
        // launch call above has been answered, because that call is the first
        // apply and the worker's timing runs from it.
        //
        // The call is made from the worker's own thread, not the pump.
        // `CORDIAL_NO_FLAG_REDELIVERY=1` withdraws it, which is the control a
        // measurement needs.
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
    // `post` immediately after `settings`, and the flag names last.
    //
    // That is Sober's order, read off its own log rather than guessed:
    // nativeInitClientSettings at 3.700s, nativePostClientSettingsLoaded
    // Initialization3 at 3.796s, RbxStorage::init at 3.820s, and
    // nativeInitializeNativeFlags only later. The first arrangement here put the
    // flag names between the two and the 139-name list takes long enough that
    // `post` landed after the verdict had already been reported.
    // `CORDIAL_NO_EARLY_POST=1` leaves this to the late call site.
    //
    // **The question this comment used to leave open is answered: the early call
    // is actively harmful, and it is now off by default.** It asked "whether the
    // wasted early call is merely useless or actively harmful, which nobody can
    // answer while both calls are made". Making it optional answered it.
    //
    // It costs `IxpStorageManager`. Same binary, one environment variable apart,
    // arms interleaved in one session: with the early call skipped, the
    // subsystem runs and writes its `ixp_cache_random_id` 10 times out of 10;
    // with it made, 0 out of 50. Both arms still reach `app ready: Landing` and
    // both still build a 45,056-byte `rbx-storage.db`, so the early call costs a
    // subsystem and buys nothing observable.
    //
    // The earlier note that it "was always a no-op" is withdrawn: a call that
    // suppresses a subsystem is not a no-op, it is a side effect nobody had
    // looked for. It produced no `[FLog::AndroidGLView]` line, which is all that
    // was ever established, and absence of a log line was read as absence of an
    // effect -- the same mistake `docs/analysis/flag-init.md` records ten times.
    //
    // `CORDIAL_EARLY_POST=1` restores it for anyone bisecting this. The late
    // call site, which predates the early one and is what actually produces the
    // block, is untouched.
    if plan.post_native != 0 && std::env::var_os("CORDIAL_EARLY_POST").is_some() {
        // SAFETY: `plan.post_native as *mut std::ffi::c_...` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::post_client_settings_loaded(plan.post_native as *mut std::ffi::c_void) } {
            Ok(()) => tracing::debug!(target: "startup", "postClientSettingsLoadedInitialization3 ok"),
            Err(e) => tracing::warn!(target: "startup", "postClientSettingsLoadedInitialization3 failed: {e}"),
        }
    }
    if plan.flags_native == 0 {
        // Not fatal on its own -- the settings call above is what the engine
        // asserts on -- but a build missing this exports a different flag
        // surface than the one Cordial was written against, and knowing that
        // costs one line.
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
