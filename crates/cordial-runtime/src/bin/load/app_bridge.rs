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

    // ActivitySplash, the only launcher Activity, defaults to ActivityNativeMain and
    // not to AGDK's MainGameActivity, and this is its chain.
    let apk_path = asset_folder(&opt.apk);
    if let Some(f) = lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2InitWithParams") {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::appbridge_init(f, &apk_path, width, height) } {
            Ok(()) => tracing::debug!(target: "startup", "app bridge initialised"),
            Err(e) => tracing::error!(target: "startup", "app bridge init failed: {e}"),
        }
    }

    // EXPERIMENTAL: settings after the bridge, Sober's position. With this set the
    // engine takes a SIGSEGV before it gets here (docs/analysis/flag-init.md §11.7).
    if std::env::var_os("CORDIAL_LATE_SETTINGS").is_some() {
        tracing::info!(target: "flags", "late settings: delivering after the app bridge");
        run_bootstrap();
    }

    restore_cookies(lib);
    push_user_id(lib);

    // These are the engine's cold-start URL natives. They need the protocol
    // machinery `nativeAppBridgeV2InitWithParams` has just built, and have to be
    // called before `StartLuaAppDM`, where Android asks for a pending link.
    if let Some(url) = &opt.join_url {
        // Without GameActivity there is no `initEngine_` to start the app again.
        let app_starts = if opt.app_bridge { 0 } else { cordial_runtime::deeplink::AGDK_APP_STARTS };
        let outcome = cordial_runtime::deeplink::deliver(lib, url, app_starts);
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

/// EXPERIMENTAL, `CORDIAL_POST_BEFORE_BRIDGE=<ms>`: make the post-settings call
/// here and hold the bridge back for `<ms>`. It reproduces the order of the working
/// captures and does not by itself bring `RbxStorage` up
/// (docs/analysis/flag-init.md §45.4, §46).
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

/// Put the saved session back into the engine's cookie jar.
///
/// Here and no earlier: the native returns cleanly and does nothing until
/// `nativeAppBridgeV2InitWithParams` has built the jar. And no later: StartLuaAppDM
/// makes the first `authenticated/*` request (docs/design/sign-in.md §5.2).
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
                // Off by default because it puts a marker cookie in the engine's jar.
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

/// Tell the engine which user is signed in.
///
/// This is the engine's own copy, beside the two mirrors `identity::restore` fills:
/// with only those filled the app still routes to Landing. It has the same window as
/// the cookies, after the bridge is initialised and before StartLuaAppDM.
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

/// `CORDIAL_BRIDGE_DELAY_MS`: hold the bridge back before starting the Lua app, for
/// testing timing ideas. Neither start-up speed nor load explains the startup freeze
/// (docs/analysis/log-startup.md).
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
        // Kept for the pump's startup watchdog, which makes the call again on a client
        // that never draws; see `looper::RECOVERY_MAX_PRESENTS`. Carried as a `usize`
        // because a raw pointer is not `Send`.
        let addr = f as usize;
        tracing::debug!(target: "startup", "startup recovery armed");
        let _ = cordial_runtime::android::looper::STARTUP_RECOVERY.set(Box::new(move || {
            // SAFETY: `addr as *mut std::ffi::c_void` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            unsafe { linker::game_activity::appbridge_call_bare(addr as *mut std::ffi::c_void) }
        }));
    }
}

/// Take the task scheduler out of background mode, in which it does not render. The
/// real client does this immediately before StartApp.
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

/// `initMaquettesSDK` on a thread of its own, right after StartApp, as the Quest app
/// does. Without it the engine logs `MaquettesDataNotification: SDK not initialized`
/// on every menu change. `CORDIAL_NO_MAQUETTES_INIT` is the control.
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

/// The two `UpdateSurface...WithPlatformParams` calls, made right after StartApp
/// because Sober makes them there. What depends on them is not established
/// (docs/analysis/startup-order.md). `CORDIAL_SKIP_UPDATE_SURFACE=1` is the control.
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
                    match unsafe { linker::game_activity::appbridge_update_surface(f, apk_path, width, height, game) } {
                        Ok(()) => tracing::debug!(target: "startup", "surface+platform params delivered ({which})"),
                        Err(e) => tracing::warn!(target: "startup", "UpdateSurface {which} failed: {e}"),
                    }
                }
                // Said out loud because the export list is per build, and a rename would make
                // these calls quietly stop.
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

    // Kept so the development control socket's `updatesurface` can deliver them
    // again.
    cordial_runtime::android::surface_params::register(
        lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2UpdateSurfaceAppWithPlatformParams")
            .unwrap_or(std::ptr::null_mut()),
        lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2UpdateSurfaceGameWithPlatformParams")
            .unwrap_or(std::ptr::null_mut()),
        apk_path,
        width,
        height,
    );
}
