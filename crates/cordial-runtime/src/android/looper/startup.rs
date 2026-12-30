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

/// Asks the app bridge to start the Lua app again when the engine stops drawing
/// during startup. `freeze_watch` reports a quiet engine from its own thread; only
/// the retry has to run on the pump's.
pub(super) struct StallWatch {
    presents: u64,
    since: std::time::Instant,
    tried: bool,
}

impl StallWatch {
    pub(super) fn new() -> StallWatch {
        StallWatch { presents: 0, since: std::time::Instant::now(), tried: false }
    }

    pub(super) fn check(&mut self) {
        let now = crate::android::glcount::QUEUE_PRESENT.load(Ordering::Relaxed);
        if now != self.presents {
            self.presents = now;
            self.since = std::time::Instant::now();
        }
        // Ask the app bridge to start the Lua app again: a client caught by
        // the startup freeze started it once where a healthy run starts it
        // twice (`docs/analysis/log-startup.md`). A recovery, not a cause,
        // gated so that a client which drew properly cannot reach it.
        // The debug flag is cached because this runs on every iteration.
        static RECOVERY_DEBUG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *RECOVERY_DEBUG.get_or_init(|| std::env::var_os("CORDIAL_RECOVERY_DEBUG").is_some())
            && self.since.elapsed().as_millis() % 5000 < 40
        {
            tracing::info!(
                target: "looper",
                "presents={now} tried={} armed={} stalled={:.1}s",
                self.tried,
                STARTUP_RECOVERY.get().is_some(),
                self.since.elapsed().as_secs_f64()
            );
        }
        if startup_retry_enabled()
            && !self.tried
            && now <= RECOVERY_MAX_PRESENTS
            && self.since.elapsed() >= std::time::Duration::from_secs(6)
        {
            self.tried = true;
            if let Some(retry) = STARTUP_RECOVERY.get() {
                tracing::warn!(
                    target: "looper",
                    "the engine has drawn {now} frames and stopped; \
                     CORDIAL_STARTUP_RETRY is on, so asking the app bridge to start the Lua \
                     app again. Expect this to be the last line: the call does not return."
                );
                // The warning goes before the call: if this never returns,
                // it is the only evidence.
                match retry() {
                    Ok(()) => tracing::info!(target: "looper", "app bridge retried"),
                    Err(e) => tracing::warn!(target: "looper", "app bridge retry failed: {e}"),
                }
            } else {
                tracing::warn!(
                    target: "looper",
                    "the engine stopped during startup and no recovery is armed; \
                     nothing to retry."
                );
            }
        }
    }
}

/// A join Cordial started and the engine never completed is otherwise
/// invisible: presents stay healthy while the screen never changes. It
/// reports "not yet complete", never "failed", which a timeout cannot
/// support.
pub(super) struct JoinWatch {
    wanted: bool,
    started: std::time::Instant,
    reported: bool,
}

impl JoinWatch {
    pub(super) fn new() -> JoinWatch {
        JoinWatch {
            wanted: JOIN_REQUESTED.load(Ordering::Relaxed),
            started: std::time::Instant::now(),
            reported: false,
        }
    }

    pub(super) fn check(&mut self) {
        if self.wanted
            && !self.reported
            && cordial_linker_sys::game_activity::games_loaded() == 0
            && self.started.elapsed() >= join_timeout()
        {
            self.reported = true;
            tracing::warn!(
                target: "looper",
                "a join was requested {:.0}s ago and the engine has not reported a \
                 loaded place. It may still be connecting -- this is a timeout, not a failure. \
                 If the window is showing the app shell rather than a place, the join did not \
                 take. Set CORDIAL_JOIN_TIMEOUT to change how long this waits.",
                self.started.elapsed().as_secs_f64(),
            );
        }
    }
}
