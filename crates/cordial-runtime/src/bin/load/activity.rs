//! Starting the Android activity: from a loaded engine to a running client.
//!
//! [`start_activity`] is the order of the calls that bring Roblox up. The calls
//! themselves are in the modules it names.

use std::process::ExitCode;

use cordial_linker_sys as linker;

use crate::args::Options;
use crate::bootstrap::{self, call_globals, run_bootstrap, wait_for_settings_delivery};
use crate::disk::{report_disk, DiskMoment};
use crate::display::requested_resolution;
use crate::host::asset_folder;
use crate::shutdown::note_no_window;
use crate::{app_bridge, configure, input_natives, late_post, session};

/// The engine's own directories inside the profile.
pub(crate) struct EngineDirs {
    pub(crate) root: String,
    pub(crate) files: String,
    pub(crate) cache: String,
    pub(crate) external: String,
}

impl EngineDirs {
    fn create() -> EngineDirs {
        // `initStorageManagerNativeV3` takes *two different*
        // directories. The Waydroid capture shows the real
        // client using `<app>/files` and `<app>/cache`, with the
        // engine putting `cache/flag_cache.dat` and
        // `cache/tombstone.dat` under the second one. Cordial was
        // passing a single path twice — and one that had never
        // been created, since nothing here calls `mkdir`. An
        // Android app's `files` and `cache` dirs always exist by
        // the time any app code runs, so the engine is entitled
        // to assume it.
        // `profile::active()` rather than a second hand-rolled
        // path: this used to compute `instances/default` here
        // while everything else in the process had moved to
        // `profiles/<name>`, so the engine's own storage ended up
        // in a directory nothing else looked at.
        let root = cordial_runtime::profile::engine_data().display().to_string();
        let files = format!("{root}/files");
        let cache = format!("{root}/cache");
        for d in [&files, &cache] {
            if let Err(e) = std::fs::create_dir_all(d) {
                tracing::warn!(target: "startup", "could not create {d}: {e}");
            }
        }
        let external = format!("{root}/external");
        EngineDirs { root, files, cache, external }
    }
}

/// What the steps after the window opens share.
pub(crate) struct Bringup<'a> {
    pub(crate) opt: &'a Options,
    pub(crate) lib: linker::Library,
    pub(crate) dirs: &'a EngineDirs,
    /// `initializeNativeCode`'s answer; 0 without GameActivity.
    pub(crate) handle: i64,
    pub(crate) width: i32,
    pub(crate) height: i32,
    pub(crate) format: i32,
}

/// `--game-activity`: bring the client up and run it until it stops.
pub(crate) fn bring_up(opt: &Options, lib: linker::Library, signed_in_at_start: bool) -> Result<(), ExitCode> {
    let skip_agdk = std::env::var_os("CORDIAL_SKIP_AGDK").is_some();
    let native = if skip_agdk {
        // ActivityNativeMain, the manifest's real launch target, does
        // not extend GameActivity. Driving both bring-ups at once
        // creates AGDK's game thread, which then reads app-bridge
        // state that only Cordial's calling thread ever touched.
        tracing::info!(target: "startup", "skipping AGDK; driving the app bridge alone");
        None
    } else {
        lib.symbol("Java_com_google_androidgamesdk_GameActivity_initializeNativeCode")
    };
    if skip_agdk {
        drive_bridge_alone(opt, lib);
    }

    // `--app-bridge` enters the same bring-up with no
    // `initializeNativeCode` at all, because the Quest build exports
    // none: its launcher is ActivitySplash -> ActivityNativeMain, the
    // same chain Roblox's own phone build takes on Android (see
    // `cordial_game_activity_start`'s comment), and no GameActivity
    // native exists in that libroblox.so to register.
    match (native, opt.app_bridge) {
        (None, false) if !skip_agdk => {
            tracing::error!(target: "startup", "initializeNativeCode is not exported")
        }
        (None, false) => {}
        (f, _) => start_activity(opt, lib, f, signed_in_at_start)?,
    }
    Ok(())
}

/// `CORDIAL_SKIP_AGDK`: the app bridge with no GameActivity handle behind it.
fn drive_bridge_alone(opt: &Options, lib: linker::Library) {
    // The bridge sequence, without a handle and without AGDK.
    let (rw, rh) = requested_resolution();
    match cordial_runtime::android::open_window(rw, rh, &cordial_shell::host_window::title()) {
        Err(e) => {
            tracing::error!(target: "window", "no window: {e}");
            note_no_window();
        }
        Ok(w) => {
            let (width, height, _) = w.geometry();
            cordial_runtime::android::describe_display(&w);
            let apk_path = asset_folder(&opt.apk);
            // Order taken from a Waydroid capture of the real
            // Android client (docs/traces/render-bringup-sequence.log),
            // which logs:
            //   nativeAppBridgeAppStart
            //   nativeAppBridgeV2Init
            //   nativeAppBridgeStartLuaAppDM
            //   nativeAppBridgeV2StartApp
            // StartLuaAppDM comes BEFORE StartApp. An earlier
            // experiment here swapped them the other way on the
            // strength of a crash appearing to move; the capture
            // says that was backwards.
            //
            // Superseded note: the engine spawns its
            // own 'Main' thread inside nativeGameGlobalInit,
            // which independently races through the same
            // StartLuaAppDM machinery our own explicit call
            // drives. Calling StartAppWithParams — which
            // delivers the surface — *before* StartLuaAppDM
            // lets that background thread's own progress get
            // substantially further (from dying during
            // InitParams reflection to dying during
            // StartAppParams/surface reflection) before it
            // still crashes. Skipping our own StartLuaAppDM
            // call entirely changes nothing, since the engine
            // calls it on that background thread regardless
            // — so it stays here, last, for parity with the
            // engine's own onCreate order, but is provably
            // redundant for this particular crash.
            for (name, run) in [
                ("nativeGameGlobalInit", 0),
                ("nativeUpdateAdapterInit", 0),
                ("nativeAppBridgeV2InitWithParams", 1),
                ("nativeAppBridgeStartLuaAppDM", 0),
                ("nativeAppBridgeV2StartAppWithParams", 2),
            ] {
                let sym = format!("Java_com_roblox_engine_jni_NativeGLInterface_{name}");
                let Some(f) = lib.symbol(&sym) else {
                    tracing::warn!(target: "startup", "{name} not exported");
                    continue;
                };
                let r = match run {
                    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                    1 => unsafe { linker::game_activity::appbridge_init(f, &apk_path, width, height) },
                    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                    2 => unsafe { linker::game_activity::appbridge_start_app(f, &apk_path, width, height) },
                    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                    _ => unsafe { linker::game_activity::appbridge_call_bare(f) },
                };
                match r {
                    Ok(()) => tracing::debug!(target: "startup", "{name} ok"),
                    Err(e) => tracing::warn!(target: "startup", "{name} failed: {e}"),
                }
            }
            tracing::debug!(target: "startup", "pumping for {}s", opt.run_seconds);
            // No AGDK handle on this path — it drives the app
            // bridge directly and never calls
            // initializeNativeCode, so onTouchEventNative etc.
            // are never registered to deliver input to.
            cordial_runtime::android::looper::pump(std::time::Duration::from_secs(opt.run_seconds), None);
        }
    }
}

/// Bring the activity up in the order the engine needs. Returns when the client
/// has stopped, or early when it could not be started.
fn start_activity(
    opt: &Options,
    lib: linker::Library,
    initialize_native_code: Option<*mut std::ffi::c_void>,
    signed_in_at_start: bool,
) -> Result<(), ExitCode> {
    let dirs = EngineDirs::create();
    // Android's framework prepares the UI thread's looper
    // before any app code runs, and AGDK's
    // initializeNativeCode bails out with a zero handle if
    // ALooper_forThread returns null. Nothing else prepares
    // one here.
    if !cordial_runtime::android::looper::prepare_for_current_thread() {
        tracing::error!(target: "startup", "could not prepare a looper for this thread");
        return Err(ExitCode::FAILURE);
    }

    bootstrap::deliver_settings_early(opt, lib);
    configure::set_directories_early(lib, &dirs);
    let bootstrap_installed = bootstrap::install(opt, lib, &dirs);

    // **Before `initializeNativeCode`, not after it.**
    //
    // This sat beside `set_display_size` and ran 153 log
    // lines too late: the engine builds its Configuration
    // during `initializeNativeCode`, so it had already
    // decided night mode was off. The value was correct
    // and arrived after the only reader.
    //
    // Reported as "system preferences for dark is still
    // not making roblox dark" after the value itself was
    // fixed -- the third ordering bug of the day, after the
    // cache directory and the early post, all three being
    // the right answer at the wrong moment.
    //
    // Roblox also asks `SystemThemeProtocol` for it, once
    // the app is up (#128). Logged because "dark mode does
    // not work" is three different failures and this line
    // separates them.
    let dark = cordial_shell::prefers_dark();
    tracing::debug!(target: "startup", "uiMode: night={}", if dark { "yes" } else { "no" });
    linker::game_activity::set_ui_mode_night(if dark { 1 } else { 0 });

    // **The window opens before `initializeNativeCode`.** The
    // engine reads its density once, inside that call, and
    // only a window that is already on screen knows which
    // output it landed on. Asking GDK for a monitor instead
    // gave the first one listed, so on a mixed-scale
    // desktop the interface could start at half or double
    // size. Nothing reaches the engine from the window
    // until it is given a handle below.
    let (rw, rh) = requested_resolution();
    let opened = cordial_runtime::android::open_window(rw, rh, &cordial_shell::host_window::title());
    if let Ok(w) = &opened {
        cordial_runtime::android::describe_display(w);
    }

    let handle = match initialize(opt, initialize_native_code, &dirs, bootstrap_installed) {
        Ok(handle) => handle,
        Err(e) => {
            tracing::error!(target: "startup", "initializeNativeCode failed: {e}");
            return Ok(());
        }
    };
    tracing::debug!(target: "startup", "native handle {handle:#x}");

    // The engine renders into an ANativeWindow, so
    // there has to be a real one before the surface
    // callbacks arrive.
    let window = match opened {
        Ok(w) => w,
        Err(e) => {
            tracing::error!(target: "window", "no window: {e}");
            note_no_window();
            return Ok(());
        }
    };
    let (width, height, format) = window.geometry();
    let up = Bringup { opt, lib, dirs: &dirs, handle, width, height, format };

    // Everything from here on calls into
    // the engine on the assumption it
    // already has its flags -- Sober's own
    // log has `nativeInitClientSettings`
    // preceding all of it by about 100 ms.
    // `bootstrapTheApp` runs on the
    // engine's own thread, concurrently
    // with this one, and nothing ordered
    // the two before this line existed.
    // See `wait_for_settings_delivery` for
    // the race this closes: issues #44,
    // #28 and the X11 arm of #38.
    wait_for_settings_delivery(bootstrap_installed);

    // What the engine is told about its surroundings.
    configure::set_display_size(&up);
    configure::create_directory_tree(&dirs);
    let assets = asset_folder(&opt.apk);
    let engine_version = configure::read_engine_version(opt);
    configure::describe_device(&up);
    configure::init_storage_manager(lib, &dirs);
    configure::set_engine_settings(lib, &dirs, &assets, &engine_version);
    configure::set_directories(lib, &dirs);
    configure::set_web_user_agent(lib);
    configure::wire_cookies(lib);
    configure::init_assets_and_storage(lib, &dirs);
    configure::set_local_storage_handler(lib);
    configure::set_init_params(&up);
    configure::set_orientation(&up);

    // Settings and flags, unless `bootstrapTheApp` has delivered them.
    let delivered = bootstrap::already_delivered();
    if !delivered {
        bootstrap::deliver_settings_now(opt, lib);
    }
    // `CORDIAL_GLOBAL_INIT_EARLY=1` moves the
    // globals ahead of the settings
    // handshake, which is where mocktail
    // puts them.
    //
    // The order below -- globals *after*
    // settings -- came from disassembling the
    // ActivityNativeMain chain, and AGENTS.md
    // records nine consecutive conclusions
    // drawn that way being wrong. The reason
    // to doubt this one specifically is §9's
    // captured stack: the failure reporter is
    // reached through `nativeGameGlobalInit`,
    // so the call Cordial makes last is on the
    // path that announces the verdict.
    //
    // Off by default until it is shown to
    // change something. Shipping an inference
    // as a default is a mistake this file has
    // already made once.
    let globals_early = std::env::var_os("CORDIAL_GLOBAL_INIT_EARLY").is_some();
    if globals_early {
        call_globals(&lib, "early");
    }
    bootstrap::probe_flags(lib);
    if !delivered {
        bootstrap::send_flag_names(opt, lib);
    }
    bootstrap::preload_flag_overrides(opt, lib);
    bootstrap::read_local_flags(lib);

    configure::report_web_natives(lib);
    configure::retry_init(lib);
    input_natives::resolve(lib);
    configure::probe_lua_login(lib);
    configure::fire_activity_lifecycle(lib);
    // Globals before the app bridge:
    // StartLuaAppDM without them crashes on a
    // null JNIEnv the engine expects the
    // globals init to have stored. Skipped
    // when they were already run early.
    if !globals_early {
        call_globals(&lib, "late");
    }

    let apk_path = app_bridge::start(&up);

    report_disk(std::path::Path::new(&dirs.files), DiskMoment::BeforeLaunch);
    if let Err(e) = hand_over_surface(&up) {
        tracing::error!(target: "startup", "lifecycle failed: {e}");
        return Ok(());
    }
    tracing::debug!(target: "startup", "surface handed to the engine");

    late_post::make(opt, lib, signed_in_at_start);
    session::run(&up, &apk_path, &engine_version);
    Ok(())
}

/// `initializeNativeCode`, or, without GameActivity, the one thing it would
/// have triggered. Returns the native handle.
fn initialize(
    opt: &Options,
    initialize_native_code: Option<*mut std::ffi::c_void>,
    dirs: &EngineDirs,
    bootstrap_installed: bool,
) -> Result<i64, String> {
    let files = &dirs.files;
    // Without GameActivity nothing calls `bootstrapTheApp`
    // back, so the settings are delivered here, on this
    // thread, where `initializeNativeCode` would have
    // triggered them. That is ActivityNativeMain's order in
    // the Waydroid capture too: `nativeInitClientSettings`
    // and the flags arrive from Java before
    // `nativeAppBridgeAppStart`. The handle is 0, which every
    // AGDK call below either refuses or is skipped for.
    match initialize_native_code {
        Some(f) if !opt.app_bridge => {
            tracing::debug!(target: "startup", "calling GameActivity.initializeNativeCode");
            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            unsafe { linker::game_activity::initialize(f, &files, &files, &files) }
        }
        _ => {
            tracing::debug!(target: "startup", "app bridge: no GameActivity; delivering settings from this thread");
            if bootstrap_installed {
                run_bootstrap();
            }
            Ok(0)
        }
    }
}

fn hand_over_surface(up: &Bringup) -> Result<(), String> {
    // No AGDK lifecycle to drive without
    // GameActivity: the surface has already
    // gone through StartAppWithParams and
    // UpdateSurfaceApp above, which is all
    // ActivityNativeMain delivers on Android.
    if up.opt.app_bridge {
        tracing::debug!(target: "startup", "app bridge: no AGDK lifecycle; surface delivered through the bridge only");
        return Ok(());
    }
    linker::game_activity::start(up.handle, up.width, up.height, up.format)
}
