//! What the engine is told between the window opening and the app bridge
//! starting: its directories, version, device, cookies and activity.

use std::ffi::c_void;

use cordial_linker_sys as linker;

use crate::activity::{Bringup, EngineDirs};
use crate::args::Options;
use crate::display::{wire_battery_reporting, wire_refresh_rate};
use crate::host::{asset_folder, engine_version};
use crate::natives::{local_storage_set_platform_impl, update_screen_orientation};

/// Where the app tells the engine which directories it owns. A path the engine is
/// not told, it resolves against the working directory. The signatures of its natives
/// come from the APK's dex.
const SETTINGS: &str = "com/roblox/engine/jni/NativeSettingsInterface";

/// Call one start-up native if this build exports it, and log what came of it.
fn call_native(lib: linker::Library, name: &str, call: impl FnOnce(*mut c_void) -> Result<(), String>) {
    match lib.symbol(name) {
        None => tracing::warn!(target: "startup", "{name} not exported"),
        Some(f) => match call(f) {
            Ok(()) => tracing::debug!(target: "startup", "{} ok", name.rsplit('_').next().unwrap_or(name)),
            Err(e) => tracing::warn!(target: "startup", "{name} failed: {e}"),
        },
    }
}

/// The base URL, files and cache directories, before `initializeNativeCode`.
pub(crate) fn set_directories_early(lib: linker::Library, dirs: &EngineDirs) {
    let EngineDirs { files, cache, external, .. } = dirs;
    // The engine has two deadlines inside `initializeNativeCode` that these setters
    // have to beat. It builds `RbxStorage` from the files and the cache directory
    // together, so one of the two is as good as neither; and it composes the flag
    // cache's tombstone path once and keeps it. docs/analysis/flag-init.md §46.
    //
    // `CORDIAL_EARLY_DIRS=off` is the control, `all` or `1` makes every call, and a
    // comma-separated subset of `baseurl`, `files`, `cache`, `external`, `base`
    // picks them one by one.
    let which = std::env::var("CORDIAL_EARLY_DIRS").unwrap_or_else(|_| "files,cache,baseurl".to_string());
    if which == "off" || which == "0" {
        return;
    }
    let want = |k: &str| which == "1" || which == "all" || which.split(',').any(|p| p.trim() == k);
    if let Err(e) = std::fs::create_dir_all(external) {
        tracing::warn!(target: "startup", "could not create {external}: {e}");
    }
    let early: &[(&str, Vec<&str>)] = &[
        // First, because the engine names its local store after the site and loads it
        // once. Set any later, it loads `_appStorage.json` and then saves that over
        // `appStorage.json`, losing everything there. The second string is the API
        // origin, as mocktail passes it; the site given twice stops a join with
        // "Signing in is required".
        ("nativeSetBaseUrl", vec!["https://www.roblox.com/", "https://api.roblox.com/"]),
        ("nativeSetFilesDirectory", vec![files.as_str()]),
        ("nativeSetCacheDirectory", vec![cache.as_str()]),
        ("nativeSetExternalDirectory", vec![external.as_str()]),
        ("nativeSetBaseDataDirectories", vec![files.as_str(), cache.as_str()]),
    ];
    for (name, args) in early {
        let key = name
            .strip_prefix("nativeSet")
            .unwrap_or(name)
            .split("Director")
            .next()
            .unwrap_or(name)
            .to_ascii_lowercase();
        let key = key.strip_suffix("data").unwrap_or(&key);
        if !want(key) {
            continue;
        }
        // The files directory early moves where curl looks for its CA bundle, so
        // without `enter_run_dir`'s link there every HTTPS request would fail. A first
        // launch into an empty asset cache has nothing to link.
        if key == "files" && !std::path::Path::new(&format!("{files}/exe/cacert.pem")).exists() {
            tracing::debug!(
                target: "startup",
                "nativeSetFilesDirectory NOT set early: no {files}/exe/cacert.pem, and early would break HTTPS"
            );
            continue;
        }
        let sym = format!("Java_com_roblox_engine_jni_NativeSettingsInterface_{name}");
        match lib.symbol(&sym) {
            None => tracing::warn!(target: "startup", "{name} not exported (early)"),
            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            Some(f) => match unsafe { linker::game_activity::call_static_strings(f, SETTINGS, args) } {
                Ok(()) => tracing::debug!(target: "startup", "{name} ok (early)"),
                Err(e) => tracing::warn!(target: "startup", "{name} failed (early): {e}"),
            },
        }
    }
}

/// The window's size in pixels and in millimetres.
pub(crate) fn set_display_size(up: &Bringup) {
    let (width, height) = (up.width, up.height);
    // The framework layer's copy, which `DisplayMetrics` and the User-Agent's
    // resolution fields are built from. Without it they say 1280x720.
    linker::game_activity::set_display_size(width, height);
    // The same display in millimetres, for `DeviceUtils`. `(0, 0)` when the
    // compositor reports no physical size, which the engine reads as null and
    // handles.
    let (mm_w, mm_h) = cordial_runtime::android::display_physical_mm().unwrap_or((0, 0));
    linker::game_activity::set_display_physical_mm(mm_w, mm_h);
}

/// Create the directories an Android app would find already there.
pub(crate) fn create_directory_tree(dirs: &EngineDirs) {
    let EngineDirs { root, files, external, .. } = dirs;
    let _ = std::fs::create_dir_all(external);

    // `Context.getFilesDir()` answers with this, so it has to be the value the
    // engine is given.
    cordial_runtime::android::system::set_files_dir(std::path::Path::new(files.as_str()));

    // Part of the app's private data on a real device. `RbxStorage::init` asks how
    // much room it has first, and a `statvfs` of a missing directory fails, so the
    // engine declines to start its storage and says nothing.
    //
    // The list is mocktail's (Apache-2.0, `src/libc_shim/libc_shim.cc`
    // `EnsureDefaultDataLayout`). Created under the working directory as well,
    // because the engine builds some of these paths relative to it.
    for base in [root.as_str(), "."] {
        for rel in [
            "files",
            "cache",
            "shared_prefs",
            "rbx-storage",
            "appData",
            "appData/LocalStorage",
            "appData/rbx-storage",
            "appData/ClientSettings",
            "files/appData",
            "files/appData/LocalStorage",
            "files/appData/OTAPatchBackups",
            "files/appData/rbx-storage",
            "cache/ContentProvider_2",
            "cache/rbx-storage",
            "cache/sounds",
            // The external storage `nativeSetExternalDirectory` names. Whether
            // anything writes here before a game is joined is not established.
            "sdcard/Android/data/com.roblox.client",
            "sdcard/Android/data/com.roblox.client/files",
            "sdcard/Android/data/com.roblox.client/cache",
        ] {
            let _ = std::fs::create_dir_all(format!("{base}/{rel}"));
        }
    }
}

/// Delete the memory profiler files earlier launches left, 100 KB each.
///
/// `memProfStorage<pid>.json` is the last launch's, which the engine reports on and
/// deletes. While its Lua app comes up twice it does that twice over, and the second
/// pass truncates the file under the first one's mapping: a write before it is
/// extended again is a `SIGBUS`, which is how a relaunch crashed. With none left it
/// has nothing to map. What that costs is the engine's report on the last session's
/// memory. `_memProfStorage<pid>.json` is from builds before 0.36.0, which had not
/// told the engine its site; it never looks at those.
///
/// Call it with the profile claimed (ADR-012) and before the engine is loaded, or
/// one of these is a live client's: the engine maps its own as soon as it runs, and
/// looks for the others milliseconds later.
pub(crate) fn remove_old_profiler_files(local_storage: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(local_storage) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let pid = name
            .to_str()
            .and_then(|n| n.strip_prefix('_').unwrap_or(n).strip_prefix("memProfStorage")?.strip_suffix(".json"));
        if pid.is_some_and(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Delete the empty `ContentProvider_<pid>` folders earlier launches left, one each.
///
/// `remove_dir` refuses a folder with anything in it, so only empty ones can go.
/// `ContentProvider_2` is [`create_directory_tree`]'s own. Call it with the profile
/// claimed and before the engine is loaded, as for the profiler files.
pub(crate) fn remove_empty_content_provider_dirs(cache: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(cache) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let pid = name.to_str().and_then(|n| n.strip_prefix("ContentProvider_"));
        if pid.is_some_and(|p| p != "2" && !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit())) {
            let _ = std::fs::remove_dir(entry.path());
        }
    }
}

/// The engine's version from its own binary, empty when it cannot be read.
pub(crate) fn read_engine_version(opt: &Options) -> String {
    let engine_ver = engine_version(&opt.lib_dir).unwrap_or_default();
    // Read by `build_user_agent` in native/init_params.cpp, which has no other
    // route to it.
    if !engine_ver.is_empty() {
        std::env::set_var("CORDIAL_ENGINE_VERSION", &engine_ver);
    }
    if engine_ver.is_empty() {
        tracing::warn!(target: "startup", "engine version not readable from libroblox.so; not setting one");
    } else {
        tracing::info!(target: "startup", "engine version {engine_ver} (read from the binary)");
    }
    engine_ver
}

/// The device, its display and its battery.
pub(crate) fn describe_device(up: &Bringup) {
    let (lib, width, height) = (up.lib, up.width, up.height);
    if let Some(f) = lib.symbol("Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetDeviceInfo") {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::set_device_info(f, width, height) } {
            Ok(()) => tracing::debug!(target: "startup", "device info set"),
            Err(e) => {
                tracing::warn!(target: "startup", "nativeSetDeviceInfo failed: {e}")
            }
        }
    }

    wire_refresh_rate(lib);
    wire_battery_reporting(lib);
}

/// The content store: the engine reports "RbxStorage is not initialized" on every run
/// without this.
pub(crate) fn init_storage_manager(lib: linker::Library, dirs: &EngineDirs) {
    let EngineDirs { files, cache, .. } = dirs;
    if let Some(f) = lib.symbol("Java_com_roblox_client_LocalStorageManager_initStorageManagerNativeV3") {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::init_storage_manager(f, &files, &cache) } {
            Ok(()) => {
                tracing::debug!(target: "startup", "storage manager initialised")
            }
            Err(e) => {
                tracing::warn!(target: "startup", "initStorageManagerNativeV3 failed: {e}")
            }
        }
    } else {
        tracing::warn!(target: "startup", "initStorageManagerNativeV3 not exported");
    }
}

/// The app policy, preferences file, asset path, version and channel.
pub(crate) fn set_engine_settings(lib: linker::Library, dirs: &EngineDirs, assets: &str, engine_version: &str) {
    let channel = std::env::var("CORDIAL_CHANNEL").unwrap_or_else(|_| "production".into());
    // `INFERRED`: no capture names the preferences file. This is where the engine
    // already writes it of its own accord (#5).
    let prefs = format!("{}/appData/GlobalBasicSettings_13.xml", dirs.files);
    let settings: &[(&str, &str, &str)] = &[
        (
            // Relative because the real client logs it relative: it resolves under the
            // asset root. GlobalDist, of the three the APK ships, because the
            // capture uses it and the client's User-Agent names it.
            "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetDefaultAppPolicyFile",
            SETTINGS,
            "content/guac/defaultConfigs/GuacDefaultPolicy-GlobalDist.json",
        ),
        ("Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetPreferencesFile", SETTINGS, prefs.as_str()),
        (
            "Java_com_roblox_client_startup_MainGameActivity_nativeSetAssetPath",
            "com/roblox/client/startup/MainGameActivity",
            assets,
        ),
        (
            "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetRobloxVersion",
            SETTINGS,
            // Read out of the binary, never a literal: see `host::engine_version`.
            engine_version,
        ),
        (
            // The channel platform of the application. The real app passes
            // `GoogleAndroidApp`, which is in the dex and not in libroblox.so.
            // `AndroidApp` is a different thing, the name client_settings.rs
            // fetches the settings document under.
            "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeOverrideChannelPlatformName",
            SETTINGS,
            "GoogleAndroidApp",
        ),
        (
            "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetRobloxChannel",
            SETTINGS,
            // Sober's engine log says `The channel is production` on the same APK.
            // With an empty string the engine logged no `ClientRunInfo` at all.
            channel.as_str(),
            // `nativeSetBaseUrl` is not here because this is too late for it; see
            // `set_directories_early`.
        ),
    ];
    for (name, cls, value) in settings {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        call_native(lib, name, |f| unsafe { linker::game_activity::call_static_strings(f, cls, &[*value]) });
    }
}

/// All four directories, the early ones again, now that the engine is initialised.
pub(crate) fn set_directories(lib: linker::Library, dirs: &EngineDirs) {
    let EngineDirs { files, cache, external, .. } = dirs;
    let dirs: &[(&str, &[&str])] = &[
        ("Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetFilesDirectory", &[files]),
        ("Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetCacheDirectory", &[cache]),
        ("Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetExternalDirectory", &[external]),
        ("Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetBaseDataDirectories", &[files, cache]),
    ];
    for (name, args) in dirs {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        call_native(lib, name, |f| unsafe { linker::game_activity::call_static_strings(f, SETTINGS, args) });
    }
}

/// `setWebviewUserAgent`, with the string `InitParams.userAgent` was built with.
pub(crate) fn set_web_user_agent(lib: linker::Library) {
    // Read back from native/init_params.cpp's `build_user_agent` rather than built
    // again, so the engine and the desktop web view cannot disagree about what this
    // client claims to be. The engine can ask for this value too
    // (`getWebViewUserAgent`); nothing shows that it asks before a window opens, so
    // it is told here.
    match cordial_runtime::webview::user_agent() {
        None => tracing::warn!(
            target: "webview",
            "could not read the User-Agent back from \
             native/init_params.cpp; not calling setWebviewUserAgent"
        ),
        Some(ua) => match lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_setWebviewUserAgent") {
            None => tracing::warn!(
                target: "webview",
                "setWebviewUserAgent not exported by this build"
            ),
            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            Some(f) => match unsafe {
                linker::game_activity::call_static_strings(f, "com/roblox/engine/jni/NativeGLInterface", &[ua.as_str()])
            } {
                Ok(()) => {
                    tracing::debug!(target: "webview", "setWebviewUserAgent ok")
                }
                Err(e) => tracing::warn!(
                    target: "webview",
                    "setWebviewUserAgent failed: {e}"
                ),
            },
        },
    }
}

/// Resolve the cookie natives and listen for changes to the engine's jar.
pub(crate) fn wire_cookies(lib: linker::Library) {
    // The engine keeps its cookie jar in memory only: on Android the Java side
    // persists it and hands it back at startup. The handler is registered as early
    // as it resolves, because one registered after a `Set-Cookie` never hears of
    // it. Restoring has to wait for the app bridge (`app_bridge::restore_cookies`).
    if cordial_runtime::cookies::enabled() {
        match lib.symbol("Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetMultipleCookies") {
            None => tracing::warn!(
                target: "cookies",
                "[cookies] nativeSetMultipleCookies not exported; a saved session cannot be restored"
            ),
            // SAFETY: the symbol resolved under its own name, so it is the static native
            // this signature describes.
            Some(f) => unsafe { cordial_runtime::cookies::set_push(f) },
        }
        match lib.symbol("Java_com_roblox_engine_jni_NativeSettingsInterface_nativeGetCookiesForDomain") {
            None => tracing::warn!(
                target: "cookies",
                "[cookies] nativeGetCookiesForDomain not exported; a session cannot be saved"
            ),
            // SAFETY: as above.
            Some(f) => unsafe { cordial_runtime::cookies::set_pull(f) },
        }

        // The engine's own notification that its jar changed. It fires on a signed-out
        // start too, for the device and tracking cookies.
        match lib.symbol("Java_com_roblox_universalapp_cookie_JNICookieProtocol_updateOnSetCookieHandler") {
            None => tracing::warn!(
                target: "cookies",
                "[cookies] updateOnSetCookieHandler not exported; cookie changes will not be noticed"
            ),
            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            Some(f) => match unsafe {
                linker::game_activity::cookies_register_handler(f, cordial_runtime::cookies::observe_host)
            } {
                Ok(()) => tracing::debug!(target: "cookies", "[cookies] OnSetCookieHandler registered"),
                Err(e) => tracing::warn!(target: "cookies", "[cookies] updateOnSetCookieHandler failed: {e}"),
            },
        }
    } else {
        tracing::info!(target: "cookies", "[cookies] persistence off (CORDIAL_SKIP_COOKIES)");
    }
}

pub(crate) fn init_assets_and_storage(lib: linker::Library, dirs: &EngineDirs) {
    call_native(lib, "Java_com_roblox_client_JNIAAssetManagerSetup_initNative", |f| {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        unsafe { linker::game_activity::asset_manager_init(f) }
    });
    call_native(lib, "Java_com_roblox_client_LocalStorageManager_initStorageManagerNativeV3", |f| {
        // SAFETY: as above.
        unsafe { linker::game_activity::storage_init(f, &dirs.files, &dirs.cache) }
    });
}

/// `ILocalStorageHandlerCore.setPlatformImpl`: the secure values local_storage.rs
/// keeps. Without it the engine warns `Not available on the current platform`, and it
/// does not on its own produce an `rbx-storage.db` (docs/analysis/flag-init.md §40).
pub(crate) fn set_local_storage_handler(lib: linker::Library) {
    match lib.symbol(
        "Java_com_roblox_protocols_localstorageplatforminterface_generated_ILocalStorageHandlerCore_setPlatformImpl",
    ) {
        None => tracing::warn!(target: "startup", "setPlatformImpl not exported"),
        Some(f) => match local_storage_set_platform_impl(f) {
            Ok(()) => tracing::debug!(target: "startup", "setPlatformImpl ok"),
            Err(e) => {
                tracing::warn!(target: "startup", "setPlatformImpl failed: {e}")
            }
        },
    }
}

pub(crate) fn set_init_params(up: &Bringup) {
    let (opt, lib, width, height) = (up.opt, up.lib, up.width, up.height);
    if let Some(p) = lib.symbol("Java_com_roblox_client_startup_MainGameActivity_nativeAppBridgeSetInitParams") {
        // `PlatformParams.assetFolderPath` takes the unpacked `content` directory, as
        // the app bridge does. The `.apk` would make every path the engine builds from
        // it a file inside a file.
        match unsafe { linker::game_activity::set_init_params(p, &asset_folder(&opt.apk), width, height) } {
            Ok(()) => tracing::debug!(target: "startup", "init params set"),
            Err(e) => tracing::warn!(target: "startup", "init params failed: {e}"),
        }
    }
}

/// `NativeInputInterface.nativeUpdateScreenOrientation(I)V`, which mocktail calls
/// between `initializeNativeCode` and the settings (docs/analysis/flag-init.md §16).
pub(crate) fn set_orientation(up: &Bringup) {
    let (lib, width, height) = (up.lib, up.width, up.height);
    if let Some(f) = lib.symbol("Java_com_roblox_engine_jni_NativeInputInterface_nativeUpdateScreenOrientation") {
        match update_screen_orientation(f, width, height) {
            Ok(()) => tracing::debug!(target: "startup", "screen orientation set"),
            Err(e) => tracing::warn!(
                target: "startup",
                "nativeUpdateScreenOrientation failed: {e}"
            ),
        }
    } else {
        tracing::warn!(target: "startup", "nativeUpdateScreenOrientation not exported");
    }
}

/// Log what the web window's protocol and message bus look like in this build.
pub(crate) fn report_web_natives(lib: linker::Library) {
    // The in-experience web window's vocabulary. Every name here is a getter
    // returning a constant the engine already holds, so this changes no state.
    {
        let v = cordial_runtime::webview::read_vocabulary(|name| lib.symbol(name));
        cordial_runtime::webview::report(&v);
    }

    // The transport for it, `MessageBus.getMessageId` and
    // `MessageBus.doSubscribeRaw`. Resolved and reported only: see webview.rs for
    // why `getMessageId` is not called from here.
    {
        let n = cordial_runtime::webview::find_bus_natives(|name| lib.symbol(name));
        cordial_runtime::webview::report_bus_natives(&n);
    }
}

/// Kick the engine's initialisation once everything it depends on is in place.
pub(crate) fn retry_init(lib: linker::Library) {
    if let Some(f) = lib.symbol("Java_com_roblox_client_startup_MainGameActivity_nativeRetryInit") {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::call_bare(f) } {
            Ok(()) => tracing::debug!(target: "startup", "retryInit ok"),
            Err(e) => tracing::warn!(target: "startup", "retryInit failed: {e}"),
        }
    }
}

/// `CORDIAL_SIGNIN_PROBE`: ask the engine whether the Lua app shell renders its login
/// rather than a web view (docs/design/sign-in.md). It only reads a boolean.
pub(crate) fn probe_lua_login(lib: linker::Library) {
    if std::env::var_os("CORDIAL_SIGNIN_PROBE").is_some() {
        match lib.symbol("Java_com_roblox_engine_jni_NativeSettingsInterface_nativeIsLuaLoginEnabled") {
            None => tracing::warn!(
                target: "identity",
                "nativeIsLuaLoginEnabled not exported"
            ),
            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            Some(f) => match unsafe { linker::game_activity::call_static_bare_bool(f, SETTINGS) } {
                Ok(v) => tracing::info!(
                    target: "identity",
                    "nativeIsLuaLoginEnabled() -> {v}"
                ),
                Err(e) => tracing::warn!(
                    target: "identity",
                    "nativeIsLuaLoginEnabled() failed: {e}"
                ),
            },
        }
    }
}

/// Android's `Application.ActivityLifecycleCallbacks`, in order. The engine stores
/// per-Activity context as these fire; without them the game thread holds a null
/// JNIEnv.
pub(crate) fn fire_activity_lifecycle(lib: linker::Library) {
    const PREFIX: &str = "Java_com_roblox_universalapp_activitylifecyclecallbacks_JNIActivityLifecycleCallbacks_";
    let activity = "com.roblox.client.ActivityNativeMain";
    let mut fired = 0;
    for stage in [
        "nativeOnPreCreated",
        "nativeOnCreated",
        "nativeOnPostCreated",
        "nativeOnPreStarted",
        "nativeOnStarted",
        "nativeOnPostStarted",
        "nativeOnPreResumed",
        "nativeOnResumed",
        "nativeOnPostResumed",
    ] {
        if let Some(f) = lib.symbol(&format!("{PREFIX}{stage}")) {
            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            match unsafe { linker::game_activity::activity_lifecycle(f, activity) } {
                Ok(()) => fired += 1,
                Err(e) => {
                    tracing::warn!(target: "startup", "{stage} failed: {e}")
                }
            }
        }
    }
    tracing::debug!(target: "startup", "activity lifecycle: {fired}/9 fired");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_empty_content_provider_folders_of_earlier_launches_are_deleted() {
        let dir = std::env::temp_dir().join(format!("cordial-content-provider-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let kept = ["ContentProvider_", "ContentProvider_1x", "ContentProvider_2", "ContentProvider_9", "rbx-storage"];
        for name in kept.iter().chain(&["ContentProvider_7", "ContentProvider_1234567"]) {
            std::fs::create_dir_all(dir.join(name)).unwrap();
        }
        std::fs::write(dir.join("ContentProvider_9/content"), "x").unwrap();
        remove_empty_content_provider_dirs(&dir);
        let mut left: Vec<_> =
            std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, kept);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_earlier_launches_profiler_files_are_deleted() {
        let dir = std::env::temp_dir().join(format!("cordial-orphaned-profiler-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let kept = [
            "_appStorage.json",
            "_memProfStorage.json",
            "_memProfStorage1x.json",
            "appStorage.json",
            "memProfStorage.json",
        ];
        for name in kept.iter().chain(&["_memProfStorage7.json", "memProfStorage7.json", "memProfStorage1234567.json"])
        {
            std::fs::write(dir.join(name), "x").unwrap();
        }
        remove_old_profiler_files(&dir);
        let mut left: Vec<_> =
            std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().into_string().unwrap()).collect();
        left.sort();
        assert_eq!(left, kept);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
