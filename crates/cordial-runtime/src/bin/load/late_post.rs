//! The late `nativePostClientSettingsLoadedInitialization3` call.

use std::time::Duration;

use cordial_linker_sys as linker;

use crate::args::Options;

const POST: &str = "Java_com_roblox_engine_jni_NativeGLInterface_nativePostClientSettingsLoadedInitialization3";
const RETRY: &str = "Java_com_roblox_client_startup_MainGameActivity_nativeRetryInit";

/// Make the post-settings call, now that the engine has its surface.
pub(crate) fn make(opt: &Options, lib: linker::Library, signed_in_at_start: bool) {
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
    let late_post = std::env::var("CORDIAL_LATE_POST_MS").ok().map_or(Some(250), |v| {
        if v == "off" {
            None
        } else {
            v.parse::<u64>().ok()
        }
    });
    let Some(ms) = late_post else { return };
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
    if post_async() || post_gate {
        post_from_own_thread(opt, lib, ms, post_gate, signed_in_at_start);
    } else {
        post_from_this_thread(opt, lib, ms);
    }
}

/// The default: wait and post from a thread of its own, so the pump starts at once.
fn post_from_own_thread(opt: &Options, lib: linker::Library, ms: u64, post_gate: bool, signed_in_at_start: bool) {
    let post_f = lib.symbol(POST).map(|p| p as usize);
    let retry_f = lib.symbol(RETRY).map(|p| p as usize);
    let extra = post_after_home_ms();
    let retry_on = late_retry_wanted();
    tracing::debug!(
        target: "startup",
        "late post: on its own thread, after {ms} ms{}{}",
        extra.map_or(String::new(), |e| format!(" and Home + {e} ms")),
        if post_gate { ", then the engine's first render step" } else { "" }
    );
    let wait_for_home = cordial_runtime::post_gate::waits_for_home(signed_in_at_start, opt.join_url.is_some());
    let logs_dir = cordial_runtime::profile::engine_data().join("files/appData/logs");
    let _ = std::thread::Builder::new().name("cordial-late-post".into()).spawn(move || {
        std::thread::sleep(Duration::from_millis(ms));
        if let Some(extra) = extra {
            hold_until_home(extra, Duration::from_micros(500));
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
        post(post_f, &format!("after {ms} ms, own thread"));
        if retry_on {
            retry(retry_f);
        }
    });
}

/// `CORDIAL_POST_GATE=0`: wait and post here, holding the pump back meanwhile.
fn post_from_this_thread(opt: &Options, lib: linker::Library, ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
    if let Some(extra) = post_after_home_ms() {
        hold_until_home(extra, Duration::from_millis(2));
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
            let doc = cordial_runtime::client_settings::load(opt.client_settings.as_deref()).unwrap_or_default();
            // SAFETY: `sf` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            match unsafe { linker::game_activity::init_client_settings(sf, &doc, "", "") } {
                Ok(code) => tracing::info!(target: "flags", "late settings ({} bytes) -> {code}", doc.len()),
                Err(e) => tracing::warn!(target: "flags", "late settings failed: {e}"),
            }
        }
    }
    post(lib.symbol(POST).map(|p| p as usize), &format!("after {ms} ms"));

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
    if late_retry_wanted() {
        retry(lib.symbol(RETRY).map(|p| p as usize));
    }
}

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
fn post_after_home_ms() -> Option<u64> {
    std::env::var("CORDIAL_POST_AFTER_HOME_MS").ok().and_then(|v| v.parse::<u64>().ok())
}

/// `CORDIAL_LATE_RETRY=off` leaves the retry after the post out.
fn late_retry_wanted() -> bool {
    std::env::var("CORDIAL_LATE_RETRY").map_or(true, |v| v != "off")
}

/// Hold this thread until the engine has announced Home, then `extra` ms more.
fn hold_until_home(extra: u64, poll: Duration) {
    // Only when the engine is going to wait for this call: with a valid flag cache
    // (`onFlagsLoaded`) it started its Lua app at `onStart` and ignores the post, and
    // holding Cordial's thread then stalls it instead (measured, docs/analysis/log-startup.md).
    if linker::game_activity::flags_failed() == 0 {
        tracing::debug!(target: "startup", "post not held: the engine loaded its flags itself");
    } else {
        let t0 = std::time::Instant::now();
        while linker::game_activity::home_ready() == 0 && t0.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(poll);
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

fn post(native: Option<usize>, when: &str) {
    match native {
        None => tracing::warn!(target: "startup", "late post: not exported"),
        // SAFETY: a native resolved by symbol lookup against the loaded libroblox.so, never unloaded.
        Some(f) => match unsafe { linker::game_activity::post_client_settings_loaded(f as *mut std::ffi::c_void) } {
            Ok(()) => {
                tracing::debug!(target: "startup", "late post: postClientSettingsLoadedInitialization3 ok ({when})")
            }
            Err(e) => tracing::warn!(target: "startup", "late post failed: {e}"),
        },
    }
}

fn retry(native: Option<usize>) {
    match native {
        None => tracing::warn!(target: "startup", "late retry: not exported"),
        // SAFETY: as above.
        Some(f) => match unsafe { linker::game_activity::appbridge_call_bare(f as *mut std::ffi::c_void) } {
            Ok(()) => tracing::debug!(target: "startup", "late retry: nativeRetryInit ok"),
            Err(e) => tracing::warn!(target: "startup", "late retry failed: {e}"),
        },
    }
}

/// `CORDIAL_POST_ASYNC`: make the late post from a thread of its own (#92).
/// Read as a switch, not as "set at all", so `CORDIAL_POST_ASYNC=0` means off.
fn post_async() -> bool {
    switch_on(std::env::var("CORDIAL_POST_ASYNC").ok().as_deref())
}

fn switch_on(value: Option<&str>) -> bool {
    !matches!(value.map(str::trim), None | Some("") | Some("0") | Some("off") | Some("false") | Some("no"))
}

#[cfg(test)]
mod tests {
    #[test]
    fn zero_and_off_mean_off() {
        for v in [None, Some(""), Some("0"), Some("off"), Some("false"), Some("no")] {
            assert!(!super::switch_on(v), "{v:?} must be off");
        }
        for v in [Some("1"), Some("on"), Some("yes")] {
            assert!(super::switch_on(v), "{v:?} must be on");
        }
    }
}
