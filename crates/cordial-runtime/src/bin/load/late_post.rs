//! The late `nativePostClientSettingsLoadedInitialization3` call.

use std::time::Duration;

use cordial_linker_sys as linker;

use crate::args::Options;

const POST: &str = "Java_com_roblox_engine_jni_NativeGLInterface_nativePostClientSettingsLoadedInitialization3";
const RETRY: &str = "Java_com_roblox_client_startup_MainGameActivity_nativeRetryInit";

/// Make the post-settings call, now that the engine has its surface.
pub(crate) fn make(opt: &Options, lib: linker::Library, signed_in_at_start: bool) {
    // Delay after the surface was handed over; `CORDIAL_LATE_POST_MS=off` is the
    // control. At 0 the engine crashes; 250 is not tuned, and the gate below is
    // what orders the call.
    let ms = match std::env::var("CORDIAL_LATE_POST_MS") {
        Ok(v) if v == "off" => return,
        Ok(v) => v.parse().unwrap_or_else(|_| {
            tracing::warn!(target: "startup", "CORDIAL_LATE_POST_MS={v} is neither a number nor off; using 250");
            250
        }),
        Err(_) => 250,
    };
    // Holds the post until the engine's first render step, or its home page, when
    // the engine is waiting for it: before that it freezes the client (ADR-065,
    // ADR-076). It needs the thread below, so it implies it.
    let post_gate = match std::env::var("CORDIAL_POST_GATE") {
        Ok(v) => switch_on(Some(&v)),
        Err(_) => cordial_runtime::post_gate::DEFAULT_ON,
    };
    // Sleeping on this thread keeps the pump, and so the window, from running: 330 ms
    // or more of it has stalled the client for good (docs/analysis/log-startup.md).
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
    let started = std::thread::Builder::new().name("cordial-late-post".into()).spawn(move || {
        std::thread::sleep(Duration::from_millis(ms));
        if let Some(extra) = extra {
            hold_until_home(extra, Duration::from_micros(500));
        }
        // The engine waits for this call only when its flag load failed. With a valid
        // cache it ignores it, so there is nothing to order it against.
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
    if let Err(e) = started {
        tracing::warn!(target: "startup", "late post: not sent, no thread for it ({e})");
    }
}

/// With `CORDIAL_POST_GATE=0`: wait and post here, holding the pump back meanwhile.
fn post_from_this_thread(opt: &Options, lib: linker::Library, ms: u64) {
    std::thread::sleep(Duration::from_millis(ms));
    if let Some(extra) = post_after_home_ms() {
        hold_until_home(extra, Duration::from_millis(2));
    }
    // EXPERIMENTAL: `CORDIAL_LATE_SETTINGS_TOO=1` delivers the settings again right
    // before the post. It changed nothing (docs/analysis/startup-order.md).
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

    // Again, because `nativeRetryInit` was first called before any of this had run.
    if late_retry_wanted() {
        retry(lib.symbol(RETRY).map(|p| p as usize));
    }
}

/// EXPERIMENTAL, `CORDIAL_POST_AFTER_HOME_MS=<n>`: hold the post until the engine has
/// announced Home, then `<n>` ms more. Off by default; the gate replaced it (ADR-065).
fn post_after_home_ms() -> Option<u64> {
    std::env::var("CORDIAL_POST_AFTER_HOME_MS").ok().and_then(|v| v.parse::<u64>().ok())
}

/// `CORDIAL_LATE_RETRY=off` leaves the retry after the post out.
fn late_retry_wanted() -> bool {
    std::env::var("CORDIAL_LATE_RETRY").map_or(true, |v| v != "off")
}

/// Hold this thread until the engine has announced Home, then `extra` ms more.
fn hold_until_home(extra: u64, poll: Duration) {
    // With a valid flag cache the engine started its Lua app at `onStart` and ignores
    // the post; on the pump's thread, waiting for Home then stalls it.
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
        std::thread::sleep(Duration::from_millis(extra));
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
