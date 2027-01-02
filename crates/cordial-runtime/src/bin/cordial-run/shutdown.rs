//! The end of a launch: what is reported, what is told to plugins, and the exit.

use cordial_native as linker;
use cordial_runtime::stubs;

use crate::args::Options;

/// What [`shut_down`] exits with.
static STATUS: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);

/// A launch that got no window goes on to its end and exits 5 (ADR-058), unless the
/// user closed the window while it opened. That is a close like any other.
pub(crate) fn note_no_window(why: &str) {
    if cordial_runtime::android::window_closed() {
        tracing::info!(target: "window", "the window was closed while it opened; stopping");
        return;
    }
    tracing::error!(target: "window", "no window: {why}");
    STATUS.store(5, std::sync::atomic::Ordering::Relaxed);
}

/// The engine could not be started: exit 1, or the launcher takes it for a window
/// somebody closed.
pub(crate) fn note_not_started() {
    STATUS.store(1, std::sync::atomic::Ordering::Relaxed);
}

unsafe extern "C" {
    #[link_name = "_exit"]
    fn libc_exit(status: std::ffi::c_int) -> !;
}

/// `--dump-classes`: write down the Java surface Roblox asked for.
pub(crate) fn dump_classes(opt: &Options) {
    if let Some(path) = &opt.dump_classes {
        match linker::jni::dump_classes(path) {
            Ok(()) => tracing::info!(target: "jni", "Java classes Roblox reached for -> {path}"),
            Err(e) => tracing::warn!(target: "jni", "class dump failed: {e}"),
        }
    }
}

/// Report, tell the plugins, and leave without running the engine's destructors.
pub(crate) fn shut_down() -> ! {
    // Whether Roblox's own storage came up. The engine logs `RbxStorage::init` before
    // its log file exists.
    cordial_runtime::storage::report(&cordial_runtime::profile::engine_data().join("files"));

    stubs::report();

    // Everything the engine asked for that Cordial could not answer, in one table: the
    // question after a failure is what it was not told.
    cordial_runtime::unimplemented::report();

    // The last thing a plugin is told, and it has to be waited for: delivery is
    // asynchronous, so `_exit` would win the race. Every launch that started a plugin
    // comes through here, short of a crash.
    cordial_runtime::plugin_host::publish_core(cordial_plugins::core_events::CLIENT_SHUTDOWN, serde_json::Value::Null);
    // 500 ms for all plugins together. `Pump::flush` in a loop would take a fresh deadline
    // for each, and how many there are is the user's choice.
    for id in cordial_runtime::plugin_host::flush_core_events(std::time::Duration::from_millis(500)) {
        tracing::warn!(target: "plugins", "plugin {id}: still had queued core events when the 500 ms shutdown budget ran out; exiting without it");
    }
    // Counted here so that a dropped event is not silent. The pump says which of the two
    // reasons it was.
    for u in cordial_runtime::plugin_host::undelivered_core_events() {
        let why = if u.plugin_gone { "it had stopped reading" } else { "its queue was full" };
        tracing::warn!(target: "plugins", "plugin {}: {} core event(s) never delivered, {why}", u.id, u.events);
    }

    // gamemoded would notice that the process is gone, but it polls, and the governor
    // would stay raised until it did.
    cordial_runtime::gamemode::unregister();

    // `_exit`: Roblox's atexit handlers expect a live Android process and crash,
    // reporting a clean run as a failure.
    //
    // SAFETY: _exit is async-signal-safe and runs no handler. Nothing here owns a resource
    // the kernel will not reclaim.
    unsafe { libc_exit(STATUS.load(std::sync::atomic::Ordering::Relaxed)) }
}
