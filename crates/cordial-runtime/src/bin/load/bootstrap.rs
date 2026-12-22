//! `GameActivity.bootstrapTheApp()`: delivering the client settings and the flag
//! names to the engine.

use cordial_linker_sys as linker;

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
pub(crate) struct BootstrapPlan {
    pub(crate) settings_native: usize,
    pub(crate) post_native: usize,
    pub(crate) flags_native: usize,
    /// `MainGameActivity.nativePreloadFlagOverrides(String)V`.
    ///
    /// Here rather than only at the diagnostic call site because the engine has
    /// a `getFlags: ParseFailure on preloaded overrides` error path, which means
    /// `getFlags` *consumes* preloaded overrides -- and Cordial has never
    /// supplied any on the bootstrap path. `docs/analysis/unresolved-java.md`
    /// reads the real Java bootstrap as calling this native on a successful
    /// fetch. Whether it moves the verdict is what `CORDIAL_PRELOAD` is for.
    pub(crate) preload_native: usize,
    /// `nativeInitClientSettingsCachedCompressed`, and the file it is fed.
    ///
    /// The engine writes `flag_cache.dat` itself and Cordial has never handed
    /// one back, so every launch has looked cold to it. Empty path means no
    /// cache was on disk when the plan was built, which is the ordinary first
    /// run.
    pub(crate) cached_native: usize,
    pub(crate) cache_file: String,
    pub(crate) settings: String,
    /// Where `settings` came from, or why it is empty. Printed by
    /// `run_bootstrap`, because the explicit fallback call site already prints
    /// a byte count and the default path did not print anything at all --
    /// see `client_settings::Source` for why that gap mattered.
    pub(crate) settings_source: String,
    pub(crate) flag_names: String,
    /// The engine object this plan resolved its natives against.
    ///
    /// Only used by the missing-native diagnostic, so that the command which
    /// would name the real export can be printed with the reporter's own path
    /// already in it. A report that has to be answered with "now run this" has
    /// cost a round trip, and these arrive from Discord days apart.
    pub(crate) library: String,
}

pub(crate) static BOOTSTRAP: std::sync::OnceLock<BootstrapPlan> = std::sync::OnceLock::new();
pub(crate) static BOOTSTRAP_RAN: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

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
