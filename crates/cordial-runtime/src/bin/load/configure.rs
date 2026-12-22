//! What the engine is told between the window opening and the app bridge
//! starting: its directories, version, device, cookies and activity.

use std::ffi::c_void;

use cordial_linker_sys as linker;

use crate::activity::{Bringup, EngineDirs};
use crate::args::Options;
use crate::display::{wire_battery_reporting, wire_refresh_rate};
use crate::host::{asset_folder, engine_version};
use crate::natives::{local_storage_set_platform_impl, update_screen_orientation};

// `NativeSettingsInterface` — where the
// app tells the engine which directories
// it owns. Nothing here called these, so
// the engine resolved every path it built
// from them against the working
// directory: `./appData`, `cache`,
// `http`, `sounds`. The capture shows the
// real client using absolute paths under
// its own storage for all of them.
// Signatures read out of the shipping
// APK's dex.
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
    // EXPERIMENTAL, `CORDIAL_EARLY_DIRS=1`: the four
    // `NativeSettingsInterface` directory setters here,
    // rather than only after `initializeNativeCode` has
    // returned.
    //
    // The engine composes the flag cache's tombstone path
    // once, during `postClientSettingsLoadedInitialization3`
    // — which the engine calls from `bootstrapTheApp`,
    // inside the `initializeNativeCode` below — and then
    // keeps it. A `CORDIAL_TRACE_PATHS=1` run shows
    // `fopen("cache/tombstone.dat") = null` 667 ms before
    // `nativeSetCacheDirectory ok`, and that same relative
    // path written again 5.2 s after it, while
    // `flag_cache.dat` in the same run is absolute because
    // the writer rebuilds that path per call. So the
    // tombstone records what the engine's cache directory
    // was at bootstrap time, and under Cordial that is the
    // empty string.
    //
    // **This is what finally brings `RbxStorage` up.**
    // `files` and `cache` both set here, and a real
    // `rbx-storage.db` with rows appears: five runs out of
    // five, against eight in the same session that produced
    // none — four with this off, two with only `cache`
    // early and two with only `files` early
    // (docs/analysis/flag-init.md §46). Neither directory
    // alone does it. The engine builds its content store
    // out of a permanent cache under the files directory
    // and a temporary one under the cache directory, so
    // being handed one of the two is being handed neither.
    //
    // Defaults to `files,cache` for that reason, plus
    // `baseurl`, which is not a directory but has the same
    // deadline; its own comment is in the list below.
    // `CORDIAL_EARLY_DIRS=off` is the control; `all` (or
    // `1`) makes every call; a comma-separated subset of
    // `baseurl`, `files`, `cache`, `external`, `base` picks
    // them individually, which is how the attribution above
    // was made.
    //
    // The earlier note here claimed 25 runs with only
    // `cache` early produced a store and that `cache` was
    // "the only one of the four that storage needs". Both
    // halves are withdrawn: no data root on this machine
    // holds a store from such a run, and `cache` alone was
    // re-run twice here and produced none. What `cache`
    // alone does produce is the absolute tombstone path,
    // which is what §44.8 partitioned on -- so the
    // tombstone form is a co-symptom of an early cache
    // directory and not a marker for the store, and a run
    // with `tomb=ABS` and no database is now on record.
    //
    // Why the tombstone moves at all, kept because it is
    // measured and still true: the engine composes that
    // path once, during
    // `postClientSettingsLoadedInitialization3` inside the
    // `initializeNativeCode` below, and then keeps it. A
    // `CORDIAL_TRACE_PATHS=1` run shows
    // `fopen("cache/tombstone.dat") = null` 667 ms before
    // `nativeSetCacheDirectory ok`, and the same relative
    // path written again 5.2 s after it, while
    // `flag_cache.dat` in that run is absolute because its
    // writer rebuilds the path per call.
    //
    // **`files` early needs the trust store**, which is why
    // `enter_run_dir` links `cacert.pem` under the files
    // directory as well as the run directory. Measured, in
    // this session, by gating that one link off and
    // changing nothing else: `error adding trust anchors
    // from file`, a hundred HTTP error lines, and a run
    // that never reaches the landing page. So the early
    // `files` call is skipped when that link is not in
    // place rather than silently taking HTTPS down with it
    // -- the bundle is extracted from the APK by
    // `asset_folder`, which does not run until the app
    // bridge, so a first launch into an empty asset cache
    // has no `cacert.pem` to link at all.
    let which = std::env::var("CORDIAL_EARLY_DIRS").unwrap_or_else(|_| "files,cache,baseurl".to_string());
    if which == "off" || which == "0" {
        return;
    }
    let want = |k: &str| which == "1" || which == "all" || which.split(',').any(|p| p.trim() == k);
    if let Err(e) = std::fs::create_dir_all(external) {
        tracing::warn!(target: "startup", "could not create {external}: {e}");
    }
    let early: &[(&str, Vec<&str>)] = &[
        // The engine names its local store after the
        // site, and before it knows the site that is
        // `_appStorage.json`. It loads the store once,
        // inside `initializeNativeCode`, so this must
        // come first: set any later, it loads the
        // wrong file and then saves it over
        // `appStorage.json`, losing everything there.
        // The second string is the API origin, as
        // mocktail passes it; the site given twice
        // stops a join with "Signing in is required".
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
        // See the note above: the files directory early
        // moves where curl looks for its CA bundle, so
        // without the link there this call is the
        // difference between a working client and one
        // whose every HTTPS request fails.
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
    // And the framework layer, which had no
    // way to be told at all: the C++ setter
    // behind this was never `extern "C"`, so
    // `DisplayMetrics`, the User-Agent
    // resolution fields and everything else
    // built on it reported the compiled
    // 1280x720 whatever the window was
    // doing. Harmless at the default
    // resolution, which is why it survived
    // this long, and wrong by the whole
    // difference once anyone goes fullscreen.
    linker::game_activity::set_display_size(width, height);
    // And the same display in millimetres,
    // for `DeviceUtils`. Beside the pixel
    // size because they are one fact about
    // one output and the comment above is
    // about what happens when the two
    // halves of such a fact drift apart.
    //
    // `(0, 0)` when the compositor reports
    // no physical size, which the engine
    // reads as null and already handles.
    // The alternative is not calling this
    // at all, which leaves the same zeroes
    // and says less.
    let (mm_w, mm_h) = cordial_runtime::android::display_physical_mm().unwrap_or((0, 0));
    linker::game_activity::set_display_physical_mm(mm_w, mm_h);
}

/// Create the directories an Android app would find already there.
pub(crate) fn create_directory_tree(dirs: &EngineDirs) {
    let EngineDirs { root, files, external, .. } = dirs;
    let _ = std::fs::create_dir_all(external);

    // And tell the framework layer the same
    // thing, before anything asks it.
    //
    // `Context.getFilesDir()` was answering
    // from a hardcoded
    // `cordial/instances/default/data` -- the
    // layout ADR-012 replaced -- which follows
    // no profile and so gave every profile the
    // same wrong directory. Passing the value
    // the engine is about to be given means the
    // two cannot disagree.
    cordial_runtime::android::system::set_files_dir(std::path::Path::new(files.as_str()));

    // The directory layout Android would
    // already have, created before the engine
    // looks for it.
    //
    // `RbxStorage::init` reports
    // `availableDiskSpace` as part of starting,
    // so storage asks the filesystem how much
    // room it has before it builds anything --
    // and a `statvfs` of a directory that does
    // not exist fails. On a real device these
    // directories are part of the app's private
    // data layout and are simply there. Under
    // Cordial nothing had ever created them, so
    // the engine stat'd a missing path and
    // declined to initialise, silently: a
    // `CORDIAL_TRACE_PATHS=1` run intercepts
    // 19,296 path calls and **not one** contains
    // `rbx-storage`. Storage was not failing, it
    // was never attempting.
    //
    // The list is mocktail's (Apache-2.0,
    // `src/libc_shim/libc_shim.cc`
    // `EnsureDefaultDataLayout`), which creates
    // exactly these and whose own tests assert
    // `statvfs`/`statfs` succeed on the
    // `rbx-storage` path. Two of them --
    // `appData/LocalStorage` and
    // `appData/OTAPatchBackups` -- were already
    // visible as failed opens in Cordial's own
    // path trace, which should have been the
    // clue.
    //
    // Created under the process working
    // directory as well as the data root,
    // because the engine builds some of these
    // paths relatively -- the same trace shows
    // `fopen("cache/tombstone.dat")` and
    // `fopen("./appData/ClientSettings/…")`
    // beside absolute forms of the same files.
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
            // The external-storage tree,
            // the three of mocktail's list
            // Cordial had not taken. The
            // engine reaches external
            // storage through
            // `nativeSetExternalDirectory`,
            // which Cordial answers, but
            // answering with a path whose
            // directories do not exist is
            // the same shape of bug as the
            // failed opens above: the call
            // succeeds and the first write
            // under it does not. Whether
            // anything writes there on a
            // landing-page run is not
            // established; these cost three
            // mkdirs and remove the
            // question.
            "sdcard/Android/data/com.roblox.client",
            "sdcard/Android/data/com.roblox.client/files",
            "sdcard/Android/data/com.roblox.client/cache",
        ] {
            let _ = std::fs::create_dir_all(format!("{base}/{rel}"));
        }
    }
}

/// The engine's version from its own binary, empty when it cannot be read.
pub(crate) fn read_engine_version(opt: &Options) -> String {
    let engine_ver = engine_version(&opt.lib_dir).unwrap_or_default();
    // Read by `build_user_agent` on the C++
    // side, which has no other route to it.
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

    // What the display can do, alongside
    // the device info just above -- see
    // `wire_refresh_rate` for what this
    // does and does not establish.
    wire_refresh_rate(lib);

    // The battery, once, alongside the
    // display facts just wired above --
    // see `wire_battery_reporting` for
    // what this does and does not
    // establish about it mattering.
    wire_battery_reporting(lib);
}

// The content store, after the
// directories above are set and before
// anything asks for an asset. The engine
// reports "RbxStorage is not initialized"
// on every run without this.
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
    // The preferences file. `INFERRED`: no
    // capture line names it, unlike the app
    // policy below. The path is where the
    // engine already writes
    // `GlobalBasicSettings_13.xml` of its own
    // accord, so this tells it the name it
    // had picked anyway rather than moving
    // anything. If it turns out to change
    // nothing, say so and delete it — issue
    // #5 asks for that answer, not for the
    // call.
    let prefs = format!("{}/appData/GlobalBasicSettings_13.xml", dirs.files);
    let settings: &[(&str, &str, &str)] = &[
        (
            // **The one difference from Sober
            // that is established rather than
            // suspected.** Sober's own log
            // reports
            //
            //   rbx.JNIRobloxSettings: Setting
            //   default app policy file:
            //   content/guac/defaultConfigs/
            //   GuacDefaultPolicy-GlobalDist.json
            //
            // and `docs/traces/` shows the real
            // Android client logging that exact
            // line. Cordial never called this,
            // so the engine ran with no app
            // policy at all.
            //
            // Relative, not absolute, because
            // both the capture and Sober log it
            // relative — it resolves under the
            // asset root that
            // `nativeSetAssetPath` sets, and
            // the APK carries the file at
            // `assets/content/guac/...`.
            //
            // GlobalDist of the three the APK
            // ships (CJVDist and VNGGamesDist
            // are the other two) because that
            // is the one the capture uses and
            // the one named in the real
            // client's User-Agent as
            // `(GlobalDist; GooglePlayStore)`.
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
            // Read out of the binary by
            // `engine_version`. See there for
            // why this is no longer a literal.
            engine_version,
        ),
        (
            // The engine fetches its own
            // settings from
            // `clientsettingscdn.roblox.com/v2/
            // settings-compressed/application/
            // <name>.zst` and was asking for
            // `application/.zst` -- an EMPTY
            // name -- then taking the 403 and
            // reporting `Could not fetch
            // settings`. It does not know what
            // application it is because
            // nothing told it. `AndroidApp` is
            // not a guess: it is the name
            // `client_settings.rs` established
            // by experiment, where
            // AndroidClient, AndroidPlayer,
            // AndroidClientSettings and
            // AndroidAppSettings all return
            // HTTP 400 "The application name is
            // invalid" and this one returns the
            // real document. Verified again
            // here: that URL with `AndroidApp`
            // serves 302080 bytes.
            // ...and the reasoning above,
            // which is preserved because it
            // is still true, belongs to a
            // different question. That URL
            // is where the *settings
            // document* is fetched from and
            // `AndroidApp` is the right
            // application name for it. This
            // call is not that. It tells the
            // engine which channel platform
            // the *application* is, and the
            // two got conflated.
            //
            // `GoogleAndroidApp` is what the
            // real app passes, read out of
            // the dex rather than guessed:
            // the literal appears twice
            // there and zero times in
            // `libroblox.so`, while
            // `AndroidApp` appears three
            // times in the engine and zero
            // in the dex. Two strings, two
            // jobs, and this one had the
            // other's value.
            //
            // mocktail passes
            // `GoogleAndroidApp` here and
            // reaches `RbxStorage::init`;
            // Cordial passed `AndroidApp`
            // and does not. Whether that is
            // why is **not** established --
            // see the run recorded in the
            // commit, which changed nothing
            // measurable.
            "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeOverrideChannelPlatformName",
            SETTINGS,
            "GoogleAndroidApp",
        ),
        (
            "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetRobloxChannel",
            SETTINGS,
            // "the live channel is the empty
            // one" was wrong. Sober's engine
            // log says `The channel is
            // production` on the same APK, and
            // with the empty string the engine
            // wrote a `channel` preference with
            // an empty value and logged no
            // `ClientRunInfo` at all.
            channel.as_str(),
            // `nativeSetBaseUrl` is not here
            // because this is too late for it.
            // See the `CORDIAL_EARLY_DIRS`
            // block above.
        ),
    ];
    for (name, cls, value) in settings {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        call_native(lib, name, |f| unsafe { linker::game_activity::call_static_strings(f, cls, &[*value]) });
    }
}

/// The four directories, again, now that the engine is initialised.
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
    // `setWebviewUserAgent`, told the
    // same string `InitParams.userAgent`
    // just above was built with --
    // `cordial_runtime::webview::user_agent`
    // reads it back out of
    // `native/init_params.cpp`'s
    // `build_user_agent` rather than
    // recomputing it, so the engine and
    // the desktop web view
    // (`cordial_shell::webview::open`,
    // fed the same string through
    // `to_shell_request`) cannot disagree
    // about what this client claims to
    // be. `getWebViewUserAgent()V` on
    // `NativeGLJavaInterface` is the
    // engine's own *request* for this
    // value (`native/android_classes.cpp`,
    // still unanswered there, correctly —
    // see that hook's own doc) and this
    // call does not wait for it: nothing
    // established that request fires
    // before a window is asked to open,
    // and answering here, once, beside
    // every other `NativeGLInterface` call
    // this file already makes, cannot be
    // too late for it.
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
    // The cookie natives, resolved here
    // and used later.
    //
    // The engine keeps its cookie jar in
    // memory only — measured, not assumed:
    // a full `CORDIAL_TRACE_PATHS=1`
    // inventory of every file it opens has
    // no cookie jar in it. On Android the
    // Java side persists them and hands
    // them back at startup, and Cordial has
    // no Java side, which is the whole of
    // why signing in and restarting
    // presented as being logged out.
    //
    // The handler is registered *here*, as
    // early as it resolves, because it only
    // reports changes: one registered after
    // a `Set-Cookie` has already been dealt
    // with never hears about that cookie.
    // Restoring has to wait, and the call
    // that does it sits after the app
    // bridge with the measurement that put
    // it there.
    if cordial_runtime::cookies::enabled() {
        match lib.symbol("Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetMultipleCookies") {
            None => tracing::warn!(
                target: "cookies",
                "[cookies] nativeSetMultipleCookies not exported; a saved session cannot be restored"
            ),
            // SAFETY: the symbol resolved
            // under its own name, so it is
            // the static native this
            // signature describes.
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

        // The engine's own notification that
        // its jar changed. Verified firing
        // four times in the Waydroid capture
        // on a logged-out start — the device
        // and tracking cookies exercise the
        // identical plumbing an auth cookie
        // does.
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

// `ILocalStorageHandlerCore.setPlatformImpl`.
//
// This was skipped by default for as
// long as it existed, because it
// crashed the process: the call
// returned cleanly and then the
// engine's djinni glue threw
// `djinni (djinni_support.cpp:529):
// weakRef` thirteen times and the
// process died on SIGTRAP, exit 133.
// Both the old comment here and
// docs/analysis/flag-init.md §39
// blamed libjnivm's `NewWeakGlobalRef`
// handing back a null weak reference.
// **Both were wrong.** A trace run
// with a print inside
// `NewWeakGlobalRef` shows it is never
// called once. djinni does not use JNI
// weak references here at all -- it
// constructs a real
// `java.lang.ref.WeakReference` object,
// which libjnivm had no implementation
// for, so the constructor was an
// invented stub returning null and
// every later call asserted on it.
// `native/local_storage.cpp` now
// answers `WeakReference` and
// `System.identityHashCode`, and
// `native/android_classes.cpp` no
// longer leaves `jnivm::Object` mapped
// to `android/app/Application`, which
// was corrupting the signature every
// such hook is registered under. §40
// records the measurement.
//
// Three runs with the call made and
// three with it skipped, same build,
// separate profile roots: exit 0 and
// zero djinni exceptions either way,
// and the engine's own
// `FLog::LocalStorageHandler`
// `Not available on the current
// platform` warning appears twice per
// run when it is skipped and not at
// all when it is made. That warning
// disappearing is the only direct
// evidence the engine accepted the
// implementation, and it is why this
// is now unconditional.
//
// It does **not** produce an
// `rbx-storage.db`. The engine still
// reports `DFLog::RbxmFileManager`
// `LocalStorageManager is not
// available` twice a run either way,
// and that is a different class from
// the interface this hands over -- see
// §40's closing note, which also
// records that the engine never asks
// libjnivm for `LocalStorageManager`
// at all in a full trace.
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
        // `PlatformParams.assetFolderPath`,
        // which is the same field the app
        // bridge gets — so it takes the same
        // unpacked `content` directory, not
        // the `.apk`. Naming the archive here
        // made every path the engine built
        // from it a file inside a file.
        // SAFETY: `p` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::set_init_params(p, &asset_folder(&opt.apk), width, height) } {
            Ok(()) => tracing::debug!(target: "startup", "init params set"),
            Err(e) => tracing::warn!(target: "startup", "init params failed: {e}"),
        }
    }
}

// `NativeInputInterface.nativeUpdateScreenOrientation(I)V`.
// docs/analysis/flag-init.md §16: the
// one call mocktail makes between
// `initializeNativeCode` and the
// settings handshake that Cordial
// did not. Cordial already knows the
// window size and, from it, whether
// the window is landscape -- the same
// comparison `Configuration::Create`
// in init_params.cpp already makes
// for `getResources().getConfiguration()`,
// so this tells the engine the same
// thing through its own dedicated
// entry point rather than leaving it
// to infer the answer from a class it
// may not read this early.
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
    // The in-experience web window's
    // protocol, read out of the engine
    // rather than guessed at. Account
    // settings and Robux both open one of
    // these, and with nobody answering they
    // do nothing at all -- no window, no
    // error, no log line.
    //
    // Reading only. Every name below is a
    // getter returning a constant the engine
    // already holds, so this changes no
    // state; what it produces is the
    // vocabulary the receiving half will
    // need, which is not yet written because
    // the message transport has not been
    // traced. See crates/cordial-runtime/
    // src/webview.rs for why that half is
    // absent rather than stubbed.
    {
        let v = cordial_runtime::webview::read_vocabulary(|name| lib.symbol(name));
        cordial_runtime::webview::report(&v);
    }

    // The transport for that vocabulary:
    // `MessageBus.getMessageId` and
    // `MessageBus.doSubscribeRaw`, the two
    // natives `openWindow` needs. Resolved
    // and reported only — see
    // crates/cordial-runtime/src/webview.rs
    // for why `getMessageId` is not called
    // from here.
    {
        let n = cordial_runtime::webview::find_bus_natives(|name| lib.symbol(name));
        cordial_runtime::webview::report_bus_natives(&n);
    }
}

// Kicks the engine's initialisation once
// everything it depends on is in place.
pub(crate) fn retry_init(lib: linker::Library) {
    if let Some(f) = lib.symbol("Java_com_roblox_client_startup_MainGameActivity_nativeRetryInit") {
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        match unsafe { linker::game_activity::call_bare(f) } {
            Ok(()) => tracing::debug!(target: "startup", "retryInit ok"),
            Err(e) => tracing::warn!(target: "startup", "retryInit failed: {e}"),
        }
    }
}

// A read-only probe of the engine's own
// verdict on whether login is rendered
// by the Lua app shell rather than a
// WebView — the question that decides
// whether an embedded browser is needed
// at all. See docs/design/sign-in.md.
//
// Behind a switch because it is a tool
// for whoever is working on sign-in, not
// something every launch should print.
// It calls an exported boolean native
// and prints the answer; it drives no UI
// and enters no credentials.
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

// Android's Application.ActivityLifecycleCallbacks
// order. The engine stores per-Activity
// context as these fire, and nothing was
// driving them — which is why it held a
// null JNIEnv on the game thread.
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
