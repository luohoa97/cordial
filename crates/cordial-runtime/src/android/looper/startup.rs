//! What the pump watches while a client starts: an engine that stops drawing, and
//! a join that does not finish.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// Set when Cordial itself asked for a join (`--join-url`, the shell's Play
/// button), so the join watchdog has something to wait for. A join started
/// inside the app shell is invisible here.
pub static JOIN_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Record that a join was asked for. Called once, before the pump starts.
pub fn note_join_requested() {
    JOIN_REQUESTED.store(true, Ordering::Relaxed);
}

/// How long a Cordial-initiated join may take before it is reported. A server
/// has to be allocated and the place downloaded, so it is generous: a watchdog
/// that cries early gets ignored. `CORDIAL_JOIN_TIMEOUT` overrides it, in
/// seconds.
pub(super) fn join_timeout() -> std::time::Duration {
    static SECS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    std::time::Duration::from_secs(*SECS.get_or_init(|| {
        std::env::var("CORDIAL_JOIN_TIMEOUT").ok().and_then(|v| v.parse().ok()).filter(|v| *v > 0).unwrap_or(60)
    }))
}

/// What to try when the engine stops presenting during startup, installed by
/// whoever holds the library handle. See [`RECOVERY_MAX_PRESENTS`].
pub static STARTUP_RECOVERY: OnceLock<Box<dyn Fn() -> Result<(), String> + Send + Sync>> = OnceLock::new();

/// `CORDIAL_STARTUP_RETRY=1` re-drives the app bridge when the engine stops
/// during startup. Off, and it must stay off: on a frozen client
/// `nativeAppBridgeStartLuaAppDM` never returns, so the pump thread hangs too,
/// which is worse than the freeze (`docs/analysis/log-startup.md`).
pub(super) fn startup_retry_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| matches!(std::env::var("CORDIAL_STARTUP_RETRY").as_deref(), Ok("1") | Ok("on")))
}

/// The most frames a client may have drawn and still count as stuck in startup.
/// A frozen one presents 0 to 5 and a started one passes 300 within seconds. The
/// margin matters because a minimised window also stops presenting, and
/// re-driving the app bridge under a healthy client would be far worse.
pub(super) const RECOVERY_MAX_PRESENTS: u64 = 60;
