//! What a launch needs from the host before the engine exists: the profile and
//! build locks, the unpacked assets and the directory the engine runs in.

use std::process::ExitCode;

use crate::args::Options;

/// The locks this process holds until it exits. Both belong to an open file
/// description, so dropping one releases it with the engine still running.
///
/// Declared in release order for the launches refused after taking them.
pub(crate) struct Held {
    _build: Option<std::fs::File>,
    _profile: cordial_shell::profile::Claim,
}

impl Held {
    pub(crate) fn take(opt: &Options) -> Result<Held, ExitCode> {
        // Before anything reads or writes the profile at all, and before the
        // network gate below, which reads a setting out of it.
        //
        // Held in a binding for the rest of `main`: the lock belongs to the open
        // file description, so this value *is* the claim, and dropping it early
        // would release the profile with the engine still running against it. The
        // process exiting — cleanly, by panic, or by SIGKILL — closes the
        // descriptor and releases it, which is the property a lock file holding a
        // PID would not have.
        let _profile = match claim_profile(opt) {
            Ok(claim) => claim,
            Err(refusal) => {
                tracing::error!(target: "cordial", "{refusal}");
                return Err(ExitCode::from(3));
            }
        };

        // The build this client runs is in use from here to the process's end. Bound
        // to a name for the same reason `_claim` is: the lock is the open file.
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

/// Everything the host side has to have in place before the engine is loaded:
/// the network gate, the APK's assets and overlays, and the run directory.
pub(crate) fn prepare(opt: &mut Options) -> Result<(), ExitCode> {
    // Before anything this profile might do reaches a network, including the
    // client-settings fetch further down -- which is a real HTTP request over
    // `ureq`, made by Cordial itself, and would otherwise go out whatever
    // route this instance happens to have. `--profile` (or its absence) has
    // just been resolved by `parse()`, above, so `profile::active()` is
    // settled and this is the earliest point this can be checked.
    //
    // This duplicates the same call `cordial-shell`'s `launch.rs` makes
    // before it ever spawns this process -- deliberately, not by accident.
    // AGENTS.md documents running `cordial-run` directly, without the shell,
    // as a fully supported path (`cargo run --release --bin cordial-run --
    // ...`), and a gate that only lived in the shell would be a `vpn-required`
    // profile that silently stopped meaning anything the moment somebody
    // started the client the other documented way. See
    // `cordial_shell::network`'s own doc for what this does and does not
    // guarantee.
    if let Err(refusal) = cordial_shell::network::ensure_launchable(&cordial_runtime::profile::active()) {
        tracing::error!(target: "cordial", "{refusal}");
        return Err(ExitCode::FAILURE);
    }

    // Which backend, and who asked for it, before the engine has had a chance to
    // `dlopen` anything. Said out loud on every run: the questions it answers are
    // "why is this slow" and "why does this look different from yesterday", and
    // those get asked from a support thread rather than from a terminal somebody
    // is willing to re-run with a trace variable set.
    cordial_runtime::graphics::report();

    // Start asking Vulkan what it can drive, so that GTK's renderer can be
    // chosen before the window exists. Concurrent with the load below, and
    // collected in `wayland::open`; see `cordial_shell::gtk_renderer`.
    cordial_shell::gtk_renderer::begin();

    // Before anything can resolve a path: Android's `/system`, served from a
    // directory Cordial builds out of the host's fonts. Roblox asks for
    // `/system/fonts/NotoSansCJK-Regular.ttc` during app startup and turns the
    // miss into an empty path and an unhandled exception.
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
        // Before the engine reads a single asset, and therefore long before
        // `plugin_host::start_all` further down: an overlay registered after
        // the engine has already loaded a texture cannot change it, because
        // the bytes are cached and the engine holds a pointer into them
        // (ADR-010's caching note). A data-only plugin has no process to
        // register anything of its own, so this is the only point at which a
        // texture pack can take effect at all.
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
        match cordial_shell::profile::migrate_quest_storage(&cordial_runtime::profile::active()) {
            Ok(true) => {
                tracing::info!(target: "profile", "moved this profile's earlier Quest storage into quest/ (ADR-053)")
            }
            Ok(false) => {}
            Err(e) => {
                tracing::warn!(target: "profile", "could not move earlier Quest storage into quest/ ({e}); starting fresh beside it")
            }
        }
    }
    enter_run_dir(opt);
    Ok(())
}

/// `--check-overlays`, which ends the launch, and `--read-asset`, which does not.
pub(crate) fn answer_asset_questions(opt: &Options) -> Result<(), ExitCode> {
    // Answers "which of my mod's files can never apply" without starting the
    // engine, which is the point: the check is against the APK's own entry
    // list, so it needs an archive and an overlay stack and nothing else. The
    // weaker signal -- a file that exists in the build but was never asked for
    // -- deliberately is not offered here, because it can only be honest after
    // a session that actually played something (ADR-021).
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
    // Named rather than guessed: if the scan cannot find a version, the
    // report says which archive it checked against instead of inventing
    // one. "no longer matches anything in client <something wrong>" is a
    // worse answer than naming the file.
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

    // Who is signed in, before anything can ask.
    //
    // This is deliberately the earliest thing after the profile is settled, and
    // it can be: unlike the cookie restore below, it calls into no engine
    // symbol at all. `NativeUserJavaInterface` and `StartAppParams` live in
    // Cordial's own framework layer, so there is nothing to be too early for —
    // whereas being *late* is a real failure with two shapes, because
    // `StartAppParams` copies four of these fields once inside
    // `nativeAppBridgeV2StartAppWithParams` and the engine can query the other
    // mirror at any moment before that.
    //
    // The cookie alone was never enough: with a real session restored and the
    // engine confirmed holding it, `PlatformAccountRouter` still routed to
    // Landing, because it asks these mirrors and they said user 0. See
    // `cordial_runtime::identity` and docs/design/sign-in.md §9.
    cordial_runtime::identity::listen();
    let signed_in_at_start = cordial_runtime::identity::restore();

    // Started this early, before `JNI_OnLoad`, so the AT-SPI bus connection
    // (a D-Bus round trip) has as much time as possible to finish before the
    // engine's first `AccessibilityManager.isEnabled()` check — the whole
    // point of `native/accessibility.cpp` reading a plain atomic there rather
    // than blocking on D-Bus is wasted if this is started too late for the
    // atomic to have flipped by the time it matters. Not a hard ordering
    // guarantee (the bridge thread and the engine's own load sequence race),
    // but every millisecond of head start narrows that race rather than
    // widening it.
    cordial_runtime::android::accessibility::start();

    // Before the engine loads, so the governor is already up when the shader
    // compiles and the asset cache warms — the part of a launch most obviously
    // bound by a CPU that has not been asked to hurry yet.
    cordial_runtime::gamemode::register();

    // The same idea at thread grain, off unless CORDIAL_WORKER_NICE is set. It
    // waits before its first pass, so the engine has created workers by then.
    cordial_runtime::worker_nice::start();

    // Before the table is built, because `symtab::build` consults the same
    // selection to decide whether `libaaudio.so` exists at all, and a reader
    // of this log should see the choice before its consequence.
    cordial_runtime::bionic::announce_audio_backend();
    signed_in_at_start
}

/// The `--lib-dir` this process was given, once parsed, for [`assets_root`].
static LIB_DIR: std::sync::OnceLock<String> = std::sync::OnceLock::new();

/// Where the APK's assets are unpacked.
///
/// **Inside the store entry the engine came from, when it came from one.** One
/// tree per build flavour, stamped with the APK it was made from, meant a
/// second profile on another version re-extracted over the first one's tree
/// while that client was running -- the rewrite-under-a-reader failure ADR-053
/// records for phone against Quest, only between two phone builds. An entry's
/// own `assets/` is stamped against the entry's own `base.apk`, so a profile
/// following Latest and one pinned to the same version share one tree, and two
/// versions never touch each other's. Anything outside the store (a
/// hand-typed `--lib-dir`) keeps the shared tree, under the cache root.
/// ADR-054; the Quest build is not a version directory and keeps its own.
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
        // The Quest build's assets apart from the phone build's. One directory
        // re-extracted whenever the APK changed would ping-pong between the two
        // on every switch, leave each build's extra files in the other's tree
        // (the Quest APK carries `shaders_vulkan_mobile_vr.pack`), and rewrite
        // files under a client of the other build still reading them.
        .join(match cordial_runtime::profile::build() {
            cordial_runtime::profile::Build::Phone => "cordial/assets",
            cordial_runtime::profile::Build::Quest => "cordial/assets-arm64-v8a",
        })
}

/// Say that this process is running the store entry `--lib-dir` names, for as
/// long as the returned file is kept: garbage collection and removal ask for
/// the same lock exclusively, so a build in use is never taken from under it.
/// Nothing to hold for a `--lib-dir` outside the store.
fn hold_build(lib_dir: &str) -> Result<Option<std::fs::File>, String> {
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
/// Not the APK. The engine's HTTP stack is curl, and curl's `CURLOPT_CAINFO`
/// needs a real filesystem path for `assets/ssl/cacert.pem`; handing it the
/// `.apk` names a file inside a file. So the APK's assets are unpacked once to
/// a cache directory and that is what `assetFolderPath` points at.
///
/// It points at the `content` **subdirectory**, not the unpack root. The
/// Waydroid capture is explicit about this:
///
/// ```text
/// [FLog::Output] setAssetFolder      /data/user/0/com.roblox.client/app_assets/content
/// [FLog::Output] setExtraAssetFolder /data/user/0/com.roblox.client/app_assets/ExtraContent
/// ```
///
/// The engine echoes back exactly the path it is given, and resolves its
/// siblings — `android/`, `ssl/`, `fonts/` — relative to the *parent*. Passing
/// the unpack root therefore sends every one of those lookups a level too high.
/// Cordial did that, and the engine's own log named the consequence:
///
/// ```text
/// [FLog::CreatorError] Error: boost::filesystem::canonical:
///     No such file or directory: ".../.cache/cordial/android"
/// ```
///
/// That throw aborts `SingleSurfaceApp` initialisation before it reaches
/// `setStage: (stage:Native)` and before it instantiates its controllers, which
/// is why `initializeLuaAppWithLoggedInUser` then ran at `(stage:None)` and
/// dereferenced a controller that was never built.
///
/// Falls back to the APK path if extraction fails, which keeps the old
/// behaviour rather than refusing to start over an asset folder — the loader
/// and asset paths still work without it.
pub(crate) fn asset_folder(apk: &Option<String>) -> String {
    let Some(apk) = apk else { return String::new() };
    let base = assets_root();
    match cordial_runtime::android::asset::extract_to(&base) {
        Ok(dir) => {
            // The overlay resolver needs the *extraction root*, not the
            // `content` subdirectory handed to the engine: overlay names are
            // relative to `assets/`, so `content/…` is part of the name.
            // Both routes then share one index, which they must — an overlay
            // that applied to a texture reached through `AAssetManager` and
            // not to the same texture reached by path would be a bug nobody
            // would guess from the symptom (ADR-021).
            cordial_runtime::android::asset::set_asset_root(&dir);
            dir.join("content").to_string_lossy().into_owned()
        }
        Err(e) => {
            tracing::warn!(target: "assets", "asset extraction failed ({e}); using the APK path");
            apk.clone()
        }
    }
}

/// The directory the engine runs *in*, and why it needs one of its own.
///
/// Roblox builds several paths from a root it was never given and resolves them
/// against the working directory: `./exe/cacert.pem`, `http/`, `sounds/`,
/// `cache/` and a `ContentProvider_<pid>` per launch. Two consequences, both
/// real:
///
/// * curl is handed `./exe/cacert.pem` as its trust store, does not find it, and
///   every HTTPS request fails — `error adding trust anchors from file`. The CA
///   bundle exists; it ships in the APK at `assets/ssl/cacert.pem`.
/// * whatever directory you launched from fills up with the engine's scratch
///   files. Running from a checkout littered this repository.
///
/// An Android app's working directory is its own sandbox, so giving the process
/// one is the faithful behaviour rather than a workaround. `--lib-dir` and
/// `--apk` are made absolute first, because they are the caller's paths and are
/// allowed to be relative to the caller's directory.
///
/// Never fatal: a client that starts in the wrong directory is more useful than
/// one that refuses to start.
fn enter_run_dir(opt: &mut Options) {
    if let Ok(abs) = std::fs::canonicalize(&opt.lib_dir) {
        opt.lib_dir = abs.to_string_lossy().into_owned();
    }
    if let Some(apk) = opt.apk.as_mut() {
        if let Ok(abs) = std::fs::canonicalize(&*apk) {
            *apk = abs.to_string_lossy().into_owned();
        }
    }

    // The engine's working directory, inside whichever profile this instance was
    // given. This used to compute `instances/default` by hand while the rest of
    // the process had moved to `profiles/<name>`, which put the run directory and
    // the data directory in different trees.
    // The development control socket, if this run asked for one. Started here
    // because `profile::active()` has latched by now, and the socket belongs
    // inside the profile so ADR-012's one-instance lock already covers it.
    cordial_runtime::devctl::start();
    // `cordial.runtime/1` (ADR-055): the launcher's channel to this process, and
    // unlike the socket above it is always on. It can only apply the closed set
    // of settings in `cordial_protocol::settings` and lives in a private
    // directory inside the profile (ADR-044). It replaced the version-0 settings
    // socket that was started here; nothing is asked of the engine.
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
    // And under the engine's *files* directory, because `exe/cacert.pem` is
    // relative to whatever root the engine has at the moment curl asks for it.
    // With `nativeSetFilesDirectory` called late that is the working directory
    // and the link above answers it; call the setter early and the engine builds
    // `<filesDir>/exe/cacert.pem` instead, finds nothing, and reports `error
    // adding trust anchors from file` on every HTTPS request -- which surfaces
    // as `fetch flag exception: HttpError: Unknown` and `getFlags: success =
    // false`, i.e. as a flags bug rather than a certificate one. Measured:
    // `CORDIAL_EARLY_DIRS=files` produces exactly that, and the control in the
    // same session does not. One symlink removes the dependency on which root
    // wins the race.
    let files_root = cordial_runtime::profile::engine_data();
    link_ca(files_root.join("files/exe/cacert.pem"));

    if let Err(e) = std::env::set_current_dir(&root) {
        tracing::warn!(target: "startup", "could not enter {}: {e}", root.display());
    }
}

/// The engine's own version, read out of `libroblox.so` rather than hardcoded.
///
/// This existed as a hardcoded `"2.732.0.1043"` with a comment claiming it was
/// "the engine's own answer rather than a guess". It was neither: the engine in
/// the APK on this machine is **2.730.0.790**, which is what it stamps on every
/// log file it writes, so Cordial was telling the server one version while the
/// client was another. A build that misreports its own version is exactly the
/// shape of thing a server-side check rejects, and the value had gone stale
/// silently across an APK update with nothing to catch it.
///
/// The scan itself moved to [`cordial_update::engine`]. It was thirty lines
/// here, in a binary, which meant the updater could not call it and had to
/// report that it did not know which build was installed — while this function
/// printed the answer at every launch. One copy, in the crate that compares it
/// against what Roblox has published; the rules are unchanged, including
/// returning `None` when the four-part shape is not unique, because skipping
/// the call is honest and inventing a version is what caused the bug above.
pub(crate) fn engine_version(lib_dir: &str) -> Option<String> {
    cordial_update::engine::installed_version(std::path::Path::new(lib_dir))
}

/// Take this instance's claim on its profile, or produce the refusal that says
/// why the client is not starting.
///
/// **ADR-012 says a profile is held by at most one instance at a time, and
/// until 2026-08-22 that was only true of clients the shell launched.**
/// `launch.rs` builds a claim and `Claim::hand_to` passes it down; `cordial-run`
/// had no claim code at all, so `cordial-run --profile X` — the invocation
/// AGENTS.md documents — took no lock whatsoever. Four of them ran against one
/// profile that day and not one was refused, which is precisely the two-writers
/// corruption the ADR exists to prevent, in the command every contributor here
/// is told to type.
///
/// `claim_for_instance` rather than `acquire` because both entry points have to
/// work. A `flock` belongs to the open file description, so a client that
/// always opened the lock file and locked it would be refused by the lock it
/// had just inherited from the shell — every shell launch would fail. See that
/// function for the adoption path and what it verifies before believing it.
///
/// The name, not `profile::active()`: `active()` is a path, and the shell's
/// `acquire` wants the name it validates. They cannot disagree about where that
/// lands — `cordial_runtime::profile::root()` is now the shell's own `root()`
/// rather than a second copy of the same environment walk.
fn claim_profile(opt: &Options) -> Result<cordial_shell::profile::Claim, String> {
    let name = opt.profile.as_deref().unwrap_or(cordial_runtime::profile::DEFAULT_NAME);
    match cordial_shell::profile::claim_for_instance(name) {
        Ok(claim) => Ok(claim),
        Err(e) => Err(match e.advice() {
            // A refusal, not a crash, and it has to read as one. Everybody who
            // has been running two clients against `default` starts being
            // stopped here, so the message carries its own explanation and the
            // separate-data-root recipe from AGENTS.md rather than a bare line
            // about a lock.
            Some(advice) => format!("{e}\n\n{advice}"),
            None => e.to_string(),
        }),
    }
}
