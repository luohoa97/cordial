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
use crate::shutdown::{note_no_window, note_not_started};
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
        // `initStorageManagerNativeV3` takes two directories, `<app>/files` and
        // `<app>/cache` on Android (docs/traces/), and expects both to exist.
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
    if std::env::var_os("CORDIAL_SKIP_AGDK").is_some() {
        // ActivityNativeMain, the manifest's real launch target, does not extend
        // GameActivity. Driving both bring-ups at once creates AGDK's game thread,
        // which reads app-bridge state only this thread has touched.
        tracing::info!(target: "startup", "skipping AGDK; driving the app bridge alone");
        drive_bridge_alone(opt, lib);
        return Ok(());
    }
    let native = lib.symbol("Java_com_google_androidgamesdk_GameActivity_initializeNativeCode");

    // `--app-bridge` goes on with no `initializeNativeCode`: the Quest build
    // exports none, because its launcher is ActivityNativeMain and there is no
    // GameActivity native in that libroblox.so to register.
    match (native, opt.app_bridge) {
        (None, false) => {
            tracing::error!(target: "startup", "initializeNativeCode is not exported");
            note_not_started();
        }
        (f, _) => start_activity(opt, lib, f, signed_in_at_start)?,
    }
    Ok(())
}

/// `CORDIAL_SKIP_AGDK`: the app bridge with no GameActivity handle behind it.
fn drive_bridge_alone(opt: &Options, lib: linker::Library) {
    // The bridge sequence, without a handle and without AGDK.
    let (rw, rh) = requested_resolution();
    match cordial_runtime::android::open_window(rw, rh, &cordial_window::host_window::title()) {
        Err(e) => {
            tracing::error!(target: "window", "no window: {e}");
            note_no_window();
        }
        Ok(w) => {
            let (width, height, _) = w.geometry();
            cordial_runtime::android::describe_display(&w);
            let apk_path = asset_folder(&opt.apk);
            // The order of docs/traces/render-bringup-sequence.log: StartLuaAppDM comes
            // before StartApp.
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
            // No AGDK handle on this path, so there is nothing to deliver input to.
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
    // `initializeNativeCode` returns a zero handle if this thread has no looper.
    // Android's framework prepares one before any app code runs; nothing else does
    // here.
    if !cordial_runtime::android::looper::prepare_for_current_thread() {
        tracing::error!(target: "startup", "could not prepare a looper for this thread");
        return Err(ExitCode::FAILURE);
    }

    // Before the directories are set, which is when the engine loads its storage.
    // The record sits in the engine's data so that clearing one clears the other.
    let dark = cordial_window::prefers_dark();
    let data = cordial_runtime::profile::engine_data();
    match cordial_runtime::roblox_theme::default_to_system(
        &data.join("files/appData/LocalStorage/appStorage.json"),
        &data.join("theme-accounts"),
        dark,
    ) {
        Ok(0) => {}
        Ok(n) => tracing::info!(target: "startup", "Mode set to System for {n} account(s) new to this profile"),
        Err(e) => tracing::warn!(target: "startup", "could not set Mode to System for new accounts: {e}"),
    }

    cordial_runtime::frame_cap::prepare(&data.join("files/appData/GlobalBasicSettings_13.xml"));

    bootstrap::deliver_settings_early(opt, lib);
    configure::set_directories_early(lib, &dirs);
    let bootstrap_installed = bootstrap::install(opt, lib, &dirs);

    // Before `initializeNativeCode`, which builds the engine's Configuration and is
    // the only reader. Roblox also asks `SystemThemeProtocol` once the app is up
    // (#128); this line in the log tells the two apart.
    tracing::debug!(target: "startup", "uiMode: night={}", if dark { "yes" } else { "no" });
    linker::game_activity::set_ui_mode_night(if dark { 1 } else { 0 });

    // The window opens before `initializeNativeCode`, where the engine reads its
    // density once: only a window already on screen knows which output it is on, and
    // so which scale. The engine sees nothing of the window until `start` below.
    let (rw, rh) = requested_resolution();
    let opened = cordial_runtime::android::open_window(rw, rh, &cordial_window::host_window::title());
    if let Ok(w) = &opened {
        cordial_runtime::android::describe_display(w);
    }

    let handle = match initialize(opt, initialize_native_code, &dirs, bootstrap_installed) {
        Ok(handle) => handle,
        Err(e) => {
            tracing::error!(target: "startup", "initializeNativeCode failed: {e}");
            note_not_started();
            return Ok(());
        }
    };
    tracing::debug!(target: "startup", "native handle {handle:#x}");

    // The engine renders into an ANativeWindow, so there has to be a real one before
    // the surface callbacks arrive.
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

    // Everything from here on calls into the engine on the assumption that it has
    // its flags, and `bootstrapTheApp` runs on the engine's own thread. See
    // `wait_for_settings_delivery` for the race.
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
    // EXPERIMENTAL, off by default. `CORDIAL_GLOBAL_INIT_EARLY=1` runs the globals
    // before the flags, where mocktail has them: the flags failure reporter is
    // reached through `nativeGameGlobalInit` (docs/analysis/flag-init.md §9).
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
    // Before the app bridge: StartLuaAppDM without the globals crashes on a null
    // JNIEnv the engine expects them to have stored.
    if !globals_early {
        call_globals(&lib, "late");
    }

    let apk_path = app_bridge::start(&up);

    report_disk(std::path::Path::new(&dirs.files), DiskMoment::BeforeLaunch);
    if let Err(e) = hand_over_surface(&up) {
        tracing::error!(target: "startup", "lifecycle failed: {e}");
        note_not_started();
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
    // Without GameActivity nothing calls `bootstrapTheApp` back, so the settings are
    // delivered here, on this thread, before the bridge starts, as ActivityNativeMain
    // does on Android. Every AGDK call refuses or is skipped for the handle 0.
    match initialize_native_code {
        Some(f) if !opt.app_bridge => {
            tracing::debug!(target: "startup", "calling GameActivity.initializeNativeCode");
            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            unsafe { linker::game_activity::initialize(f, files, files, files) }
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
    // Without GameActivity there is no AGDK lifecycle: StartAppWithParams and
    // UpdateSurfaceApp have delivered the surface, as ActivityNativeMain does.
    if up.opt.app_bridge {
        tracing::debug!(target: "startup", "app bridge: no AGDK lifecycle; surface delivered through the bridge only");
        return Ok(());
    }
    linker::game_activity::start(up.handle, up.width, up.height, up.format)
}
