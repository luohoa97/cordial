//! The app bridge: the calls that start Roblox's own Lua app.

use cordial_linker_sys as linker;

use crate::activity::Bringup;
use crate::args::Options;
use crate::bootstrap::run_bootstrap;
use crate::host::asset_folder;

/// Start the app through the bridge, in the order the real client does.
/// Returns the asset folder it was started with.
pub(crate) fn start(up: &Bringup) -> String {
    let (opt, lib, width, height) = (up.opt, up.lib, up.width, up.height);
    post_before_bridge(lib);

    // The app bridge proper. ActivitySplash —
    // the only launcher Activity — defaults
    // to ActivityNativeMain, not the AGDK
    // MainGameActivity, and this is the chain
    // that actually brings the client up.
    let apk_path = asset_folder(&opt.apk);
    if let Some(f) = lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2InitWithParams") {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::appbridge_init(f, &apk_path, width, height) } {
            Ok(()) => tracing::debug!(target: "startup", "app bridge initialised"),
            Err(e) => tracing::error!(target: "startup", "app bridge init failed: {e}"),
        }
    }

    // The §11.7 experiment, kept because it
    // has a result and somebody will want to
    // re-run it: the handshake in Sober's
    // position, after the bridge.
    //
    // **It never gets here.** With the
    // handshake moved out of
    // `initializeNativeCode` the engine takes
    // a SIGSEGV before the app bridge is
    // reached -- twice out of two, against a
    // default run and a `CORDIAL_NO_BOOTSTRAP=1`
    // run in the same session, neither of
    // which crashes and both of which reach
    // the bridge. So Cordial cannot simply
    // adopt Sober's ordering: Sober's engine
    // sits idle for 2.05s waiting for the
    // Kotlin activity to hand it settings,
    // and Cordial, driving the natives
    // directly, has already advanced past the
    // point where they can arrive.
    if std::env::var_os("CORDIAL_LATE_SETTINGS").is_some() {
        tracing::info!(target: "flags", "late settings: delivering after the app bridge");
        run_bootstrap();
    }

    restore_cookies(lib);
    push_user_id(lib);

    // The deep link, if this launch is one.
    //
    // Here because these are the engine's
    // *cold start* URL natives and this is
    // the cold-start moment: after
    // `nativeAppBridgeV2InitWithParams`,
    // which is what builds the protocol
    // machinery they talk to — the same
    // ordering constraint the cookie
    // restore above is placed by — and
    // before `StartLuaAppDM`, which is
    // where `ActivityNativeMain` consults
    // `isColdStartDeeplinkToGame()` on
    // Android.
    if let Some(url) = &opt.join_url {
        let outcome = cordial_runtime::deeplink::deliver(lib, url);
        tracing::info!(target: "deeplink", "outcome: {outcome:?}");
    }

    hold_bridge_back();
    start_lua_app(lib);
    foreground_task_scheduler(lib);

    // And the call that delivers the surface.
    if let Some(f) = lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2StartAppWithParams") {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::appbridge_start_app(f, &apk_path, width, height) } {
            Ok(()) => tracing::debug!(target: "startup", "app started with surface"),
            Err(e) => tracing::error!(target: "startup", "StartApp failed: {e}"),
        }
    }

    init_maquettes(opt, lib);
    deliver_surface_params(lib, &apk_path, width, height);
    apk_path
}

// EXPERIMENTAL, `CORDIAL_POST_BEFORE_BRIDGE=<ms>`:
// the post-settings call here, with the
// bridge held back for <ms> afterwards.
//
// All three working captures on this
// machine run
// `nativePostClientSettingsLoadedInitialization3`
// and then `RbxStorage::init` 4-14 ms
// later on another thread, and only then
// `nativeAppBridgeV2Init`
// (docs/analysis/flag-init.md §45.4).
// Cordial's *effective* post is the one
// after the surface handoff, seconds
// after the bridge. This is the only
// site that is both after the four
// directory setters, the storage
// manager and the init params -- all of
// which the engine plainly wants before
// it can build a store -- and before the
// bridge.
//
// The delay exists because
// `RbxStorage::init` runs on a different
// thread than the post call in every
// working capture, so going straight on
// to the bridge would race it.
//
// **It works and it does not help**, and
// both halves are worth keeping. The
// call here logs -- `2.183367` against a
// bridge at `2.725852` in one run and
// `1.632804` against `2.176352` in
// another -- so these are the first two
// Cordial logs on this machine in which
// `postClientSettingsLoadedInitialization3`
// precedes `nativeAppBridgeV2Init`, the
// ordering §45.4 found in all three
// working captures and in none of 106
// Cordial runs. Neither produced a
// store. With `CORDIAL_EARLY_DIRS=off`
// to isolate it, the shape the working
// captures share is reproducible and
// buys nothing; the directories are what
// the store was waiting for. See §46.
//
// Note that the whole
// `[FLog::ClientRunInfo]` block follows
// it here as it does on Android. `The
// base url is` printed empty until
// `nativeSetBaseUrl` moved ahead of
// `initializeNativeCode`.
fn post_before_bridge(lib: linker::Library) {
    if let Some(ms) = std::env::var("CORDIAL_POST_BEFORE_BRIDGE").ok().and_then(|v| v.parse::<u64>().ok()) {
        match lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativePostClientSettingsLoadedInitialization3") {
            None => tracing::warn!(target: "startup", "pre-bridge post: not exported"),
            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            Some(f) => match unsafe { linker::game_activity::post_client_settings_loaded(f) } {
                Ok(()) => {
                    tracing::debug!(target: "startup", "pre-bridge post: postClientSettingsLoadedInitialization3 ok")
                }
                Err(e) => tracing::warn!(target: "startup", "pre-bridge post failed: {e}"),
            },
        }
        if ms > 0 {
            tracing::info!(target: "startup", "pre-bridge post: holding the bridge for {ms} ms");
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }
}

// The saved session goes back in here,
// and this position was measured rather
// than chosen.
//
// docs/design/sign-in.md §5.2 said to
// call `nativeSetMultipleCookies`
// before `nativeAppBridgeSetInitParams`,
// reasoning that the cookie must be in
// place before the engine starts hitting
// `authenticated/*`. The reasoning is
// right and the position was wrong:
// called that early the native returns
// cleanly and does nothing at all.
// `CORDIAL_COOKIE_PROBE=1` sets a marker
// and reads it straight back at four
// points in this sequence, and the
// answer is 0 bytes at startup, 0 after
// init params, and 51 from here onwards
// — the engine's cookie jar does not
// exist until `nativeAppBridgeV2InitWithParams`
// has built it. That document has been
// corrected.
//
// Still before `StartLuaAppDM` below,
// which is what actually sets the app
// shell running and produces the first
// `authenticated/*` request, so the
// ordering the design doc wanted is
// preserved.
fn restore_cookies(lib: linker::Library) {
    if cordial_runtime::cookies::enabled() {
        match lib.symbol("Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetMultipleCookies") {
            None => {}
            Some(f) => {
                // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                let n = unsafe { cordial_runtime::cookies::restore(f) };
                tracing::info!(
                    target: "cookies",
                    "[cookies] restored {n} domain(s) from {}",
                    cordial_runtime::cookies::where_kept()
                );
                // Whether the two natives
                // agree on what a domain is,
                // and whether they are up
                // yet. Off by default: it
                // puts a marker cookie in
                // the engine's jar, which is
                // fine for a diagnostic run
                // and not for an ordinary
                // launch.
                if std::env::var_os("CORDIAL_COOKIE_PROBE").is_some() {
                    if let Some(g) =
                        lib.symbol("Java_com_roblox_engine_jni_NativeSettingsInterface_nativeGetCookiesForDomain")
                    {
                        // SAFETY: `f`/`g` are natives resolved via symbol lookups against the loaded libroblox.so, which is never unloaded.
                        unsafe {
                            cordial_runtime::cookies::probe(f, g, "restore");
                        }
                    }
                }
            }
        }
    }
}

// And the engine's own copy of who is
// signed in, which is a third place
// and not a duplicate of the two
// mirrors `identity::restore` fills.
//
// Measured, because filling the mirrors
// in was not enough on its own:
// `CORDIAL_TRACE_IDENTITY=1` shows the
// engine asking all six of
// `NativeUserJavaInterface`'s methods
// four times each, being told a real
// user every time, and still reaching
// `app ready: Landing`. The mirrors are
// what Cordial answers when asked; this
// is what the engine keeps for itself.
//
// Here rather than earlier for the same
// reason as the cookie restore above:
// this class's natives return cleanly
// and do nothing until
// `nativeAppBridgeV2InitWithParams` has
// built what they write into. Still
// before `StartLuaAppDM`, which is what
// starts the app shell that routes.
fn push_user_id(lib: linker::Library) {
    if cordial_runtime::identity::enabled() {
        match lib.symbol("Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetUserId") {
            None => tracing::warn!(
                target: "identity",
                "[identity] nativeSetUserId not exported; the engine will not know who is signed in"
            ),
            Some(f) => {
                // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                if unsafe { cordial_runtime::identity::push_user_id(f) } {
                    tracing::info!(target: "identity", "[identity] the engine has been told which user is signed in");
                }
            }
        }
    }
}

// **`CORDIAL_BRIDGE_DELAY_MS`: hold the
// bridge back before starting the Lua
// app.**
//
// This used to say a thirty-launch
// comparison showed a run that freezes
// reaching every startup milestone
// earlier than one that does not, and
// that busying the machine during
// startup made the freeze less likely.
// **Both are retracted in
// docs/analysis/log-startup.md ("RETRACTED: frozen runs
// are not the fast ones" / "Load is not
// it"), on larger, interleaved samples:
// the apparent timing gap was Simpson's
// paradox from pooling two `LOAD` arms
// that themselves shift startup speed,
// and the freeze rate drifts in minutes-
// long bursts independent of load or
// code.** A stale copy of the retracted
// claim sat here for over a month and
// was still being cited as established
// in 2026-09; don't re-derive it.
//
// The knob itself is harmless and is
// kept as the cheapest way to hold the
// bridge back if a future timing idea
// needs testing -- see
// docs/analysis/log-startup.md's "Where the two
// actually part company, in one clock",
// which places the real divergence
// inside the engine, between the
// resize being reported and the second
// swapchain being rebuilt, not in
// anything Cordial's own log shows.
fn hold_bridge_back() {
    if let Ok(ms) = std::env::var("CORDIAL_BRIDGE_DELAY_MS") {
        if let Ok(ms) = ms.parse::<u64>() {
            tracing::info!(target: "startup", "holding the bridge back {ms}ms before StartLuaAppDM");
            std::thread::sleep(std::time::Duration::from_millis(ms));
        }
    }
}

fn start_lua_app(lib: linker::Library) {
    if std::env::var_os("CORDIAL_SKIP_LUA_DM").is_some() {
        return;
    }
    if let Some(f) = lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeStartLuaAppDM") {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::appbridge_call_bare(f) } {
            Ok(()) => tracing::debug!(target: "startup", "Lua app DataModel started"),
            Err(e) => tracing::error!(target: "startup", "StartLuaAppDM failed: {e}"),
        }
        // The same call, kept for the pump's
        // startup watchdog. A third of
        // launches leave the engine parked
        // having started the Lua app once
        // where a healthy run starts it
        // twice; the watchdog asks again.
        // See `looper::RECOVERY_MAX_PRESENTS`
        // for why that cannot fire on a
        // client which ever drew properly.
        //
        // The address is carried as a
        // `usize` because a raw pointer is
        // not `Send`, and this closure is
        // read from the pump thread. It
        // points into `libroblox.so`, which
        // this process never unloads.
        let addr = f as usize;
        tracing::debug!(target: "startup", "startup recovery armed");
        let _ = cordial_runtime::android::looper::STARTUP_RECOVERY.set(Box::new(move || {
            // SAFETY: `addr as *mut std::ffi::c_void` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            unsafe { linker::game_activity::appbridge_call_bare(addr as *mut std::ffi::c_void) }
        }));
    }
}

// The capture puts this immediately
// before nativeAppBridgeV2StartApp:
//   setTaskSchedulerBackgroundMode()
//     enable:false context:ASMA.start
// A task scheduler still in background
// mode is one that has been told not to
// render.
fn foreground_task_scheduler(lib: linker::Library) {
    if let Some(f) = lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_setTaskSchedulerBackgroundMode") {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe {
            linker::game_activity::call_static_bool_string(
                f,
                "com/roblox/engine/jni/NativeGLInterface",
                false,
                "ASMA.start",
            )
        } {
            Ok(()) => tracing::debug!(target: "startup", "task scheduler foregrounded"),
            Err(e) => {
                tracing::warn!(target: "startup", "setTaskSchedulerBackgroundMode failed: {e}")
            }
        }
    }
}

// The Quest app's app-half manager starts
// the app and then hands a Runnable to a
// fresh single-thread executor whose only
// call is `initMaquettesSDK(Activity)`
// (dex call graph: `ih/e.F` invokes
// `StartAppWithParams`, then
// `Executors.newSingleThreadExecutor` and
// `execute(new ih/e$c)`; `ih/e$c.run` is
// the native's only caller). Nothing called
// it here, so the engine never started the
// Meta platform SDK and logged
// `MaquettesDataNotification: SDK not
// initialized` on every menu change. The
// SDK fails honestly behind it (guest_ovr).
// `CORDIAL_NO_MAQUETTES_INIT` is the control.
fn init_maquettes(opt: &Options, lib: linker::Library) {
    if opt.app_bridge && std::env::var_os("CORDIAL_NO_MAQUETTES_INIT").is_none() {
        if let Some(f) = lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_initMaquettesSDK") {
            let addr = f as usize;
            let spawned = std::thread::Builder::new().name("maquettes-sdk".into()).spawn(move || {
                match unsafe {
                    linker::game_activity::call_static_activity(
                        addr as *mut std::ffi::c_void,
                        "com/roblox/engine/jni/NativeGLInterface",
                    )
                } {
                    Ok(()) => tracing::debug!(target: "startup", "initMaquettesSDK returned"),
                    Err(e) => tracing::warn!(target: "startup", "initMaquettesSDK failed: {e}"),
                }
            });
            if let Err(e) = spawned {
                tracing::debug!(target: "startup", "initMaquettesSDK: no thread: {e}");
            }
        }
    }
}

// The two `UpdateSurface...WithPlatformParams` calls,
// here because this is where Sober makes them — at about
// 3.79s, immediately after StartApp and before any join.
//
// Sober makes 87 `JNIAppBridge` calls in a session and
// Cordial made 3; these were two of the missing ones, and
// neither was referenced anywhere in this tree. Whether
// they are what stops the server sending disconnect
// reason 304 sixty-one seconds into a join is **not
// established** — this is the largest measured difference
// between a client that stays connected and one that does
// not, which earns an experiment rather than a claim.
//
// `CORDIAL_SKIP_UPDATE_SURFACE=1` is the control: it
// restores exactly the previous behaviour, so a session
// that survives can be shown to survive *because* of
// these rather than because something else moved.
fn deliver_surface_params(lib: linker::Library, apk_path: &str, width: i32, height: i32) {
    if std::env::var_os("CORDIAL_SKIP_UPDATE_SURFACE").is_none() {
        for (native, game) in [
            ("Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2UpdateSurfaceAppWithPlatformParams", false),
            ("Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2UpdateSurfaceGameWithPlatformParams", true),
        ] {
            let which = if game { "game" } else { "app" };
            match lib.symbol(native) {
                // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                Some(f) => {
                    match unsafe { linker::game_activity::appbridge_update_surface(f, &apk_path, width, height, game) }
                    {
                        Ok(()) => tracing::debug!(target: "startup", "surface+platform params delivered ({which})"),
                        Err(e) => tracing::warn!(target: "startup", "UpdateSurface {which} failed: {e}"),
                    }
                }
                // Not a warning to swallow: the export list is
                // per build, and a rename is exactly the kind
                // of change that would make this quietly stop.
                None => {
                    tracing::debug!(target: "startup", "UpdateSurface {which}: the engine does not export it");
                    cordial_runtime::unimplemented::placeholder(
                        &format!("nativeAppBridgeV2UpdateSurface{which}WithPlatformParams"),
                        "not exported by this build; not called",
                    );
                }
            }
        }
    }

    // Kept so the development control socket's
    // `updatesurface` can deliver them again
    // into a client already in the state under
    // investigation (`android::surface_params`).
    cordial_runtime::android::surface_params::register(
        lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2UpdateSurfaceAppWithPlatformParams")
            .unwrap_or(std::ptr::null_mut()),
        lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2UpdateSurfaceGameWithPlatformParams")
            .unwrap_or(std::ptr::null_mut()),
        &apk_path,
        width,
        height,
    );
}
