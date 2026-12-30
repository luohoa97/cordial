//! Ending a run: leaving the game, the Android lifecycle's last calls and the
//! limit on how long they may take.

use std::ffi::{c_int, c_void};
use std::sync::OnceLock;

use super::api::looper_poll_once;
use crate::android::trace;
use cordial_host_core::{TEARDOWN_TIMEOUT_EXIT, TEARDOWN_TIMEOUT_MARKER};

/// `nativeAppBridgeV2LeaveGame`, once [`arm_leave_on_close`] has found it.
static LEAVE_ON_CLOSE: OnceLock<usize> = OnceLock::new();

/// Have [`teardown`] leave a game before it closes. Called once the app bridge
/// is up, and not in VR, which has no teardown. `CORDIAL_NO_LEAVE_ON_CLOSE=1`
/// is the control.
pub fn arm_leave_on_close(symbol: impl Fn(&str) -> Option<*mut c_void>) {
    if std::env::var_os("CORDIAL_NO_LEAVE_ON_CLOSE").is_some() {
        return;
    }
    match symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2LeaveGame") {
        Some(native) => {
            let _ = LEAVE_ON_CLOSE.set(native as usize);
        }
        None => tracing::warn!(
            target: "looper",
            "nativeAppBridgeV2LeaveGame is not exported; settings changed in a game are lost on close"
        ),
    }
}

/// Roblox saves its in-game settings when a game is left and not at shutdown,
/// so leave first. The file is written by the time the call returns, so nothing
/// is waited for. The app is not restarted, as the process is closing.
fn leave_before_closing() {
    let Some(&native) = LEAVE_ON_CLOSE.get() else { return };
    let started = std::time::Instant::now();
    let left = leave_if_in_game(cordial_linker_sys::game_activity::in_experience(), || {
        // SAFETY: a `()V` static native of `NativeGLInterface`, resolved under
        // its own name against the loaded engine, which is never unloaded.
        unsafe { cordial_linker_sys::game_activity::appbridge_leave_game(native as *mut c_void) }
    });
    match left {
        Ok(false) => {}
        Ok(true) => {
            tracing::info!(target: "looper", "left the game before closing, in {} ms", started.elapsed().as_millis())
        }
        Err(e) => tracing::warn!(target: "looper", "leaving the game before closing failed: {e}"),
    }
}

/// Call `leave` only in a game, and say whether it was.
pub(super) fn leave_if_in_game(in_game: bool, leave: impl FnOnce() -> Result<(), String>) -> Result<bool, String> {
    if in_game {
        leave()?;
    }
    Ok(in_game)
}

/// `teardown`'s by-name lifecycle calls, a constant so a test can check the
/// order. `onWindowFocusChangedNative` takes a `bool`, so it is called apart.
pub(super) const TEARDOWN_LIFECYCLE_SEQUENCE: [&str; 4] =
    ["onPauseNative", "onSurfaceDestroyedNative", "onStopNative", "terminateNativeCode"];

/// Leave a game, then Android's shutdown order: focus lost, pause, surface
/// destroyed, stop, `terminateNativeCode`, back to back as
/// `cordial_game_activity_start` does bring-up. `terminateNativeCode` is not
/// exported: AGDK registers it dynamically, so it is looked up by name like the
/// others (`game_activity.cpp`).
pub(super) fn teardown(handle: i64) {
    use cordial_linker_sys::game_activity;

    fn step(name: &str, result: Result<Option<()>, String>) {
        match result {
            Ok(Some(())) => trace(format_args!("{name}")),
            // A native that never resolved is logged even with tracing off: "the
            // engine did not flush" and "Cordial never asked" differ.
            Ok(None) => tracing::warn!(target: "looper", "{name}: not registered"),
            Err(e) => tracing::warn!(target: "looper", "{name} failed: {e}"),
        }
    }

    // The engine's own teardown can wait for ever (issue #52), so a separate
    // thread bounds it. Cutting it short loses nothing: cookies were just
    // written, and the kernel releases the profile lock. It exits with
    // `TEARDOWN_TIMEOUT_EXIT` so a cut-off client can be told from one that
    // shut down.
    let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let finished = finished.clone();
        let limit = teardown_limit();
        let watchdog = std::thread::Builder::new().name("teardown-watchdog".into()).spawn(move || {
            watch_teardown(&finished, limit, || {
                tracing::error!(
                    target: "looper",
                    "the engine's {TEARDOWN_TIMEOUT_MARKER} after {}s; \
                     exiting without it, with status {TEARDOWN_TIMEOUT_EXIT} (issue #52). \
                     Cookies were saved before it started.",
                    limit.as_secs()
                );
                unsafe extern "C" {
                    fn _exit(status: c_int) -> !;
                }
                // SAFETY: `_exit` runs no handlers and touches no memory;
                // the stuck thread holds nothing the kernel will not
                // reclaim.
                unsafe { _exit(TEARDOWN_TIMEOUT_EXIT) }
            });
        });
        // A failed spawn removes the bound, so it has to be loud: a client once
        // stayed frozen here with no watchdog thread
        // (`docs/analysis/nvidia-support.md`).
        if let Err(e) = watchdog {
            tracing::warn!(
                target: "looper",
                "teardown-watchdog could not start ({e}); the engine's shutdown \
                 sequence is unbounded in this process and a stuck one will need killing"
            );
        }
    }

    // Inside the watchdog, and before the engine is paused.
    leave_before_closing();

    step("onWindowFocusChangedNative(false)", game_activity::window_focus(handle, false));
    for name in TEARDOWN_LIFECYCLE_SEQUENCE {
        step(name, game_activity::lifecycle(handle, name));
    }
    finished.store(true, std::sync::atomic::Ordering::Release);

    // Grace period: some of the flag-cache and telemetry writes are probably
    // posted to other threads (INFERRED), so keep pumping briefly, but bounded.
    let grace = std::time::Instant::now() + std::time::Duration::from_millis(500);
    while std::time::Instant::now() < grace {
        looper_poll_once(50, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
    }
}

/// How long the engine's shutdown gets before [`teardown`]'s watchdog ends the
/// process. A healthy one takes well under a second.
/// `CORDIAL_TEARDOWN_TIMEOUT_S` changes it.
fn teardown_limit() -> std::time::Duration {
    let secs = std::env::var("CORDIAL_TEARDOWN_TIMEOUT_S")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&s| s > 0)
        .unwrap_or(10);
    std::time::Duration::from_secs(secs)
}

/// Call `on_expiry` if `finished` has not been set within `limit`, and return
/// without calling it if it is set first. Split out of [`teardown`] so the
/// stand-down and the expiry can both be tested without a stuck engine.
pub(super) fn watch_teardown(
    finished: &std::sync::atomic::AtomicBool,
    limit: std::time::Duration,
    on_expiry: impl FnOnce(),
) {
    let deadline = std::time::Instant::now() + limit;
    while std::time::Instant::now() < deadline {
        if finished.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if finished.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    on_expiry();
}
