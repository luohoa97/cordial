//! What a launch needs from the host before the engine exists: the profile and
//! build locks, the unpacked assets and the directory the engine runs in.

use std::process::ExitCode;

use crate::args::Options;

/// The locks this process holds until it exits. Each belongs to its open file, so
/// dropping this while the engine runs would let another client at the same profile.
///
/// Declared in release order for the launches refused after taking them.
pub(crate) struct Held {
    _build: Option<cordial_update::store::Held>,
    _profile: cordial_host_core::profile::Claim,
}

impl Held {
    pub(crate) fn take(opt: &Options) -> Result<Held, ExitCode> {
        // Before anything reads or writes the profile, the network gate included. The
        // kernel releases the lock however the process ends, which a lock file holding a
        // PID would not give.
        let _profile = match claim_profile(opt) {
            Ok(claim) => claim,
            Err(refusal) => {
                tracing::error!(target: "cordial", "{refusal}");
                return Err(ExitCode::from(3));
            }
        };

        // The build this client runs is in use from here to the process's end.
        let _build = match hold_build(&opt.lib_dir) {
            Ok(held) => held,
            Err(why) => {
                tracing::error!(target: "cordial", "{why}");
                return Err(ExitCode::from(4));
            }
        };
        Ok(Held { _build, _profile })
    }
}

/// Hand a flag layer's `CordialDeviceProfile` to `native/init_params.cpp`, which
/// reads only the environment.
///
/// `set_var` is sound only while this is the only thread, so this runs before
/// [`prepare`], which starts the first one. After [`Held::take`], because
/// reading the layers may move a legacy `flags.json` within the claimed profile.
pub(crate) fn export_device_profile() {
    use cordial_runtime::flags;
    let env = std::env::var_os(flags::DEVICE_PROFILE_ENV);
    let resolved = flags::resolve(flags::collect());
    if let Some((profile, source)) = flags::device_profile_to_export(env.as_deref(), &resolved) {
        std::env::set_var(flags::DEVICE_PROFILE_ENV, profile.label());
        tracing::info!(target: "flags", "device profile {} from {}", profile.label(), source.describe());
    }
}

/// Everything the host side has to have in place before the engine is loaded:
/// the network gate, the APK's assets and overlays, and the run directory.
pub(crate) fn prepare(opt: &mut Options) -> Result<(), ExitCode> {
    // Before anything this profile might do reaches a network, including the client
    // settings Cordial fetches itself. `cordial-shell` makes the same check before it
    // starts this process; it is here too because `cordial-run` is supported on its
    // own, and a `vpn-required` profile must mean the same there.
    if let Err(refusal) = cordial_host_core::network::ensure_launchable(&cordial_runtime::profile::active()) {
        tracing::error!(target: "cordial", "{refusal}");
        return Err(ExitCode::FAILURE);
    }

    // Which graphics backend and who asked for it, said on every run: "why is this
    // slow" gets asked from a log.
    cordial_runtime::graphics::report();

    // Ask Vulkan what it can drive while the engine loads, so that GTK's renderer
    // can be chosen before the window exists. Collected in `wayland::open`.
    cordial_window::gtk_renderer::begin();

    // Before anything can resolve a path: Android's `/system`, built from the host's
    // fonts. Roblox turns a missing `/system/fonts/NotoSansCJK-Regular.ttc` into an
    // unhandled exception.
    cordial_runtime::android::system::install();

    if let Some(apk) = &opt.apk {
        match cordial_runtime::android::asset::set_apk(std::path::Path::new(apk)) {
            Ok(()) => tracing::info!(target: "assets", "APK {apk}"),
            Err(e) => {
                tracing::error!(target: "assets", "bad --apk: {e}");
                return Err(ExitCode::FAILURE);
            }
        }
    }

    // After the APK is registered (so the CA bundle can be extracted) and before
    // anything asks the engine to resolve a path.
    if opt.apk.is_some() {
        let _ = asset_folder(&opt.apk);
        // Before the engine reads an asset: it caches the bytes, so an overlay
        // registered later cannot change them (ADR-010). A data-only plugin has no
        // process that could register its own.
        let n = cordial_runtime::plugin_host::register_static_overlays();
        if n > 0 {
            tracing::info!(target: "assets", "{n} plugin asset overlay(s) registered");
        }
        if cordial_runtime::android::asset::start_watcher() {
            tracing::info!(target: "assets", "watching for changes (CORDIAL_OVERLAY_WATCH)");
        }
    }
    // Held the profile's lock since `claim_profile` above, and nothing has
    // opened engine storage yet: the one moment a move of it is safe.
    if cordial_runtime::profile::build() == cordial_runtime::profile::Build::Quest {
        match cordial_host_core::profile::migrate_quest_storage(&cordial_runtime::profile::active()) {
            Ok(true) => {
                tracing::info!(target: "profile", "moved this profile's earlier Quest storage into quest/ (ADR-053)")
            }
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(target: "profile", "could not move earlier Quest storage into quest/ ({e}); starting fresh beside it")
            }
        }
    }
    let files = cordial_runtime::profile::engine_data().join("files");
    crate::configure::remove_old_profiler_files(&files.join("appData/LocalStorage"));
    crate::configure::remove_empty_content_provider_dirs(&cordial_runtime::profile::engine_data().join("cache"));
    enter_run_dir(opt);
    Ok(())
}

/// `--check-overlays`, which ends the launch, and `--read-asset`, which does not.
pub(crate) fn answer_asset_questions(opt: &Options) -> Result<(), ExitCode> {
    // Needs an archive and an overlay stack and no engine. A file that matches the
    // build but is never asked for is not reported here, because that can only be
    // known after a session (ADR-021).
    if opt.check_overlays {
        return Err(check_overlays(opt));
    }

    if let Some(name) = &opt.read_asset {
        match cordial_runtime::android::asset::probe(name) {
            Ok(len) => println!("asset {name}: {len} bytes"),
            Err(e) => {
                eprintln!("asset {name}: {e}");
                return Err(ExitCode::FAILURE);
            }
        }
    }
    Ok(())
}

fn check_overlays(opt: &Options) -> ExitCode {
    // Already registered above, with the APK, so this only reads.
    let index = cordial_runtime::android::asset::index();
    println!("overlay: {} file(s) across every registered layer", index.len());
    // Named rather than guessed: without a version, the report says which archive
    // it checked against.
    let label = cordial_runtime::android::asset::client_version()
        .unwrap_or_else(|| opt.apk.clone().unwrap_or_else(|| "this build".into()));
    match cordial_runtime::android::asset::apk_asset_names() {
        Ok(apk) => {
            let lines = cordial_runtime::android::asset::stale_report(&apk, &label);
            if lines.is_empty() {
                println!("overlay: every overlay file matches something in this build");
            }
            for line in lines {
                println!("overlay: {line}");
            }
            for orphan in cordial_runtime::android::asset::stale(&apk) {
                println!("    stale  {} ({})", orphan.name, orphan.source.describe());
            }
        }
        Err(e) => {
            eprintln!("overlay: cannot read the APK's asset list ({e})");
            return ExitCode::FAILURE;
        }
    }
    for line in cordial_runtime::android::asset::shadow_report() {
        println!("overlay: {line}");
    }
    ExitCode::SUCCESS
}

/// The parts of Cordial that run beside the engine and want a head start on it.
/// Returns whether a saved identity was restored.
pub(crate) fn start_services() -> bool {
    cordial_runtime::android::set_trace(std::env::var_os("CORDIAL_ANDROID_TRACE").is_some());

    // Who is signed in, before anything can ask. It calls no engine symbol, so
    // nothing is too early for it, and late is a failure: `StartAppParams` copies
    // four of these fields once. The cookie alone is not enough, because the app
    // routes on these mirrors (docs/design/sign-in.md §9).
    cordial_runtime::identity::listen();
    let signed_in_at_start = cordial_runtime::identity::restore();

    // This early so the AT-SPI connection, a D-Bus round trip, is likely to be up by
    // the engine's first `AccessibilityManager.isEnabled()`, which reads an atomic
    // and does not wait. A head start, not a guarantee.
    cordial_runtime::android::accessibility::start();

    // Before the engine loads, so the governor is up while the shaders compile and
    // the asset cache warms.
    cordial_runtime::gamemode::register();

    // The same idea at thread grain, off unless CORDIAL_WORKER_NICE is set. It
    // waits before its first pass, so the engine has created workers by then.
    cordial_runtime::worker_nice::start();

    // Before the table is built: `symtab::build` consults the same selection to
    // decide whether `libaaudio.so` exists.
    cordial_runtime::bionic::announce_audio_backend();
    signed_in_at_start
}

/// The `--lib-dir` this process was given, once parsed, for [`assets_root`].
static LIB_DIR: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Where the APK's assets are unpacked.
///
/// Inside the store entry the engine came from, when it came from one, so two profiles
/// on different versions never unpack over each other's tree while a client reads it
/// (ADR-054). Anything outside the store shares one tree under the cache root.
fn assets_root() -> std::path::PathBuf {
    if cordial_runtime::profile::build() == cordial_runtime::profile::Build::Phone {
        if let Some(entry) = LIB_DIR.get().and_then(|d| cordial_update::store::entry_at(std::path::Path::new(d))) {
            return cordial_update::store::assets_dir(&entry);
        }
    }
    std::env::var_os("XDG_CACHE_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache")))
        .unwrap_or_else(std::env::temp_dir)
        // The Quest build's assets apart from the phone build's: in one directory
        // each switch would unpack over files a client of the other may be reading.
        .join(match cordial_runtime::profile::build() {
            cordial_runtime::profile::Build::Phone => "cordial/assets",
            cordial_runtime::profile::Build::Quest => "cordial/assets-arm64-v8a",
        })
}

/// Say that this process is running the store entry `--lib-dir` names, for as
/// long as the returned lock is kept: garbage collection and removal ask for
/// the same lock exclusively, so a build in use is never taken from under it.
/// Nothing to hold for a `--lib-dir` outside the store.
fn hold_build(lib_dir: &str) -> Result<Option<cordial_update::store::Held>, String> {
    let _ = LIB_DIR.set(lib_dir.to_string());
    if cordial_runtime::profile::build() != cordial_runtime::profile::Build::Phone {
        return Ok(None);
    }
    let Some(entry) = cordial_update::store::entry_at(std::path::Path::new(lib_dir)) else {
        return Ok(None);
    };
    cordial_update::store::hold_in_use(&entry).map(Some).map_err(|e| e.to_string())
}

/// The directory the engine should treat as its asset folder.
///
/// Not the APK: curl's `CURLOPT_CAINFO` needs a real path for `ssl/cacert.pem`. And the
/// `content` subdirectory rather than the root it was unpacked to, because the engine
/// resolves `android/`, `ssl/` and `fonts/` relative to the parent. Given the root,
/// its app start-up throws on a missing `android` directory
/// (docs/analysis/startup-order.md).
///
/// Falls back to the APK path if unpacking fails, which is better than not starting.
pub(crate) fn asset_folder(apk: &Option<String>) -> String {
    let Some(apk) = apk else { return String::new() };
    let base = assets_root();
    match cordial_runtime::android::asset::extract_to(&base) {
        Ok(dir) => {
            // The overlay resolver needs the root, not `content`: overlay names are
            // relative to `assets/`, and an overlay has to apply to a texture whether
            // it is reached through `AAssetManager` or by path (ADR-021).
            cordial_runtime::android::asset::set_asset_root(&dir);
            dir.join("content").to_string_lossy().into_owned()
        }
        Err(e) => {
            tracing::warn!(target: "assets", "asset extraction failed ({e}); using the APK path");
            apk.clone()
        }
    }
}

/// Enter the directory the engine runs in.
///
/// Roblox resolves several paths against the working directory: `./exe/cacert.pem`,
/// `http/`, `sounds/`, `cache/`. curl fails every HTTPS request without the first, and
/// the rest would litter whatever directory the client was started from. An Android
/// app's working directory is its own sandbox, so this is what it expects.
///
/// `--lib-dir` and `--apk` are made absolute first, because they are relative to the
/// caller's directory. Never fatal.
fn enter_run_dir(opt: &mut Options) {
    if let Ok(abs) = std::fs::canonicalize(&opt.lib_dir) {
        opt.lib_dir = abs.to_string_lossy().into_owned();
    }
    if let Some(apk) = opt.apk.as_mut() {
        if let Ok(abs) = std::fs::canonicalize(&*apk) {
            *apk = abs.to_string_lossy().into_owned();
        }
    }

    // The development control socket, if this run asked for one. The profile is
    // latched and locked by now, and the socket lives inside it.
    cordial_runtime::devctl::start();
    // `cordial.runtime/1`, the launcher's channel to this process (ADR-055). Always
    // on, and limited to the settings in `cordial_protocol::settings` (ADR-044).
    cordial_runtime::control::start();

    let root = cordial_runtime::profile::engine_root().join("run");
    if let Err(e) = std::fs::create_dir_all(root.join("exe")) {
        tracing::warn!(target: "startup", "could not create {}: {e}", root.display());
        return;
    }

    // The trust store, from the APK's own copy. Linked rather than copied so a
    // re-extracted bundle is picked up without a stale duplicate.
    let ca = assets_root().join("ssl/cacert.pem");
    let link_ca = |dest: std::path::PathBuf| {
        if !ca.exists() {
            return;
        }
        if let Some(parent) = dest.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if std::fs::read_link(&dest).ok().as_deref() != Some(ca.as_path()) {
            let _ = std::fs::remove_file(&dest);
            let _ = std::os::unix::fs::symlink(&ca, &dest);
        }
    };
    link_ca(root.join("exe/cacert.pem"));
    // And under the engine's files directory, which is where it looks once
    // `nativeSetFilesDirectory` has been called. A miss shows up as `error adding
    // trust anchors from file` and then as failed flags, not as a certificate
    // problem.
    let files_root = cordial_runtime::profile::engine_data();
    link_ca(files_root.join("files/exe/cacert.pem"));

    if let Err(e) = std::env::set_current_dir(&root) {
        tracing::warn!(target: "startup", "could not enter {}: {e}", root.display());
    }
}

/// The engine's own version, read out of `libroblox.so`. `None` when no unique
/// four-part version is found: a client that misreports its version is what a server
/// check rejects, so none is better than an invented one.
pub(crate) fn engine_version(lib_dir: &str) -> Option<String> {
    cordial_update::engine::installed_version(std::path::Path::new(lib_dir))
}

/// Take this instance's claim on its profile, or say why the client is not starting
/// (ADR-012).
///
/// `claim_for_instance` rather than `acquire`: the shell passes its own claim down, and
/// a client that always took the lock would be refused by the one it had inherited.
fn claim_profile(opt: &Options) -> Result<cordial_host_core::profile::Claim, String> {
    let name = opt.profile.as_deref().unwrap_or(cordial_runtime::profile::DEFAULT_NAME);
    match cordial_host_core::profile::claim_for_instance(name) {
        Ok(claim) => Ok(claim),
        Err(e) => Err(match e.advice() {
            // Reads as a refusal and not as a crash, with what to do about it.
            Some(advice) => format!("{e}\n\n{advice}"),
            None => e.to_string(),
        }),
    }
}
