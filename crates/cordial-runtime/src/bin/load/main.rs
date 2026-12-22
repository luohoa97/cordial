//! `cordial-load` — load `libroblox.so` with the bionic linker.
//!
//! This does not run Roblox. It proves the loader, the relocations and the TLS
//! layout work against the real 116 MB object, and turns
//! docs/framework-api-inventory.md into a prioritised list of what to implement.

// Same boundary as `cordial_runtime`'s own crate root: this binary calls the
// bionic linker directly, and the lint's `[lints] workspace = true` applies
// per compilation unit, so the bin target needs its own allow. See
// ADR-036.
#![allow(unsafe_code)]

mod args;
mod bootstrap;
mod disk;
mod display;
#[cfg(all(feature = "vr", target_arch = "x86_64"))]
mod guest;
mod host;
mod late_post;
mod local_storage;
mod natives;
mod web_window;

use std::process::ExitCode;
use std::time::Instant;

use cordial_linker_sys as linker;
use cordial_runtime::{stubs, symtab};

use args::{parse, USAGE};
use bootstrap::{call_globals, run_bootstrap, wait_for_settings_delivery, BootstrapPlan, BOOTSTRAP, BOOTSTRAP_RAN};
use disk::{report_disk, DiskMoment};
use display::{requested_resolution, wire_battery_reporting, wire_refresh_rate};
#[cfg(all(feature = "vr", target_arch = "x86_64"))]
use guest::guest_arm64_link;
use host::{asset_folder, claim_profile, engine_version, enter_run_dir, hold_build};
use late_post::{post_async, switch_on};
use natives::{local_storage_set_platform_impl, report_native, update_screen_orientation};
use web_window::install_webview_presenter;

fn main() -> ExitCode {
    // First, so nothing logs before the filter exists (ADR-075). The
    // engine's own `liblog` output goes through it too.
    cordial_shell::logging::init(true);
    // Before anything can create the engine's log: the post gate reads only a
    // log that was not modified before this (ADR-065).
    cordial_runtime::post_gate::note_start();
    // Single-threaded here: enable RADV GPU ETC2 decoding before `--vulkan-probe`
    // or any worker threads spawn, unless a user/control env var opted out.
    if cordial_shell::vulkan_probe::radv_gpu_etc2_wanted() {
        std::env::set_var("vk_require_etc2", "true");
    }
    // What `cordial_shell::gtk_renderer` runs in a child of this binary to ask
    // Vulkan for its devices without loading a driver into the client. First,
    // before the profile is claimed or anything else is read: the child must
    // not be refused the profile its parent holds, and it has no business
    // anywhere near one.
    if std::env::args_os().nth(1).is_some_and(|a| a == "--vulkan-probe") {
        return ExitCode::from(cordial_shell::vulkan_probe::run_probe_mode());
    }
    // After the probe, whose driver crash is its parent's to report.
    cordial_runtime::crash_handler::install();

    // Before the engine has a thread; see the function's own doc.
    cordial_shell::host_window::adopt_user_locale_for_gtk();

    // **Before `parse()`, and that is not stylistic.** `--profile` latches the
    // active profile directory as a side effect of being parsed, and the whole
    // point of `--headless` is that the compositor must already be this
    // process's parent before anything touches a display or a profile. Handing
    // over here means the child does all of it once, properly, inside the
    // nested compositor.
    if !cordial_runtime::headless::is_child()
        && cordial_runtime::headless::nested_argv(&std::env::args_os().collect::<Vec<_>>()).is_some()
    {
        match cordial_runtime::headless::exec_nested() {
            Ok(never) => match never {},
            Err(msg) => {
                tracing::error!(target: "cordial", "{msg}");
                return ExitCode::from(2);
            }
        }
    }

    let mut opt = match parse() {
        Ok(o) => o,
        Err(msg) => {
            if !msg.is_empty() {
                eprintln!("error: {msg}\n");
            }
            eprint!("{USAGE}");
            // Printed here rather than folded into `USAGE`, which is a `const`
            // and cannot call anything. The string itself is compiled into this
            // binary either way -- that is the point of it, so `strings` can
            // answer what a stray `cordial-run` is and what licence it carries.
            eprintln!("{}", cordial_shell::version::NOTICE);
            return ExitCode::from(2);
        }
    };

    // Before anything reads or writes the profile at all, and before the
    // network gate below, which reads a setting out of it.
    //
    // Held in a binding for the rest of `main`: the lock belongs to the open
    // file description, so this value *is* the claim, and dropping it early
    // would release the profile with the engine still running against it. The
    // process exiting — cleanly, by panic, or by SIGKILL — closes the
    // descriptor and releases it, which is the property a lock file holding a
    // PID would not have.
    let _claim = match claim_profile(&opt) {
        Ok(claim) => claim,
        Err(refusal) => {
            tracing::error!(target: "cordial", "{refusal}");
            return ExitCode::from(3);
        }
    };

    // The build this client runs is in use from here to the process's end. Bound
    // to a name for the same reason `_claim` is: the lock is the open file.
    let _in_use = match hold_build(&opt.lib_dir) {
        Ok(held) => held,
        Err(why) => {
            tracing::error!(target: "cordial", "{why}");
            return ExitCode::from(4);
        }
    };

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
        return ExitCode::FAILURE;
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
                return ExitCode::FAILURE;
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
    enter_run_dir(&mut opt);

    // Answers "which of my mod's files can never apply" without starting the
    // engine, which is the point: the check is against the APK's own entry
    // list, so it needs an archive and an overlay stack and nothing else. The
    // weaker signal -- a file that exists in the build but was never asked for
    // -- deliberately is not offered here, because it can only be honest after
    // a session that actually played something (ADR-021).
    if opt.check_overlays {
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
        return ExitCode::SUCCESS;
    }

    if let Some(name) = &opt.read_asset {
        match cordial_runtime::android::asset::probe(name) {
            Ok(len) => println!("asset {name}: {len} bytes"),
            Err(e) => {
                eprintln!("asset {name}: {e}");
                return ExitCode::FAILURE;
            }
        }
    }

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

    // `--guest-arm64` links the Quest build for the translator and runs its
    // constructors (M2, M3). With `--app-bridge` the bring-up below then
    // carries on with that library exactly as it would with a native one,
    // its `Java_*` exports reaching the guest through host entries (M4).
    #[cfg(all(feature = "vr", target_arch = "x86_64"))]
    let guest_lib = if opt.guest_arm64 {
        match guest_arm64_link(&opt) {
            Ok(lib) => Some(lib),
            Err(code) => return code,
        }
    } else {
        None
    };
    #[cfg(not(all(feature = "vr", target_arch = "x86_64")))]
    let guest_lib: Option<linker::Library> = None;

    let (lib, time_ctors, elapsed) = 'link: {
        if let Some(lib) = guest_lib {
            break 'link (lib, false, std::time::Duration::ZERO);
        }
        // Ask the engine what it imports rather than trusting the checked-in list.
        // `docs/analysis/undefined-symbols.tsv` still generates the stubs, but it is
        // no longer the gate: a Roblox update that adds an ordinary libc import used
        // to stop the client loading until somebody regenerated that file, which
        // happened for `hypotf` and again for `getpwuid_r`. Issue #15.
        let (imports, unreadable) = cordial_runtime::elf::undefined_symbols_in_dir(std::path::Path::new(&opt.lib_dir));
        for (path, why) in &unreadable {
            tracing::warn!(target: "linker", "could not read imports from {path}: {why}");
        }
        tracing::debug!(
            target: "linker",
            "engine imports: {} symbols across {}",
            imports.len(),
            opt.lib_dir
        );

        let mut table = symtab::build(opt.host_libc, &imports);

        // An import another library in the same directory exports is the linker's
        // to resolve against that library, and is not a gap. The Quest build's 73
        // `xr*` and `ovr_*` imports are all of that kind, and counting them buried
        // the three that were real. See `elf::defined_symbols_in_dir`.
        let siblings = cordial_runtime::elf::defined_symbols_in_dir(std::path::Path::new(&opt.lib_dir));
        let before = table.unprovidable.len();
        table.unprovidable.retain(|u| !siblings.contains(&u.symbol));
        let answered_by_siblings = before - table.unprovidable.len();
        if answered_by_siblings > 0 {
            tracing::debug!(
                target: "linker",
                "{answered_by_siblings} more imports are exported by other libraries in {}, \
                 which the linker searches",
                opt.lib_dir
            );
        }
        let totals = table.totals();

        tracing::debug!(
            target: "linker",
            "symbol table: {} cordial, {} host, {} stub, {} total across {} libraries",
            totals.cordial,
            totals.host,
            totals.stub,
            totals.cordial + totals.host + totals.stub,
            table.libraries.len()
        );
        for (lib, s) in &table.stats {
            tracing::debug!(
                target: "linker",
                "{lib:<20} cordial={:<4} host={:<5} stub={}",
                s.cordial, s.host, s.stub
            );
        }
        for missing in &table.missing_host_libs {
            tracing::warn!(target: "linker", "host {missing} unavailable; its symbols are stubbed");
        }

        // Both of these are empty on a build whose imports the checked-in list
        // already covers, so anything printed here is news. One line each while the
        // load can go on: a healthy build has twenty of the first and four of the
        // second, and a warning on every launch is one nobody reads.
        if !table.beyond_stub_table.is_empty() {
            let names: Vec<&str> = table.beyond_stub_table.iter().map(|(symbol, _)| symbol.as_str()).collect();
            tracing::info!(
                target: "linker",
                "{} imports are not in docs/analysis/undefined-symbols.tsv and are answered anyway: {}",
                names.len(),
                names.join(", ")
            );
        }
        for (symbol, library) in &table.beyond_stub_table {
            // Cordial's own implementations reach this list too when the TSV
            // predates them, and "from the host" would then misname the answer.
            let by_cordial = table.libraries.get(library).is_some_and(|entries| {
                entries.iter().any(|e| e.symbol == symbol.as_str() && e.source == symtab::Source::Cordial)
            });
            let whence = if by_cordial { "implemented by Cordial" } else { "resolved from the host" };
            tracing::debug!(target: "linker", "{symbol}: {whence} under {library}");
        }
        let (weak, strong): (Vec<_>, Vec<_>) =
            table.unprovidable.iter().partition(|u| u.binding == cordial_runtime::elf::Binding::Weak);
        if !weak.is_empty() {
            let names: Vec<&str> = weak.iter().map(|u| u.symbol.as_str()).collect();
            tracing::info!(
                target: "linker",
                "{} weak imports have no answer and resolve to zero, which the load allows: {}",
                names.len(),
                names.join(", ")
            );
        }
        for u in &strong {
            tracing::error!(target: "linker", "nothing answers {}: {}", u.symbol, u.why);
        }
        if !strong.is_empty() {
            tracing::error!(
                target: "linker",
                "the load will fail on the first of these {} symbols. This is a Roblox build needing \
                 something Cordial does not have; see .github/ISSUE_TEMPLATE/roblox_update.yml",
                strong.len()
            );
        }

        if opt.verbose {
            for (lib, entries) in &table.libraries {
                for e in entries {
                    println!("  {lib:<20} {:<44} {}", e.symbol, e.source.label());
                }
            }
        }

        if let Some(secs) = opt.window_seconds {
            match cordial_runtime::android::gl::probe_window(&table, secs) {
                Ok(r) => {
                    println!("\nGL probe rendered into a real window (this is a test pattern, not Roblox):");
                    println!("  renderer  {}", r.renderer);
                    println!("  version   {}", r.version);
                    println!("  readback  {:02x?}", r.pixel);
                }
                Err(e) => {
                    eprintln!("\nwindow render failed: {e}");
                    return ExitCode::FAILURE;
                }
            }
        }

        if opt.gl_probe {
            match cordial_runtime::android::gl::probe(&table) {
                Ok(r) => {
                    println!("\nGLES2 context is live:");
                    println!("  vendor    {}", r.vendor);
                    println!("  renderer  {}", r.renderer);
                    println!("  version   {}", r.version);
                    println!("  readback  {:02x?} — drew and read it back", r.pixel);
                }
                Err(e) => {
                    eprintln!("\nGL probe failed: {e}");
                    return ExitCode::FAILURE;
                }
            }
        }

        if let Err(why) = cordial_runtime::old_cpu::install() {
            tracing::error!(target: "cordial", "{why}");
            return ExitCode::FAILURE;
        }

        tracing::debug!(target: "linker", "initialising bionic linker...");
        linker::init();

        for (name, entries) in &table.libraries {
            let symbols: Vec<(String, *mut std::ffi::c_void)> =
                entries.iter().map(|e| (e.symbol.to_string(), e.address)).collect();
            if let Err(e) = linker::register(name, &symbols) {
                tracing::error!(target: "linker", "failed to register {name}: {e}");
                return ExitCode::FAILURE;
            }
        }
        tracing::debug!(target: "linker", "registered {} virtual libraries", table.libraries.len());

        if let Err(e) = linker::set_library_path(&opt.lib_dir) {
            tracing::error!(target: "linker", "bad --lib-dir: {e}");
            return ExitCode::FAILURE;
        }
        tracing::debug!(target: "linker", "search path: {}", opt.lib_dir);

        tracing::debug!(target: "linker", "loading {} ...", opt.library);

        // `CORDIAL_TIME_CTORS=1`: hold the constructors back and run them right
        // after, to put a clock around them on their own, since `dlopen` otherwise times
        // linking and construction as one. It is the native half of the M3
        // comparison in docs/vr/dynarmic-design.md §9.2 (the translator's half
        // is `--guest-arm64`'s own timing line), and needs patches/0003.
        let time_ctors = std::env::var_os("CORDIAL_TIME_CTORS").is_some();
        if time_ctors && !linker::defer_available() {
            tracing::error!(target: "linker", "CORDIAL_TIME_CTORS needs patches/0003, which this loader was built without");
            return ExitCode::FAILURE;
        }
        if time_ctors {
            linker::defer_next_ctors(true);
        }

        let start = Instant::now();
        let result = linker::dlopen(&opt.library, linker::RTLD_NOW);
        let elapsed = start.elapsed();

        let lib = match result {
            Ok(lib) => lib,
            Err(e) => {
                tracing::error!(target: "linker", "LOAD FAILED after {:.0?}: {e}", elapsed);
                stubs::report();
                return ExitCode::FAILURE;
            }
        };
        (lib, time_ctors, elapsed)
    };

    let (code_base, code_size) = lib.code_region();
    tracing::info!(
        target: "linker",
        "LOADED in {elapsed:.0?}: base {:#x}, code {code_base:#x} + {code_size} bytes ({:.1} MB)",
        lib.base(),
        code_size as f64 / (1024.0 * 1024.0)
    );
    let ctors_started = Instant::now();
    if time_ctors {
        linker::run_deferred_ctors(lib);
        tracing::info!(target: "linker", "TIMING constructors: {:.3?}", ctors_started.elapsed());
    }

    // **Here, and only here.** A build in the keyed store records which Cordial
    // last got it as far as a successful `dlopen`, because Cordial's own shim
    // is versioned too and an old Roblox build can import a symbol this one
    // does not answer -- which fails right above this line, before any window
    // appears. A version picker that offers a build nothing has ever loaded is
    // offering that crash, so the record has to be written by the thing that
    // did the loading and after it succeeded. Written anywhere earlier it would
    // say the same thing about a build that crashes and one that does not.
    if let Some(entry) = cordial_update::store::entry_at(std::path::Path::new(&opt.lib_dir)) {
        let _ = cordial_update::store::record_loaded_by(&entry, env!("CARGO_PKG_VERSION"));
    }
    match lib.symbol("JNI_OnLoad") {
        Some(p) => tracing::debug!(target: "jni", "JNI_OnLoad {p:p}"),
        None => tracing::warn!(target: "jni", "JNI_OnLoad not found"),
    }

    if opt.jni_onload {
        if let Some(p) = lib.symbol("JNI_OnLoad") {
            let vm = match linker::jni::create_vm() {
                Some(vm) => vm,
                None => {
                    tracing::error!(target: "jni", "could not create a JavaVM");
                    return ExitCode::FAILURE;
                }
            };
            tracing::debug!(target: "jni", "JavaVM at {vm:p}; calling JNI_OnLoad");

            let onload_started = Instant::now();
            // SAFETY: `p` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            match unsafe { linker::jni::call_on_load(p) } {
                // JNI versions are 0x000M_000m; 0x00010006 is JNI_VERSION_1_6.
                Ok(rc) => {
                    tracing::debug!(target: "jni", "JNI_OnLoad returned {rc:#x} = JNI {}.{}", rc >> 16, rc & 0xffff);
                    if time_ctors {
                        tracing::info!(
                            target: "linker",
                            "TIMING first constructor to JNI_OnLoad returning: {:.3?} (JNI_OnLoad {:.3?})",
                            ctors_started.elapsed(),
                            onload_started.elapsed()
                        );
                    }
                }
                Err(e) => {
                    tracing::error!(target: "jni", "JNI_OnLoad failed: {e}");
                    tracing::error!(
                        target: "jni",
                        "Roblox expects the Android bring-up sequence, not a bare \
                         JNI_OnLoad: a JavaVM, then \
                         GameActivity.initializeNativeCode called from Java with a real \
                         Activity. See docs/framework-api-inventory.md §3.3."
                    );
                }
            }

            if opt.game_activity {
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
                    // The bridge sequence, without a handle and without AGDK.
                    let (rw, rh) = requested_resolution();
                    match cordial_runtime::android::open_window(rw, rh, &cordial_shell::host_window::title()) {
                        Err(e) => {
                            tracing::error!(target: "window", "no window: {e}");
                            WINDOW_FAILED.store(true, std::sync::atomic::Ordering::Relaxed);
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
                                    2 => unsafe {
                                        linker::game_activity::appbridge_start_app(f, &apk_path, width, height)
                                    },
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
                            cordial_runtime::android::looper::pump(
                                std::time::Duration::from_secs(opt.run_seconds),
                                None,
                            );
                        }
                    }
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
                    (f, _) => {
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
                        // Kept separately because `files` is moved into a
                        // closure further down, and the disk report needs the
                        // path at two moments either side of that.
                        let data_root = std::path::PathBuf::from(&files);
                        let cache = format!("{root}/cache");
                        for d in [&files, &cache] {
                            if let Err(e) = std::fs::create_dir_all(d) {
                                tracing::warn!(target: "startup", "could not create {d}: {e}");
                            }
                        }
                        // Android's framework prepares the UI thread's looper
                        // before any app code runs, and AGDK's
                        // initializeNativeCode bails out with a zero handle if
                        // ALooper_forThread returns null. Nothing else prepares
                        // one here.
                        if !cordial_runtime::android::looper::prepare_for_current_thread() {
                            tracing::error!(target: "startup", "could not prepare a looper for this thread");
                            return ExitCode::FAILURE;
                        }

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
                        if let Some(f) = lib
                            .symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeInitClientSettings")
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
                            .filter(|_| {
                                (std::env::var_os("CORDIAL_NO_BOOTSTRAP").is_some()
                                    || std::env::var_os("CORDIAL_EARLY_SETTINGS").is_some())
                                    && std::env::var_os("CORDIAL_LATE_SETTINGS").is_none()
                            })
                        {
                            let settings = cordial_runtime::client_settings::load(opt.client_settings.as_deref())
                                .unwrap_or_default();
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
                            if let Some(ms) =
                                std::env::var("CORDIAL_SETTLE_MS").ok().and_then(|v| v.parse::<u64>().ok())
                            {
                                tracing::info!(target: "startup", "settling for {ms} ms before initializeNativeCode");
                                std::thread::sleep(std::time::Duration::from_millis(ms));
                            }
                        }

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
                        let which =
                            std::env::var("CORDIAL_EARLY_DIRS").unwrap_or_else(|_| "files,cache,baseurl".to_string());
                        if which != "off" && which != "0" {
                            let want =
                                |k: &str| which == "1" || which == "all" || which.split(',').any(|p| p.trim() == k);
                            const SETTINGS: &str = "com/roblox/engine/jni/NativeSettingsInterface";
                            let external = format!("{root}/external");
                            if let Err(e) = std::fs::create_dir_all(&external) {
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
                                if key == "files" && !std::path::Path::new(&format!("{files}/exe/cacert.pem")).exists()
                                {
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
                                    Some(f) => {
                                        match unsafe { linker::game_activity::call_static_strings(f, SETTINGS, args) } {
                                            Ok(()) => tracing::debug!(target: "startup", "{name} ok (early)"),
                                            Err(e) => tracing::warn!(target: "startup", "{name} failed (early): {e}"),
                                        }
                                    }
                                }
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
                        let late = std::env::var_os("CORDIAL_LATE_SETTINGS").is_some();
                        // Recorded rather than re-derived at the wait site below:
                        // `wait_for_settings_delivery` needs to know whether
                        // `run_bootstrap` will ever set `SETTINGS_DELIVERED` at
                        // all, and the answer is exactly this condition.
                        let bootstrap_installed = std::env::var_os("CORDIAL_NO_BOOTSTRAP").is_none() && !late;
                        if bootstrap_installed {
                            const FLAG_NAMES: &str = include_str!("../../native-flag-names.txt");
                            // Read once, ahead of the struct literal, because
                            // both `settings` and `settings_source` below come
                            // from this one call and a struct literal cannot
                            // share a `let` between two of its own fields.
                            let (settings_body, settings_source) =
                                cordial_runtime::client_settings::load_reporting(opt.client_settings.as_deref());
                            let plan = BootstrapPlan {
                                settings_native: lib
                                    .symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeInitClientSettings")
                                    .map_or(0, |p| p as usize),
                                post_native: lib
                                    .symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativePostClientSettingsLoadedInitialization3")
                                    .map_or(0, |p| p as usize),
                                flags_native: lib
                                    .symbol("Java_com_roblox_client_flags_FlagJniInterface_nativeInitializeNativeFlags")
                                    .map_or(0, |p| p as usize),
                                preload_native: lib
                                    .symbol("Java_com_roblox_client_startup_MainGameActivity_nativePreloadFlagOverrides")
                                    .map_or(0, |p| p as usize),
                                cached_native: lib
                                    .symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeInitClientSettingsCachedCompressed")
                                    .map_or(0, |p| p as usize),
                                library: cordial_update::engine::library_in(
                                    std::path::Path::new(&opt.lib_dir),
                                )
                                .display()
                                .to_string(),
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
                        let opened =
                            cordial_runtime::android::open_window(rw, rh, &cordial_shell::host_window::title());
                        if let Ok(w) = &opened {
                            cordial_runtime::android::describe_display(w);
                        }

                        // Without GameActivity nothing calls `bootstrapTheApp`
                        // back, so the settings are delivered here, on this
                        // thread, where `initializeNativeCode` would have
                        // triggered them. That is ActivityNativeMain's order in
                        // the Waydroid capture too: `nativeInitClientSettings`
                        // and the flags arrive from Java before
                        // `nativeAppBridgeAppStart`. The handle is 0, which every
                        // AGDK call below either refuses or is skipped for.
                        let initialized = match f {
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
                        };
                        match initialized {
                            Ok(handle) => {
                                tracing::debug!(target: "startup", "native handle {handle:#x}");

                                // The engine renders into an ANativeWindow, so
                                // there has to be a real one before the surface
                                // callbacks arrive.
                                match opened {
                                    Err(e) => {
                                        tracing::error!(target: "window", "no window: {e}");
                                        WINDOW_FAILED.store(true, std::sync::atomic::Ordering::Relaxed);
                                    }
                                    Ok(w) => {
                                        let (width, height, format) = w.geometry();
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
                                        let (mm_w, mm_h) =
                                            cordial_runtime::android::display_physical_mm().unwrap_or((0, 0));
                                        linker::game_activity::set_display_physical_mm(mm_w, mm_h);

                                        // The engine's own init sequence, in the
                                        // order MainGameActivity.onCreate runs it.
                                        // Without the asset manager the engine
                                        // cannot read its own content, which is
                                        // why nothing downstream ever starts —
                                        // no app shell, no network, no frame.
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
                                        let external = format!("{root}/external");
                                        let _ = std::fs::create_dir_all(&external);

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
                                        cordial_runtime::android::system::set_files_dir(std::path::Path::new(
                                            files.as_str(),
                                        ));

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
                                        let dirs: &[(&str, Vec<&str>)] = &[
                                            (
                                                "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetFilesDirectory",
                                                vec![files.as_str()],
                                            ),
                                            (
                                                "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetCacheDirectory",
                                                vec![cache.as_str()],
                                            ),
                                            (
                                                "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetExternalDirectory",
                                                vec![external.as_str()],
                                            ),
                                            (
                                                "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetBaseDataDirectories",
                                                vec![files.as_str(), cache.as_str()],
                                            ),
                                        ];
                                        let assets_now = asset_folder(&opt.apk);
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
                                        let prefs = format!("{files}/appData/GlobalBasicSettings_13.xml");
                                        let dirs2: &[(&str, &str, Vec<&str>)] = &[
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
                                                vec![
                                                    "content/guac/defaultConfigs/GuacDefaultPolicy-GlobalDist.json",
                                                ],
                                            ),
                                            (
                                                "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetPreferencesFile",
                                                SETTINGS,
                                                vec![prefs.as_str()],
                                            ),
                                            (
                                                "Java_com_roblox_client_startup_MainGameActivity_nativeSetAssetPath",
                                                "com/roblox/client/startup/MainGameActivity",
                                                vec![assets_now.as_str()],
                                            ),
                                            (
                                                "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetRobloxVersion",
                                                SETTINGS,
                                                // Read out of the binary by
                                                // `engine_version`. See there for
                                                // why this is no longer a literal.
                                                vec![engine_ver.as_str()],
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
                                                vec!["GoogleAndroidApp"],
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
                                                vec![std::env::var("CORDIAL_CHANNEL").unwrap_or_else(|_| "production".into()).leak()],
                                                // `nativeSetBaseUrl` is not here
                                                // because this is too late for it.
                                                // See the `CORDIAL_EARLY_DIRS`
                                                // block above.
                                            ),
                                        ];
                                        if let Some(f) = lib.symbol(
                                            "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetDeviceInfo",
                                        ) {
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

                                        // The content store, after the
                                        // directories above are set and before
                                        // anything asks for an asset. The engine
                                        // reports "RbxStorage is not initialized"
                                        // on every run without this.
                                        if let Some(f) = lib.symbol(
                                            "Java_com_roblox_client_LocalStorageManager_initStorageManagerNativeV3",
                                        ) {
                                            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                            match unsafe {
                                                linker::game_activity::init_storage_manager(f, &files, &cache)
                                            } {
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

                                        for (name, cls, args) in dirs2 {
                                            match lib.symbol(name) {
                                                None => tracing::warn!(target: "startup", "{name} not exported"),
                                                // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                                Some(f) => match unsafe {
                                                    linker::game_activity::call_static_strings(f, cls, args)
                                                } {
                                                    Ok(()) => tracing::debug!(
                                                        target: "startup",
                                                        "{} ok",
                                                        name.rsplit('_').next().unwrap_or(name)
                                                    ),
                                                    Err(e) => tracing::warn!(target: "startup", "{name} failed: {e}"),
                                                },
                                            }
                                        }

                                        for (name, args) in dirs {
                                            match lib.symbol(name) {
                                                None => tracing::warn!(target: "startup", "{name} not exported"),
                                                // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                                Some(f) => match unsafe {
                                                    linker::game_activity::call_static_strings(f, SETTINGS, args)
                                                } {
                                                    Ok(()) => tracing::debug!(
                                                        target: "startup",
                                                        "{} ok",
                                                        name.rsplit('_').next().unwrap_or(name)
                                                    ),
                                                    Err(e) => tracing::warn!(target: "startup", "{name} failed: {e}"),
                                                },
                                            }
                                        }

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
                                            Some(ua) => match lib.symbol(
                                                "Java_com_roblox_engine_jni_NativeGLInterface_setWebviewUserAgent",
                                            ) {
                                                None => tracing::warn!(
                                                    target: "webview",
                                                    "setWebviewUserAgent not exported by this build"
                                                ),
                                                // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                                Some(f) => match unsafe {
                                                    linker::game_activity::call_static_strings(
                                                        f,
                                                        "com/roblox/engine/jni/NativeGLInterface",
                                                        &[ua.as_str()],
                                                    )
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
                                            match lib.symbol(
                                                "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetMultipleCookies",
                                            ) {
                                                None => tracing::warn!(
                                                    target: "cookies",
                                                    "[cookies] nativeSetMultipleCookies not exported; a saved session cannot be restored"
                                                ),
                                                // SAFETY: the symbol resolved
                                                // under its own name, so it is
                                                // the static native this
                                                // signature describes.
                                                Some(f) => unsafe {
                                                    cordial_runtime::cookies::set_push(f)
                                                },
                                            }
                                            match lib.symbol(
                                                "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeGetCookiesForDomain",
                                            ) {
                                                None => tracing::warn!(
                                                    target: "cookies",
                                                    "[cookies] nativeGetCookiesForDomain not exported; a session cannot be saved"
                                                ),
                                                // SAFETY: as above.
                                                Some(f) => unsafe {
                                                    cordial_runtime::cookies::set_pull(f)
                                                },
                                            }

                                            // The engine's own notification that
                                            // its jar changed. Verified firing
                                            // four times in the Waydroid capture
                                            // on a logged-out start — the device
                                            // and tracking cookies exercise the
                                            // identical plumbing an auth cookie
                                            // does.
                                            match lib.symbol(
                                                "Java_com_roblox_universalapp_cookie_JNICookieProtocol_updateOnSetCookieHandler",
                                            ) {
                                                None => tracing::warn!(
                                                    target: "cookies",
                                                    "[cookies] updateOnSetCookieHandler not exported; cookie changes will not be noticed"
                                                ),
                                                // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                                Some(f) => match unsafe { linker::game_activity::cookies_register_handler(
                                                    f,
                                                    cordial_runtime::cookies::observe_host,
                                                ) } {
                                                    Ok(()) => tracing::debug!(target: "cookies", "[cookies] OnSetCookieHandler registered"),
                                                    Err(e) => tracing::warn!(target: "cookies", "[cookies] updateOnSetCookieHandler failed: {e}"),
                                                },
                                            }
                                        } else {
                                            tracing::info!(target: "cookies", "[cookies] persistence off (CORDIAL_SKIP_COOKIES)");
                                        }

                                        let files = files.clone();
                                        let cache = cache.clone();
                                        let steps: Vec<(
                                            &str,
                                            Box<dyn Fn(*mut std::ffi::c_void) -> Result<(), String>>,
                                        )> = vec![
                                            (
                                                "Java_com_roblox_client_JNIAAssetManagerSetup_initNative",
                                                Box::new(|f| {
                                                    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                                    unsafe { linker::game_activity::asset_manager_init(f) }
                                                }),
                                            ),
                                            (
                                                "Java_com_roblox_client_LocalStorageManager_initStorageManagerNativeV3",
                                                Box::new(move |f| {
                                                    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                                    unsafe { linker::game_activity::storage_init(f, &files, &cache) }
                                                }),
                                            ),
                                        ];
                                        for (name, run) in steps {
                                            match lib.symbol(name) {
                                                None => tracing::warn!(target: "startup", "{name} not exported"),
                                                Some(f) => match run(f) {
                                                    Ok(()) => tracing::debug!(
                                                        target: "startup",
                                                        "{} ok",
                                                        name.rsplit('_').next().unwrap_or(name)
                                                    ),
                                                    Err(e) => tracing::warn!(target: "startup", "{name} failed: {e}"),
                                                },
                                            }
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

                                        if let Some(p) = lib.symbol(
                                            "Java_com_roblox_client_startup_MainGameActivity_nativeAppBridgeSetInitParams",
                                        ) {
                                            // `PlatformParams.assetFolderPath`,
                                            // which is the same field the app
                                            // bridge gets — so it takes the same
                                            // unpacked `content` directory, not
                                            // the `.apk`. Naming the archive here
                                            // made every path the engine built
                                            // from it a file inside a file.
                                            // SAFETY: `p` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                            match unsafe { linker::game_activity::set_init_params(
                                                p,
                                                &asset_folder(&opt.apk),
                                                width,
                                                height,
                                            ) } {
                                                Ok(()) => tracing::debug!(target: "startup", "init params set"),
                                                Err(e) => tracing::warn!(target: "startup", "init params failed: {e}"),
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
                                        if let Some(f) = lib.symbol(
                                            "Java_com_roblox_engine_jni_NativeInputInterface_nativeUpdateScreenOrientation",
                                        ) {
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
                                        let already = BOOTSTRAP_RAN.load(std::sync::atomic::Ordering::SeqCst)
                                            || std::env::var_os("CORDIAL_LATE_SETTINGS").is_some();
                                        if already {
                                            tracing::debug!(target: "flags", "settings and flags already delivered by bootstrapTheApp");
                                        }
                                        if let Some(f) = lib
                                            .symbol(
                                                "Java_com_roblox_engine_jni_NativeGLInterface_nativeInitClientSettings",
                                            )
                                            .filter(|_| !already)
                                        {
                                            // Cordial is the host app, so
                                            // Cordial does the fetch the app
                                            // would do. Cached on disk, so a
                                            // repeat launch is not a repeat
                                            // request.
                                            let settings =
                                                cordial_runtime::client_settings::load(opt.client_settings.as_deref())
                                                    .unwrap_or_default();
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
                                            let pos = std::env::var("CORDIAL_CS_POS")
                                                .ok()
                                                .and_then(|v| v.parse::<u8>().ok())
                                                .unwrap_or(0);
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
                                        if let Some(f) = lib
                                                .symbol(
                                                    "Java_com_roblox_engine_jni_NativeGLInterface_nativePostClientSettingsLoadedInitialization3",
                                                )
                                                .filter(|_| !already)
                                            {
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

                                        // Flags before anything else asks for
                                        // them: bootstrapTheApp's whole job is to
                                        // reach this, and the engine reports
                                        // onFlagsFailed without it.
                                        if let Some(f) = lib
                                            .symbol(
                                                "Java_com_roblox_client_flags_FlagJniInterface_nativeInitializeNativeFlags",
                                            )
                                            .filter(|_| !already)
                                        {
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
                                            const FLAG_NAMES: &str = include_str!(
                                                "../../native-flag-names.txt"
                                            );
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
                                        if let Some(json) = opt.flag_overrides.as_deref() {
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
                                            if let Some(f) = lib.symbol(
                                                "Java_com_roblox_client_startup_MainGameActivity_nativePreloadFlagOverrides",
                                            ) {
                                                // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                                match unsafe { linker::game_activity::preload_flag_overrides(
                                                    f, json,
                                                ) } {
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
                                            } else {
                                                tracing::warn!(
                                                    target: "flags",
                                                    "nativePreloadFlagOverrides not exported"
                                                );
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
                                        if let Some(f) =
                                            lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_readLocalFlags")
                                        {
                                            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                            match unsafe { linker::game_activity::read_local_flags(f) } {
                                                Ok(()) => tracing::debug!(target: "flags", "local flags read"),
                                                Err(e) => tracing::warn!(target: "flags", "readLocalFlags failed: {e}"),
                                            }
                                        }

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

                                        // Kicks the engine's initialisation once
                                        // everything it depends on is in place.
                                        if let Some(f) = lib
                                            .symbol("Java_com_roblox_client_startup_MainGameActivity_nativeRetryInit")
                                        {
                                            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                            match unsafe { linker::game_activity::call_bare(f) } {
                                                Ok(()) => tracing::debug!(target: "startup", "retryInit ok"),
                                                Err(e) => tracing::warn!(target: "startup", "retryInit failed: {e}"),
                                            }
                                        }

                                        // Resolve the input path Roblox's own
                                        // interface reads. AGDK's
                                        // onTouchEventNative is accepted by the
                                        // engine and ignored by the Lua UI; this
                                        // is what actually moves anything.
                                        {
                                            let mv = lib.symbol(
                                                "Java_com_roblox_engine_jni_NativeInputInterface_nativePassMouseMove",
                                            ).unwrap_or(std::ptr::null_mut());
                                            let bt = lib.symbol(
                                                "Java_com_roblox_engine_jni_NativeInputInterface_nativePassMouseButton",
                                            ).unwrap_or(std::ptr::null_mut());
                                            let wh = lib.symbol(
                                                "Java_com_roblox_engine_jni_NativeInputInterface_nativePassMouseWheel",
                                            ).unwrap_or(std::ptr::null_mut());
                                            let ke = lib
                                                .symbol(
                                                    "Java_com_roblox_engine_jni_NativeGLInterface_nativePassKeyEvent",
                                                )
                                                .unwrap_or(std::ptr::null_mut());
                                            let tx = lib
                                                .symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativePassText")
                                                .unwrap_or(std::ptr::null_mut());
                                            let sy = lib.symbol(
                                                "Java_com_roblox_engine_jni_NativeGLInterface_syncTextboxTextAndCursorPosition2",
                                            ).unwrap_or(std::ptr::null_mut());
                                            let uk = lib
                                                .symbol(
                                                    "Java_com_roblox_engine_jni_NativeGLInterface_updateKeyboardSize",
                                                )
                                                .unwrap_or(std::ptr::null_mut());
                                            cordial_runtime::android::input::set_input_natives(
                                                mv, bt, wh, ke, tx, sy, uk,
                                            );
                                            if mv.is_null() || bt.is_null() {
                                                tracing::debug!(target: "input", "NativeInputInterface not fully exported; UI input will not work");
                                            }
                                            // Named separately from the pair
                                            // above, because a build that
                                            // exports move and button but not
                                            // wheel has a working pointer and a
                                            // dead scroll wheel — which is
                                            // exactly the report this line was
                                            // added chasing, and "UI input will
                                            // not work" would be the wrong
                                            // thing to print for it.
                                            report_native(
                                                "nativePassMouseWheel",
                                                !wh.is_null(),
                                                "the scroll wheel will do nothing",
                                            );

                                            // The six gamepad natives, resolved
                                            // together and stored together.
                                            //
                                            // Reported once here rather than at
                                            // first use, and named individually
                                            // when any is missing, because the
                                            // failure this guards against is
                                            // silent by construction: a build
                                            // exporting the event natives but
                                            // not the registration ones would
                                            // take every button event and have
                                            // been told nothing about the
                                            // device they belong to.
                                            // `set_gamepad_natives` stores none
                                            // of them in that case, so the
                                            // gap is here in the log rather
                                            // than in a player's hands.
                                            {
                                                let sym = |n: &str| lib.symbol(n).unwrap_or(std::ptr::null_mut());
                                                let missing = cordial_runtime::android::input::set_gamepad_natives(
                                                    sym("Java_com_roblox_engine_jni_NativeInputInterface_nativeGamepadConnectEventWithGamepadType"),
                                                    sym("Java_com_roblox_engine_jni_NativeInputInterface_nativeGamepadDisconnectEvent"),
                                                    sym("Java_com_roblox_engine_jni_NativeInputInterface_nativeGamepadButtonEvent"),
                                                    sym("Java_com_roblox_engine_jni_NativeInputInterface_nativeGamepadAxisEvent"),
                                                    sym("Java_com_roblox_engine_jni_NativeInputInterface_nativeSetGamepadSupportedKeyWithGamepadType"),
                                                    sym("Java_com_roblox_engine_jni_NativeInputInterface_nativeSetGamepadSupportedMotionWithGamepadType"),
                                                );
                                                if missing.is_empty() {
                                                    tracing::debug!(target: "input", "gamepad natives resolved (all six)");
                                                } else {
                                                    tracing::warn!(
                                                        target: "input",
                                                        "gamepad disabled; not exported: {}",
                                                        missing.join(", ")
                                                    );
                                                }
                                            }

                                            // The one native on this interface
                                            // Cordial reads rather than writes:
                                            // whether the engine wants the
                                            // pointer locked to the window
                                            // centre. Nothing had ever called
                                            // it, so a first-person camera had
                                            // no way to ask for the cursor.
                                            // See `input::engine_wants_pointer_lock`
                                            // for what is still INFERRED about
                                            // which direction it is meant to be
                                            // read in.
                                            let ml = lib.symbol(
                                                "Java_com_roblox_engine_jni_NativeInputInterface_nativeGetMainWindowIsMouseLockedCenter",
                                            ).unwrap_or(std::ptr::null_mut());
                                            cordial_runtime::android::input::set_mouse_lock_native(ml);
                                            // The finger counterpart to
                                            // nativePassMouseButton, and a
                                            // native Cordial had never called
                                            // because it had never had a
                                            // `wl_touch` to call it from. Its
                                            // descriptor `(IFFIII)V` is read
                                            // out of this build's dex; what
                                            // its three action values mean is
                                            // still INFERRED -- see
                                            // `input::TOUCH_DOWN`.
                                            let pi = lib
                                                .symbol(
                                                    "Java_com_roblox_engine_jni_NativeInputInterface_nativePassInput",
                                                )
                                                .unwrap_or(std::ptr::null_mut());
                                            cordial_runtime::android::input::set_pass_input_native(pi);
                                            report_native("nativePassInput", !pi.is_null(), "touch reaches AGDK only");
                                            // The other native on this
                                            // interface Cordial reads rather
                                            // than writes: where the focused
                                            // text box is. `showKeyboard`
                                            // volunteers the same thing and is
                                            // preferred, but it volunteers it
                                            // before a modal has laid out --
                                            // see `sync_text_overlay`.
                                            let gt = lib
                                                .symbol(
                                                    "Java_com_roblox_engine_jni_NativeGLInterface_nativeGetTextBoxInfo",
                                                )
                                                .unwrap_or(std::ptr::null_mut());
                                            cordial_runtime::android::input::set_textbox_info_native(gt);
                                            report_native(
                                                "nativeGetTextBoxInfo",
                                                !gt.is_null(),
                                                "a box focused with no geometry falls back to a placed bar",
                                            );
                                            // Enter on a single-line box: what
                                            // Android's IME action listener
                                            // calls once the final text is
                                            // synced. See `input::return_pressed`.
                                            let rp = lib.symbol(
                                                "Java_com_roblox_engine_jni_NativeGLInterface_nativeReturnPressedFromOnScreenKeyboard",
                                            ).unwrap_or(std::ptr::null_mut());
                                            cordial_runtime::android::input::set_return_pressed_native(rp);
                                            report_native(
                                                "nativeReturnPressedFromOnScreenKeyboard",
                                                !rp.is_null(),
                                                "Enter on a single-line box reaches the engine as a raw key",
                                            );
                                            report_native(
                                                "nativeGetMainWindowIsMouseLockedCenter",
                                                !ml.is_null(),
                                                "pointer capture falls back to the mouse button alone",
                                            );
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
                                        if std::env::var_os("CORDIAL_SIGNIN_PROBE").is_some() {
                                            match lib.symbol(
                                                "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeIsLuaLoginEnabled",
                                            ) {
                                                None => tracing::warn!(
                                                    target: "identity",
                                                    "nativeIsLuaLoginEnabled not exported"
                                                ),
                                                // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                                Some(f) => match unsafe { linker::game_activity::call_static_bare_bool(
                                                    f, SETTINGS,
                                                ) } {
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

                                        // Android's Application.ActivityLifecycleCallbacks
                                        // order. The engine stores per-Activity
                                        // context as these fire, and nothing was
                                        // driving them — which is why it held a
                                        // null JNIEnv on the game thread.
                                        {
                                            const PREFIX: &str =
                                                "Java_com_roblox_universalapp_activitylifecyclecallbacks_JNIActivityLifecycleCallbacks_";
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
                                                    match unsafe {
                                                        linker::game_activity::activity_lifecycle(f, activity)
                                                    } {
                                                        Ok(()) => fired += 1,
                                                        Err(e) => {
                                                            tracing::warn!(target: "startup", "{stage} failed: {e}")
                                                        }
                                                    }
                                                }
                                            }
                                            tracing::debug!(target: "startup", "activity lifecycle: {fired}/9 fired");
                                        }

                                        // Globals before the app bridge:
                                        // StartLuaAppDM without them crashes on a
                                        // null JNIEnv the engine expects the
                                        // globals init to have stored. Skipped
                                        // when they were already run early.
                                        if !globals_early {
                                            call_globals(&lib, "late");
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
                                        if let Some(ms) = std::env::var("CORDIAL_POST_BEFORE_BRIDGE")
                                            .ok()
                                            .and_then(|v| v.parse::<u64>().ok())
                                        {
                                            match lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativePostClientSettingsLoadedInitialization3") {
                                                None => tracing::warn!(target: "startup", "pre-bridge post: not exported"),
                                                // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                                Some(f) => match unsafe { linker::game_activity::post_client_settings_loaded(f) } {
                                                    Ok(()) => tracing::debug!(target: "startup", "pre-bridge post: postClientSettingsLoadedInitialization3 ok"),
                                                    Err(e) => tracing::warn!(target: "startup", "pre-bridge post failed: {e}"),
                                                },
                                            }
                                            if ms > 0 {
                                                tracing::info!(target: "startup", "pre-bridge post: holding the bridge for {ms} ms");
                                                std::thread::sleep(std::time::Duration::from_millis(ms));
                                            }
                                        }

                                        // The app bridge proper. ActivitySplash —
                                        // the only launcher Activity — defaults
                                        // to ActivityNativeMain, not the AGDK
                                        // MainGameActivity, and this is the chain
                                        // that actually brings the client up.
                                        let apk_path = asset_folder(&opt.apk);
                                        if let Some(f) = lib.symbol(
                                            "Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2InitWithParams",
                                        ) {
                                            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                            match unsafe { linker::game_activity::appbridge_init(
                                                f, &apk_path, width, height,
                                            ) } {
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
                                        if cordial_runtime::cookies::enabled() {
                                            match lib.symbol(
                                                "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetMultipleCookies",
                                            ) {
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
                                                        if let Some(g) = lib.symbol(
                                                            "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeGetCookiesForDomain",
                                                        ) {
                                                            // SAFETY: `f`/`g` are natives resolved via symbol lookups against the loaded libroblox.so, which is never unloaded.
                                                            unsafe {
                                                                cordial_runtime::cookies::probe(f, g, "restore");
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
                                        if cordial_runtime::identity::enabled() {
                                            match lib.symbol(
                                                "Java_com_roblox_engine_jni_NativeSettingsInterface_nativeSetUserId",
                                            ) {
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
                                        if let Ok(ms) = std::env::var("CORDIAL_BRIDGE_DELAY_MS") {
                                            if let Ok(ms) = ms.parse::<u64>() {
                                                tracing::info!(target: "startup", "holding the bridge back {ms}ms before StartLuaAppDM");
                                                std::thread::sleep(std::time::Duration::from_millis(ms));
                                            }
                                        }
                                        if std::env::var_os("CORDIAL_SKIP_LUA_DM").is_none() {
                                            if let Some(f) = lib.symbol(
                                            "Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeStartLuaAppDM",
                                        ) {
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
                                            let _ = cordial_runtime::android::looper::STARTUP_RECOVERY
                                                .set(Box::new(move || {
                                                    // SAFETY: `addr as *mut std::ffi::c_void` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                                    unsafe { linker::game_activity::appbridge_call_bare(
                                                        addr as *mut std::ffi::c_void,
                                                    ) }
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
                                        if let Some(f) = lib.symbol(
                                            "Java_com_roblox_engine_jni_NativeGLInterface_setTaskSchedulerBackgroundMode",
                                        ) {
                                            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                            match unsafe { linker::game_activity::call_static_bool_string(
                                                f,
                                                "com/roblox/engine/jni/NativeGLInterface",
                                                false,
                                                "ASMA.start",
                                            ) } {
                                                Ok(()) => tracing::debug!(target: "startup", "task scheduler foregrounded"),
                                                Err(e) => {
                                                    tracing::warn!(target: "startup", "setTaskSchedulerBackgroundMode failed: {e}")
                                                }
                                            }
                                        }

                                        // And the call that delivers the surface.
                                        if let Some(f) = lib.symbol(
                                            "Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2StartAppWithParams",
                                        ) {
                                            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                            match unsafe { linker::game_activity::appbridge_start_app(
                                                f, &apk_path, width, height,
                                            ) } {
                                                Ok(()) => tracing::debug!(target: "startup", "app started with surface"),
                                                Err(e) => tracing::error!(target: "startup", "StartApp failed: {e}"),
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
                                        if opt.app_bridge && std::env::var_os("CORDIAL_NO_MAQUETTES_INIT").is_none() {
                                            if let Some(f) = lib
                                                .symbol("Java_com_roblox_engine_jni_NativeGLInterface_initMaquettesSDK")
                                            {
                                                let addr = f as usize;
                                                let spawned = std::thread::Builder::new()
                                                    .name("maquettes-sdk".into())
                                                    .spawn(move || {
                                                        match unsafe { linker::game_activity::call_static_activity(
                                                            addr as *mut std::ffi::c_void,
                                                            "com/roblox/engine/jni/NativeGLInterface",
                                                        ) } {
                                                            Ok(()) => tracing::debug!(target: "startup", "initMaquettesSDK returned"),
                                                            Err(e) => tracing::warn!(target: "startup", "initMaquettesSDK failed: {e}"),
                                                        }
                                                    });
                                                if let Err(e) = spawned {
                                                    tracing::debug!(target: "startup", "initMaquettesSDK: no thread: {e}");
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
                                        if std::env::var_os("CORDIAL_SKIP_UPDATE_SURFACE").is_none() {
                                            for (native, game) in [
                                                ("Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2UpdateSurfaceAppWithPlatformParams", false),
                                                ("Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2UpdateSurfaceGameWithPlatformParams", true),
                                            ] {
                                                let which = if game { "game" } else { "app" };
                                                match lib.symbol(native) {
                                                    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                                    Some(f) => match unsafe { linker::game_activity::appbridge_update_surface(
                                                        f, &apk_path, width, height, game,
                                                    ) } {
                                                        Ok(()) => tracing::debug!(target: "startup", "surface+platform params delivered ({which})"),
                                                        Err(e) => tracing::warn!(target: "startup", "UpdateSurface {which} failed: {e}"),
                                                    },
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

                                        report_disk(&data_root, DiskMoment::BeforeLaunch);
                                        // No AGDK lifecycle to drive without
                                        // GameActivity: the surface has already
                                        // gone through StartAppWithParams and
                                        // UpdateSurfaceApp above, which is all
                                        // ActivityNativeMain delivers on Android.
                                        let started = if opt.app_bridge {
                                            tracing::debug!(target: "startup", "app bridge: no AGDK lifecycle; surface delivered through the bridge only");
                                            Ok(())
                                        } else {
                                            linker::game_activity::start(handle, width, height, format)
                                        };
                                        match started {
                                            Ok(()) => {
                                                tracing::debug!(target: "startup", "surface handed to the engine");

                                                // `CORDIAL_LATE_POST_MS=2000`
                                                // repeats the post-settings call
                                                // here, seconds after the
                                                // bootstrap already made it.
                                                //
                                                // On Android this native is what
                                                // raises the block Cordial has
                                                // never produced -- ClientRunInfo,
                                                // the QoS handler, Mimalloc,
                                                // IxpStorageManager, the tombstone
                                                // read, and RbxStorage::init all
                                                // follow it within 25 ms. Sober
                                                // makes the call at 3.067s, about
                                                // 1.7 seconds after its engine is
                                                // alive. Cordial makes it inside
                                                // `bootstrapTheApp`, before the
                                                // engine has opened its own log,
                                                // and the block never appears.
                                                //
                                                // Every ordering tried so far moved
                                                // the settings call and this one
                                                // together, so "the handshake is
                                                // too early" and "this call is too
                                                // early" have never been separated.
                                                // Settings stay where they are, in
                                                // the bootstrap, so the flags still
                                                // load; only this moves.
                                                // On by default now, because it
                                                // is what finally produces
                                                // `gameActivity_onFlagsLoaded`.
                                                // `CORDIAL_LATE_POST_MS=off`
                                                // restores the old behaviour as a
                                                // control.
                                                //
                                                // 250 ms rather than none: at 0 the
                                                // run reaches `Flags-Not-Received=0`,
                                                // better than any delay tried, and
                                                // then segfaults. Something here is
                                                // still racing and the delay hides
                                                // it rather than fixing it. Said
                                                // plainly so the next person does not
                                                // read 250 as a tuned value -- it is
                                                // the smallest number tried that did
                                                // not crash, and the race underneath
                                                // is unfinished work.
                                                //
                                                // **2026-10-16: the sleep is the part that
                                                // hurts, not the lateness.** A post made 20 ms
                                                // after the handoff from a thread of its own
                                                // (`CORDIAL_POST_ASYNC=1`) did not crash, and
                                                // the same 1200 ms made from a thread of its
                                                // own was healthy where it stalled the client
                                                // when this thread slept (docs/analysis/log-startup.md).
                                                let late_post =
                                                    std::env::var("CORDIAL_LATE_POST_MS").ok().map_or(Some(250), |v| {
                                                        if v == "off" {
                                                            None
                                                        } else {
                                                            v.parse::<u64>().ok()
                                                        }
                                                    });
                                                // `CORDIAL_POST_GATE` (ADR-065, #92) holds the post, on a
                                                // launch the engine is waiting for it on, until the engine's log
                                                // shows its first render step. It needs the thread below, so it
                                                // implies it.
                                                let post_gate = match std::env::var("CORDIAL_POST_GATE") {
                                                    Ok(v) => switch_on(Some(&v)),
                                                    Err(_) => cordial_runtime::post_gate::DEFAULT_ON,
                                                };
                                                // `CORDIAL_POST_ASYNC=1`: make the late post, and the retry that
                                                // follows it, from a thread of their own so this one goes on to
                                                // pump the looper at once (#92).
                                                //
                                                // Sleeping here keeps the pump -- and
                                                // so the window's GTK main loop -- from running, and in launches
                                                // where the engine had already started its Lua app on its own (a
                                                // valid flag cache) every sleep of 330 ms or more was followed by
                                                // a client stuck for good in `vkAcquireNextImageKHR` after four
                                                // presents, waiting for the compositor to release a swapchain
                                                // image (docs/analysis/log-startup.md). The post is made from this thread on
                                                // Android's behalf anyway; that it may be made from another is
                                                // `INFERRED` until a launch shows it.
                                                let own_thread = post_async() || post_gate;
                                                if let (true, Some(ms)) = (own_thread, late_post) {
                                                    let post_f = lib
                                                        .symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativePostClientSettingsLoadedInitialization3")
                                                        .map(|p| p as usize);
                                                    let retry_f = lib
                                                        .symbol("Java_com_roblox_client_startup_MainGameActivity_nativeRetryInit")
                                                        .map(|p| p as usize);
                                                    let extra = std::env::var("CORDIAL_POST_AFTER_HOME_MS")
                                                        .ok()
                                                        .and_then(|v| v.parse::<u64>().ok());
                                                    let retry_on = std::env::var("CORDIAL_LATE_RETRY")
                                                        .map_or(true, |v| v != "off");
                                                    tracing::debug!(
                                                        target: "startup",
                                                        "late post: on its own thread, after {ms} ms{}{}",
                                                        extra.map_or(String::new(), |e| format!(" and Home + {e} ms")),
                                                        if post_gate { ", then the engine's first render step" } else { "" }
                                                    );
                                                    let wait_for_home = cordial_runtime::post_gate::waits_for_home(
                                                        signed_in_at_start,
                                                        opt.join_url.is_some(),
                                                    );
                                                    let logs_dir = cordial_runtime::profile::engine_data()
                                                        .join("files/appData/logs");
                                                    let _ = std::thread::Builder::new().name("cordial-late-post".into()).spawn(move || {
                                                        std::thread::sleep(std::time::Duration::from_millis(ms));
                                                        if let Some(extra) = extra {
                                                            if linker::game_activity::flags_failed() == 0 {
                                                                tracing::debug!(target: "startup", "post not held: the engine loaded its flags itself");
                                                            } else {
                                                                let t0 = std::time::Instant::now();
                                                                while linker::game_activity::home_ready() == 0
                                                                    && t0.elapsed() < std::time::Duration::from_secs(3)
                                                                {
                                                                    std::thread::sleep(std::time::Duration::from_micros(500));
                                                                }
                                                                let seen = linker::game_activity::home_ready() != 0;
                                                                tracing::info!(
                                                                    target: "startup",
                                                                    "post held for Home: {} after {} ms, then {extra} ms",
                                                                    if seen { "announced" } else { "NOT announced" },
                                                                    t0.elapsed().as_millis()
                                                                );
                                                                std::thread::sleep(std::time::Duration::from_millis(extra));
                                                            }
                                                        }
                                                        // The engine waits for this call only when its flag load
                                                        // failed; with a valid cache it ignores the call, so there is
                                                        // nothing to order it against.
                                                        if post_gate {
                                                            if linker::game_activity::flags_failed() == 0 {
                                                                tracing::debug!(target: "startup", "post gate: not needed, the engine loaded its flags itself");
                                                            } else if wait_for_home {
                                                                cordial_runtime::post_gate::hold_for_home(&logs_dir);
                                                            } else {
                                                                cordial_runtime::post_gate::hold(&logs_dir);
                                                            }
                                                        }
                                                        match post_f {
                                                            None => tracing::warn!(target: "startup", "late post: not exported"),
                                                            // SAFETY: a native resolved by symbol lookup against the loaded libroblox.so, never unloaded.
                                                            Some(f) => match unsafe { linker::game_activity::post_client_settings_loaded(f as *mut std::ffi::c_void) } {
                                                                Ok(()) => tracing::debug!(target: "startup", "late post: postClientSettingsLoadedInitialization3 ok (after {ms} ms, own thread)"),
                                                                Err(e) => tracing::warn!(target: "startup", "late post failed: {e}"),
                                                            },
                                                        }
                                                        if retry_on {
                                                            match retry_f {
                                                                None => tracing::warn!(target: "startup", "late retry: not exported"),
                                                                // SAFETY: as above.
                                                                Some(f) => match unsafe { linker::game_activity::appbridge_call_bare(f as *mut std::ffi::c_void) } {
                                                                    Ok(()) => tracing::debug!(target: "startup", "late retry: nativeRetryInit ok"),
                                                                    Err(e) => tracing::warn!(target: "startup", "late retry failed: {e}"),
                                                                },
                                                            }
                                                        }
                                                    });
                                                }
                                                if let Some(ms) = late_post.filter(|_| !own_thread) {
                                                    std::thread::sleep(std::time::Duration::from_millis(ms));
                                                    // `CORDIAL_POST_AFTER_HOME_MS=<n>`: hold the post until the
                                                    // engine has announced Home and <n> ms more (#92).
                                                    //
                                                    // EXPERIMENT, off by default. In the engine logs the
                                                    // startup freeze goes with the post landing before the
                                                    // render job's first step (which follows Home by about
                                                    // 30 ms) and the healthy runs with it landing after;
                                                    // `CORDIAL_LATE_POST_MS` cannot guarantee that because
                                                    // Home arrives at a different time every launch. A plain
                                                    // 1200 ms delay was tried once and changed the failure
                                                    // rather than removing it (docs/analysis/log-startup.md), which is why this
                                                    // waits on the engine instead of on the clock. Capped at
                                                    // three seconds so a client that never reaches Home is not
                                                    // held for ever.
                                                    if let Some(extra) = std::env::var("CORDIAL_POST_AFTER_HOME_MS")
                                                        .ok()
                                                        .and_then(|v| v.parse::<u64>().ok())
                                                    {
                                                        // Only when the engine is going to wait for this call: with a valid flag cache
                                                        // (`onFlagsLoaded`) it started its Lua app at `onStart` and ignores the post, and
                                                        // holding Cordial's thread then stalls it instead (measured, docs/analysis/log-startup.md).
                                                        if linker::game_activity::flags_failed() == 0 {
                                                            tracing::debug!(target: "startup", "post not held: the engine loaded its flags itself");
                                                        } else {
                                                            let t0 = std::time::Instant::now();
                                                            while linker::game_activity::home_ready() == 0
                                                                && t0.elapsed() < std::time::Duration::from_secs(3)
                                                            {
                                                                std::thread::sleep(std::time::Duration::from_millis(2));
                                                            }
                                                            let seen = linker::game_activity::home_ready() != 0;
                                                            tracing::info!(
                                                                target: "startup",
                                                                "post held for Home: {} after {} ms, then {extra} ms",
                                                                if seen { "announced" } else { "NOT announced" },
                                                                t0.elapsed().as_millis()
                                                            );
                                                            std::thread::sleep(std::time::Duration::from_millis(extra));
                                                        }
                                                    }
                                                    // Deliver the settings again
                                                    // here, immediately before the
                                                    // post call, so the app-provided
                                                    // document is the freshest thing
                                                    // the engine has when the block
                                                    // runs.
                                                    //
                                                    // Sober's `flagLoaded` arrives
                                                    // from the app handing settings
                                                    // over; Cordial's now arrives
                                                    // from the engine fetching them
                                                    // itself inside
                                                    // `bootstrapTheApp_`. Both end
                                                    // with `continueAfterFlagsLoaded_`
                                                    // and only Sober's is followed by
                                                    // `RbxStorage::init [INIT] user:
                                                    // flagLoaded`, so the two routes
                                                    // may not be equivalent to
                                                    // whatever asks for storage.
                                                    // **Tested and it changes
                                                    // nothing**, so it is off by
                                                    // default and kept only as the
                                                    // record of a disproved theory:
                                                    // with the app delivering the
                                                    // document again here, against a
                                                    // control without it, storage is
                                                    // absent either way. The two
                                                    // routes to `flagLoaded` are not
                                                    // what distinguishes Sober.
                                                    // `CORDIAL_LATE_SETTINGS_TOO=1`
                                                    // turns it back on.
                                                    if std::env::var_os("CORDIAL_LATE_SETTINGS_TOO").is_some() {
                                                        if let Some(sf) = lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeInitClientSettings") {
                                                            let doc = cordial_runtime::client_settings::load(
                                                                opt.client_settings.as_deref(),
                                                            )
                                                            .unwrap_or_default();
                                                            // SAFETY: `sf` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                                            match unsafe { linker::game_activity::init_client_settings(sf, &doc, "", "") } {
                                                                Ok(code) => tracing::info!(target: "flags", "late settings ({} bytes) -> {code}", doc.len()),
                                                                Err(e) => tracing::warn!(target: "flags", "late settings failed: {e}"),
                                                            }
                                                        }
                                                    }
                                                    match lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativePostClientSettingsLoadedInitialization3") {
                                                        None => tracing::warn!(target: "startup", "late post: not exported"),
                                                        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                                        Some(f) => match unsafe { linker::game_activity::post_client_settings_loaded(f) } {
                                                            Ok(()) => tracing::debug!(target: "startup", "late post: postClientSettingsLoadedInitialization3 ok (after {ms} ms)"),
                                                            Err(e) => tracing::warn!(target: "startup", "late post failed: {e}"),
                                                        },
                                                    }

                                                    // `CORDIAL_LATE_RETRY=1` asks
                                                    // the engine to run its init
                                                    // again, here, once the block
                                                    // above has actually produced
                                                    // something.
                                                    //
                                                    // `RbxStorage::init` is logged
                                                    // on Android with
                                                    // `user: flagLoaded` -- the
                                                    // flags-loaded event is what
                                                    // asks for it, and by this
                                                    // point Cordial's verdict has
                                                    // already come back failed
                                                    // twice. Cordial does call
                                                    // `nativeRetryInit`, but early,
                                                    // before any of this ran. This
                                                    // is the same call at the only
                                                    // moment where the state it
                                                    // would retry against is
                                                    // different.
                                                    if std::env::var("CORDIAL_LATE_RETRY").map_or(true, |v| v != "off")
                                                    {
                                                        match lib.symbol("Java_com_roblox_client_startup_MainGameActivity_nativeRetryInit") {
                                                            None => tracing::warn!(target: "startup", "late retry: not exported"),
                                                            // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                                                            Some(f) => match unsafe { linker::game_activity::appbridge_call_bare(f) } {
                                                                Ok(()) => tracing::debug!(target: "startup", "late retry: nativeRetryInit ok"),
                                                                Err(e) => tracing::warn!(target: "startup", "late retry failed: {e}"),
                                                            },
                                                        }
                                                    }
                                                }
                                                // `setInputConnectionNative`: on real
                                                // Android this is Java calling native
                                                // code from inside
                                                // `onCreateInputConnection`, which
                                                // Cordial has no view system to
                                                // trigger — driven directly, once,
                                                // here, so the engine has somewhere
                                                // to send `setState`/
                                                // `setSoftKeyboardActive`/
                                                // `restartInput` before it ever tries.
                                                // `Ok(None)` means the native was not
                                                // registered yet, the same
                                                // not-yet-vs-failed distinction the
                                                // other AGDK natives use.
                                                if !opt.app_bridge {
                                                    match linker::game_activity::set_input_connection(handle) {
                                                        Ok(Some(())) => {
                                                            tracing::debug!(target: "input::text", "InputConnection registered with the engine")
                                                        }
                                                        Ok(None) => {
                                                            tracing::warn!(target: "input::text", "setInputConnectionNative not registered yet; IME state will not reach Cordial")
                                                        }
                                                        Err(e) => {
                                                            tracing::warn!(target: "input::text", "setInputConnectionNative failed: {e}")
                                                        }
                                                    }
                                                }
                                                let secs = opt.run_seconds;
                                                if secs == 0 {
                                                    tracing::debug!(
                                                        target: "startup",
                                                        "pumping the looper until the window is closed (no --run timer)"
                                                    );
                                                } else {
                                                    tracing::debug!(target: "startup", "pumping the looper for {secs}s");
                                                }
                                                // Android's UI thread runs the
                                                // message loop; AGDK put its
                                                // pipes on this thread's looper.
                                                // The same loop also drains
                                                // host mouse/keyboard input and
                                                // delivers it through this
                                                // handle's onTouchEventNative /
                                                // onKeyDownNative/UpNative.
                                                // Plugins run alongside the
                                                // client, in their own
                                                // processes. Started here
                                                // rather than earlier so they
                                                // observe a client that is
                                                // already up, and so a plugin
                                                // that misbehaves cannot
                                                // interfere with bring-up.
                                                let n = cordial_runtime::plugin_host::start_all();
                                                if n > 0 {
                                                    tracing::info!(target: "plugins", "{n} plugin(s) running");
                                                }

                                                // ADR-038's hot-swap
                                                // reconciler: notices a
                                                // plugin installed, removed,
                                                // updated, enabled, disabled
                                                // or granted something new in
                                                // this profile while this
                                                // client keeps running, and
                                                // starts, stops or restarts
                                                // exactly that plugin through
                                                // the same `spawn_one`
                                                // `start_all` just used.
                                                // Started unconditionally,
                                                // after `start_all` rather
                                                // than before it, so its
                                                // first tick's "what is
                                                // running" snapshot already
                                                // matches what `start_all`
                                                // just spawned instead of
                                                // racing it.
                                                cordial_runtime::plugin_host::start_reconciler();

                                                // ADR-026's core bus, from the
                                                // client rather than from a
                                                // plugin. Until this line
                                                // existed the bus had no
                                                // producer under `cordial-run`
                                                // at all: `discord-presence`
                                                // called `lifecycle.subscribe`,
                                                // was told `ok`, and then waited
                                                // for a `cordial/client.launch`
                                                // nothing in the shipping client
                                                // could publish.
                                                //
                                                // Published here rather than at
                                                // the top of `main`, where the
                                                // client was actually asked to
                                                // start, because plugins are
                                                // deliberately started late --
                                                // see the comment above -- and a
                                                // publish before `start_all` has
                                                // nobody to reach. This is the
                                                // first moment the fact can be
                                                // told, not the moment it became
                                                // true.
                                                //
                                                // The profile's *name*, not its
                                                // path. A plugin may reasonably
                                                // key what it remembers by which
                                                // profile is running; it has no
                                                // business learning where the
                                                // user's home directory is, and
                                                // ADR-007's rule that a plugin
                                                // gets the effect rather than the
                                                // channel reads the same way here.
                                                cordial_runtime::plugin_host::publish_core(
                                                    cordial_plugins::core_events::CLIENT_LAUNCH,
                                                    serde_json::json!({
                                                        "profile": cordial_runtime::profile::active()
                                                            .file_name()
                                                            .map(|n| n.to_string_lossy().into_owned()),
                                                    }),
                                                );

                                                // `engine_ver`, read once
                                                // during bring-up, rather than
                                                // `engine_version(&opt.lib_dir)`
                                                // again here. This line called
                                                // it a second time, on the
                                                // reasoning that
                                                // `build_user_agent` reads the
                                                // version by the same function
                                                // -- which is not true.
                                                // `native/init_params.cpp:372`
                                                // reads the environment
                                                // variable set from the very
                                                // read above. Nothing reads
                                                // `libroblox.so` twice, and the
                                                // second read was not free:
                                                // `cordial_update::engine::scan`
                                                // has no early exit, because it
                                                // must reach EOF to notice a
                                                // second, differing candidate.
                                                // That is a byte walk over the
                                                // whole 118 MB library, on the
                                                // main thread, at the moment
                                                // the engine is up and waiting
                                                // for its first pump.
                                                //
                                                // Empty means it was not
                                                // readable, and then nothing is
                                                // published at all -- inventing
                                                // a version is exactly the bug
                                                // `engine_version`'s own
                                                // comment records.
                                                if engine_ver.is_empty() {
                                                    tracing::warn!(
                                                        target: "plugins",
                                                        "plugins: engine version not readable, so cordial/engine.version is not published"
                                                    );
                                                } else {
                                                    cordial_runtime::plugin_host::publish_core(
                                                        cordial_plugins::core_events::ENGINE_VERSION,
                                                        serde_json::json!({ "version": engine_ver }),
                                                    );
                                                }

                                                // Subscribe to the engine's
                                                // openWindow before the pump
                                                // starts, the same point
                                                // `android::clipboard::arm`
                                                // is called from inside that
                                                // pump: the message bus has
                                                // to exist first, and by now
                                                // the app bridge has started.
                                                // This module cannot reach
                                                // `looper::pump` to add
                                                // itself there (off limits
                                                // for this change), so it is
                                                // called from here instead,
                                                // one call earlier than
                                                // clipboard's but after the
                                                // same precondition holds.
                                                cordial_runtime::webview::arm(|name| lib.symbol(name));
                                                // Same shape, same moment,
                                                // for a different later
                                                // caller: `deeplink::
                                                // publish_hybrid_game_launch`
                                                // needs this exact `lib` to
                                                // publish through whenever a
                                                // live Join click arrives,
                                                // which is arbitrarily later
                                                // than this call returns --
                                                // see `arm_live`'s own doc.
                                                cordial_runtime::deeplink::arm_live(lib);
                                                // Same precondition, same
                                                // moment: the bus exists, so
                                                // the outbound half of
                                                // linking can bind its
                                                // request handler. Without
                                                // this, clicking Terms,
                                                // Privacy or any external
                                                // link does nothing at all --
                                                // the engine issues the
                                                // request and no one answers.
                                                cordial_runtime::linking::arm(|name| lib.symbol(name));
                                                // And voice's permission ask,
                                                // which rides the same bus
                                                // asynchronously. Unanswered,
                                                // Roblox can never request the
                                                // microphone.
                                                cordial_runtime::permissions::arm(|name| lib.symbol(name));
                                                // Play. On Android the Java app
                                                // answers the app shell's
                                                // `Game.launch`; under AGDK the
                                                // engine answers it itself, so
                                                // only the app-bridge bring-up
                                                // subscribes.
                                                if opt.app_bridge {
                                                    cordial_runtime::game_launch::arm(
                                                        |name| lib.symbol(name),
                                                        &apk_path,
                                                        width,
                                                        height,
                                                    );
                                                }
                                                install_webview_presenter();
                                                // The sign-in security check arrives as
                                                // an app-bridge notification, not an
                                                // `openWindow`, and uses the presenter
                                                // just installed.
                                                cordial_runtime::webview::install_app_bridge_sink();

                                                // A dev-only trigger, in the same family as
                                                // `CORDIAL_DEEPLINK_PROBE`: off by default, out of the
                                                // ordinary path, and read exactly once, here, after
                                                // the presenter above is installed and before the
                                                // pump this whole feature depends on starts.
                                                //
                                                // It exists because `openWindow` needs a real click
                                                // in signed-in UI and AGENTS.md's "Two practical
                                                // cautions" rules out faking that click at the
                                                // compositor -- so there was no way to see whether a
                                                // web window survives the engine's Vulkan swapchain
                                                // without driving Cordial's own presenter directly.
                                                // `webview::dev_trigger_open_window` is that: it
                                                // skips the engine and the message bus, but not the
                                                // policy check or the presenter itself, so what opens
                                                // (or is refused) here is exactly what a real click
                                                // would have produced for the same URL.
                                                if let Ok(url) = std::env::var("CORDIAL_WEBVIEW_TEST") {
                                                    tracing::info!(
                                                        target: "webview",
                                                        "CORDIAL_WEBVIEW_TEST set; synthesising an \
                                                         openWindow request for {url}"
                                                    );
                                                    cordial_runtime::webview::dev_trigger_open_window(url);
                                                }
                                                // Same family: the sign-up security check
                                                // through the real app-bridge hook, because
                                                // a sign-in check needs credentials.
                                                if let Ok(kind) = std::env::var("CORDIAL_WEBVIEW_TEST_CAPTCHA") {
                                                    tracing::info!(target: "webview", "CORDIAL_WEBVIEW_TEST_CAPTCHA set; sending OPEN_CAPTCHA_VIEW");
                                                    cordial_runtime::webview::dev_trigger_captcha(&kind);
                                                }

                                                cordial_runtime::android::looper::pump(
                                                    std::time::Duration::from_secs(secs),
                                                    (!opt.app_bridge).then_some(handle),
                                                );
                                                // Ungated, unlike the block below: this
                                                // is the one line somebody debugging a
                                                // mysterious crash needs, and hiding it
                                                // behind a switch they do not know about
                                                // is how it stayed unsaid.
                                                report_disk(&data_root, DiskMoment::AfterExit);
                                                if std::env::var_os("CORDIAL_COUNT_GL").is_some() {
                                                    // What each thread is blocked on. A game thread
                                                    // waiting on a socket, a futex, or nothing at all
                                                    // are three different problems.
                                                    tracing::info!(target: "stats", "threads:");
                                                    if let Ok(dir) = std::fs::read_dir("/proc/self/task") {
                                                        for e in dir.flatten() {
                                                            let p = e.path();
                                                            let name = std::fs::read_to_string(p.join("comm"))
                                                                .unwrap_or_default()
                                                                .trim()
                                                                .to_string();
                                                            let wchan = std::fs::read_to_string(p.join("wchan"))
                                                                .unwrap_or_default()
                                                                .trim()
                                                                .to_string();
                                                            let state = std::fs::read_to_string(p.join("stat"))
                                                                .ok()
                                                                .and_then(|s| {
                                                                    s.rsplit(')')
                                                                        .next()
                                                                        .and_then(|r| r.split_whitespace().next())
                                                                        .map(str::to_string)
                                                                })
                                                                .unwrap_or_default();
                                                            tracing::info!(target: "stats", "{name:<18} state={state:<2} wchan={wchan}");
                                                        }
                                                    }
                                                    tracing::info!(
                                                        target: "stats",
                                                        "looper polls: {}",
                                                        cordial_runtime::android::looper::POLLS
                                                            .load(std::sync::atomic::Ordering::Relaxed)
                                                    );
                                                    tracing::info!(target: "stats", "graphics calls Roblox made:");
                                                    for (name, n) in cordial_runtime::android::glcount::report() {
                                                        tracing::info!(target: "stats", "{name:<24} {n}");
                                                    }

                                                    // The instrument ADR-021
                                                    // is built around: one
                                                    // cold launch plus one
                                                    // game join is the
                                                    // ground-truth list of
                                                    // every asset this build
                                                    // actually reads, which
                                                    // is what both orphan
                                                    // signals are diffed
                                                    // against. Written at the
                                                    // end because the set is
                                                    // only complete then, and
                                                    // never fatal -- a run
                                                    // that produced a client
                                                    // is not a failed run
                                                    // because a log could not
                                                    // be saved.
                                                    let trace = cordial_runtime::android::asset::trace_path();
                                                    match cordial_runtime::android::asset::write_trace(&trace) {
                                                        Ok(n) => tracing::info!(
                                                            target: "stats",
                                                            "{n} distinct assets requested -> {}",
                                                            trace.display()
                                                        ),
                                                        Err(e) => tracing::warn!(
                                                            target: "stats",
                                                            "asset trace not written ({}): {e}",
                                                            trace.display()
                                                        ),
                                                    }
                                                    for line in cordial_runtime::android::asset::shadow_report() {
                                                        tracing::info!(target: "stats", "{line}");
                                                    }
                                                }
                                            }
                                            Err(e) => tracing::error!(target: "startup", "lifecycle failed: {e}"),
                                        }
                                    }
                                }
                            }
                            Err(e) => tracing::error!(target: "startup", "initializeNativeCode failed: {e}"),
                        }
                    }
                }
            }

            if let Some(path) = &opt.dump_classes {
                match linker::jni::dump_classes(path) {
                    Ok(()) => tracing::info!(target: "jni", "Java classes Roblox reached for -> {path}"),
                    Err(e) => tracing::warn!(target: "jni", "class dump failed: {e}"),
                }
            }
        }
    }

    // Whether Roblox's own storage came up, which the engine's `RbxStorage::init
    // [INIT]` line would say if it were not logged before the log file exists.
    // The same `files` directory the tree above was created under.
    cordial_runtime::storage::report(&cordial_runtime::profile::engine_data().join("files"));

    stubs::report();

    // Everything the engine asked for that Cordial could not answer, in one
    // table: JNI classes and methods libjnivm never had, libc stubs, AGDK
    // natives called while unregistered, and framework calls that returned
    // something invented. Printed and written beside the engine's own logs,
    // because the question after a failure is "what did we fail to tell it"
    // and the answer used to be spread across four kinds of line.
    cordial_runtime::unimplemented::report();

    // The last thing any plugin is told, and the one event that has to be
    // waited for. Delivery is asynchronous by design, so a publish followed by
    // `_exit` is a race the exit wins -- the pump thread is still holding the
    // event when the process goes. `flush_core_events` is bounded for the
    // opposite reason: a plugin that stopped reading must not be able to hold
    // up Cordial's exit.
    //
    // Every path that gets a plugin running comes through here: `start_all` is
    // called after the engine has the surface, and every `return` in this
    // function is upstream of that, so there is no exit that skips this except
    // a crash.
    cordial_runtime::plugin_host::publish_core(cordial_plugins::core_events::CLIENT_SHUTDOWN, serde_json::Value::Null);
    // 500 ms for the whole flush rather than 500 ms per plugin, which is what
    // a loop over `Pump::flush` would cost: it takes a fresh deadline each
    // call, and the number of plugins is the user's choice, so the promise
    // above would have been one the code could not keep. Named, because "a
    // plugin" sends whoever reads it to look at all of them.
    for id in cordial_runtime::plugin_host::flush_core_events(std::time::Duration::from_millis(500)) {
        tracing::warn!(target: "plugins", "plugin {id}: still had queued core events when the 500 ms shutdown budget ran out; exiting without it");
    }
    // Said once, at the end, because an event that nobody counts is the silent
    // failure the bounded queue exists to avoid becoming. Which of the two
    // reasons it was comes from the pump rather than from a guess: this line
    // used to say "its queue was full" for every one, including a plugin that
    // had crashed, which points a reader at the queue depth and the plugin's
    // read loop for a plugin that was not slow at all.
    for u in cordial_runtime::plugin_host::undelivered_core_events() {
        let why = if u.plugin_gone { "it had stopped reading" } else { "its queue was full" };
        tracing::warn!(target: "plugins", "plugin {}: {} core event(s) never delivered, {why}", u.id, u.events);
    }

    // Before `_exit`, which runs nothing. gamemoded would notice the process
    // was gone on its own — it reaps clients whose pid has vanished — but that
    // is a poll, so leaving it implicit means the governor stays raised for
    // however long the sweep takes after a session ends.
    cordial_runtime::gamemode::unregister();

    // Leave via _exit rather than returning.
    //
    // Roblox's static initialisers registered atexit handlers and DT_FINI_ARRAY
    // destructors that expect a live Android process — a JavaVM, a working
    // looper, its own stdio. Running them here segfaults during teardown, long
    // after the load this tool exists to verify has already succeeded. Clean
    // shutdown belongs with instance lifecycle in core; until then, reporting a
    // teardown crash as a load failure would be actively misleading.
    //
    // SAFETY: _exit is async-signal-safe and terminates without running any
    // handler. Nothing here owns a resource the kernel will not reclaim.
    //
    // **5 when no window could be opened, because 0 was a lie.** Under gamescope
    // the client printed "no window: ..." and left with status 0, so the
    // launcher reported "the client exited cleanly" for a run that never showed
    // anything -- and a program that starts games from the command line
    // (ADR-058) had no way to tell a game from a failure to start one.
    let status = if WINDOW_FAILED.load(std::sync::atomic::Ordering::Relaxed) { 5 } else { 0 };
    unsafe { libc_exit(status) }
}

/// Set when `open_window` failed. Read once, at exit, for the status above.
static WINDOW_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

extern "C" {
    #[link_name = "_exit"]
    fn libc_exit(status: std::ffi::c_int) -> !;
}
