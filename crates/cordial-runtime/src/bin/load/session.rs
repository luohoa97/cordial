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
    // The sign-in security check arrives as an app-bridge notification and not as an
    // `openWindow`, and uses the presenter just installed.
    cordial_runtime::webview::install_app_bridge_sink();
    run_test_triggers();

    // Android's UI thread runs the message loop, and AGDK put its pipes on this
    // thread's looper. The same loop delivers the host's input through the handle.
    cordial_runtime::android::looper::pump(
        std::time::Duration::from_secs(secs),
        (!opt.app_bridge).then_some(up.handle),
    );

    // Not behind a switch: this is the line somebody with an unexplained crash
    // needs.
    report_disk(std::path::Path::new(&up.dirs.files), DiskMoment::AfterExit);
    if std::env::var_os("CORDIAL_COUNT_GL").is_some() {
        report_statistics();
    }
}

/// Give the engine somewhere to send `setState`, `setSoftKeyboardActive` and
/// `restartInput`. On Android Java does this from `onCreateInputConnection`, which needs
/// a view system Cordial does not have. `Ok(None)` is a native not registered yet.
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
    // Started this late so that they see a client that is already up, and one that
    // misbehaves cannot interfere with bring-up.
    let n = cordial_runtime::plugin_host::start_all();
    if n > 0 {
        tracing::info!(target: "plugins", "{n} plugin(s) running");
    }

    // Notices plugins installed, removed, changed or granted something while the
    // client runs (ADR-038). After `start_all`, so its first look at what is running
    // matches what that started.
    cordial_runtime::plugin_host::start_reconciler();

    // The core events (ADR-026). Published here because a publish before `start_all`
    // reaches nobody. The profile's name and not its path: a plugin has no business
    // knowing where the home directory is (ADR-007).
    cordial_runtime::plugin_host::publish_core(
        cordial_plugins::core_events::CLIENT_LAUNCH,
        serde_json::json!({
            "profile": cordial_runtime::profile::active()
                .file_name()
                .map(|n| n.to_string_lossy().into_owned()),
        }),
    );

    // Passed in rather than read again: the scan walks the whole library, on this
    // thread, while the engine waits for its first pump. When it could not be read,
    // nothing is published.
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

/// Subscribe to what the engine publishes on its message bus. After the app bridge has
/// started, because that makes the bus, and before the pump.
fn arm_message_bus(up: &Bringup, apk_path: &str) {
    let lib = up.lib;
    cordial_runtime::webview::arm(|name| lib.symbol(name));
    // A live Join click arrives later and publishes through this library.
    cordial_runtime::deeplink::arm_live(lib);
    // Without this, Terms, Privacy and every external link do nothing: the engine asks
    // and nobody answers.
    cordial_runtime::linking::arm(|name| lib.symbol(name));
    // Unanswered, Roblox can never ask for the microphone.
    cordial_runtime::permissions::arm(|name| lib.symbol(name));
    // Unanswered, a sign-in challenge is INFERRED to wait out the engine's timeout.
    cordial_runtime::device_integrity::arm(|name| lib.symbol(name));
    // Play. On Android the Java app answers the app shell's `Game.launch`; under AGDK the
    // engine answers it itself.
    if up.opt.app_bridge {
        cordial_runtime::game_launch::arm(|name| lib.symbol(name), apk_path, up.width, up.height);
    } else {
        cordial_runtime::android::looper::arm_leave_on_close(|name| lib.symbol(name));
    }
}

/// `CORDIAL_WEBVIEW_TEST` and `CORDIAL_WEBVIEW_TEST_CAPTCHA`.
fn run_test_triggers() {
    // Opens a web window without a click in signed-in UI. It skips the engine and the
    // message bus, and neither the policy check nor the presenter, so what opens or is
    // refused is what a real click would get.
    if let Ok(url) = std::env::var("CORDIAL_WEBVIEW_TEST") {
        tracing::info!(
            target: "webview",
            "CORDIAL_WEBVIEW_TEST set; synthesising an \
             openWindow request for {url}"
        );
        cordial_runtime::webview::dev_trigger_open_window(url);
    }
    // The sign-up security check through the real app-bridge hook, because a sign-in
    // check needs credentials.
    if let Ok(kind) = std::env::var("CORDIAL_WEBVIEW_TEST_CAPTCHA") {
        tracing::info!(target: "webview", "CORDIAL_WEBVIEW_TEST_CAPTCHA set; sending OPEN_CAPTCHA_VIEW");
        cordial_runtime::webview::dev_trigger_captcha(&kind);
    }
}

/// `CORDIAL_COUNT_GL`: threads, graphics calls and assets, and looper polls if
/// `CORDIAL_INSTR` counted them.
fn report_statistics() {
    // What each thread is blocked on: a socket, a futex and nothing at all are three
    // different problems.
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
    if let Some(polls) = cordial_runtime::android::looper::polls_counted() {
        tracing::info!(target: "stats", "looper polls: {polls}");
    }
    tracing::info!(target: "stats", "graphics calls Roblox made:");
    for (name, n) in cordial_runtime::android::glcount::report() {
        tracing::info!(target: "stats", "{name:<24} {n}");
    }

    // Every asset this build read, which is what both orphan signals of ADR-021 are
    // diffed against. Written at the end, when the set is complete, and never fatal.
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
    if let Ok(apk) = cordial_runtime::android::asset::apk_asset_names() {
        for orphan in cordial_runtime::android::asset::unrequested(&apk) {
            tracing::info!(
                target: "stats",
                "{}: {} was not asked for this run (not a fault: its screen may never have been opened)",
                orphan.source.describe(),
                orphan.name
            );
        }
    }
}
