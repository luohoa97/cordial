//! A running client: plugins, the message bus and the pump, until it stops.

use cordial_linker_sys as linker;

use crate::activity::Bringup;
use crate::disk::{report_disk, DiskMoment};
use crate::web_window::install_webview_presenter;

/// Run the client on this thread until the window closes or the time is up.
pub(crate) fn run(up: &Bringup, apk_path: &str, engine_version: &str) {
    let opt = up.opt;
    register_input_connection(up);
    let secs = opt.run_seconds;
    if secs == 0 {
        tracing::debug!(
            target: "startup",
            "pumping the looper until the window is closed (no --run timer)"
        );
    } else {
        tracing::debug!(target: "startup", "pumping the looper for {secs}s");
    }

    start_plugins(engine_version);
    arm_message_bus(up, apk_path);
    install_webview_presenter();
    // The sign-in security check arrives as
    // an app-bridge notification, not an
    // `openWindow`, and uses the presenter
    // just installed.
    cordial_runtime::webview::install_app_bridge_sink();
    run_test_triggers();

    // Android's UI thread runs the
    // message loop; AGDK put its
    // pipes on this thread's looper.
    // The same loop also drains
    // host mouse/keyboard input and
    // delivers it through this
    // handle's onTouchEventNative /
    // onKeyDownNative/UpNative.
    cordial_runtime::android::looper::pump(
        std::time::Duration::from_secs(secs),
        (!opt.app_bridge).then_some(up.handle),
    );

    // Ungated, unlike the block below: this
    // is the one line somebody debugging a
    // mysterious crash needs, and hiding it
    // behind a switch they do not know about
    // is how it stayed unsaid.
    report_disk(std::path::Path::new(&up.dirs.files), DiskMoment::AfterExit);
    if std::env::var_os("CORDIAL_COUNT_GL").is_some() {
        report_statistics();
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
fn register_input_connection(up: &Bringup) {
    if up.opt.app_bridge {
        return;
    }
    match linker::game_activity::set_input_connection(up.handle) {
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

/// Start the plugins, and tell them what has already happened.
fn start_plugins(engine_version: &str) {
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
    if engine_version.is_empty() {
        tracing::warn!(
            target: "plugins",
            "plugins: engine version not readable, so cordial/engine.version is not published"
        );
    } else {
        cordial_runtime::plugin_host::publish_core(
            cordial_plugins::core_events::ENGINE_VERSION,
            serde_json::json!({ "version": engine_version }),
        );
    }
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
fn arm_message_bus(up: &Bringup, apk_path: &str) {
    let lib = up.lib;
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
    if up.opt.app_bridge {
        cordial_runtime::game_launch::arm(|name| lib.symbol(name), apk_path, up.width, up.height);
    }
}

/// `CORDIAL_WEBVIEW_TEST` and `CORDIAL_WEBVIEW_TEST_CAPTCHA`.
fn run_test_triggers() {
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
}

/// `CORDIAL_COUNT_GL`: threads, looper polls, graphics calls and assets.
fn report_statistics() {
    // What each thread is blocked on. A game thread
    // waiting on a socket, a futex, or nothing at all
    // are three different problems.
    tracing::info!(target: "stats", "threads:");
    if let Ok(dir) = std::fs::read_dir("/proc/self/task") {
        for e in dir.flatten() {
            let p = e.path();
            let name = std::fs::read_to_string(p.join("comm")).unwrap_or_default().trim().to_string();
            let wchan = std::fs::read_to_string(p.join("wchan")).unwrap_or_default().trim().to_string();
            let state = std::fs::read_to_string(p.join("stat"))
                .ok()
                .and_then(|s| s.rsplit(')').next().and_then(|r| r.split_whitespace().next()).map(str::to_string))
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
