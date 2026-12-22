//! The end of a launch: what is reported, what is told to plugins, and the exit.

use cordial_linker_sys as linker;
use cordial_runtime::stubs;

use crate::args::Options;

/// Set when `open_window` failed. Read once, at exit, for the status above.
static WINDOW_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A launch that got no window goes on to its end and exits 5.
pub(crate) fn note_no_window() {
    WINDOW_FAILED.store(true, std::sync::atomic::Ordering::Relaxed);
}

extern "C" {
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
