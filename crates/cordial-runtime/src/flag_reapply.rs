//! Keeping the profile's flag overrides in force after the engine's own settings
//! refresh
//! ([ADR-051](../../../docs/adr/ADR-051-overrides-are-reapplied-after-the-engines-refresh.md)).
//!
//! The engine's `DynamicFastVariableReloader` puts every `DF*` key in Roblox's
//! document back, so a user's override holds only until the next refresh. The
//! cure is to call `nativeInitClientSettings` again with the overrides merged in,
//! which the engine accepts (ADR-001: nothing new reaches into the process).
//!
//! The re-apply follows this line at once, since any delay costs frame hitches:
//!
//! ```text
//! 120.525764 [FLog::DynamicFastVariableReloader] DynamicFastVariableReloader finished flag fetch. Tombstone status: invalid
//! ```
//!
//! A worker thread does the work: building the document (about 1.3 MB of JSON)
//! does not belong on the pump. **The early apply is confirmed once**, [`MIN_GAP`]
//! later, in case the engine's own bookkeeping overwrites it.
//!
//! **Nothing is sent until the engine has copied the launch document for its flag
//! cache** ([`COPY_TIMEOUT`]). A second document during that copy frees the one being
//! read (`INFERRED` from one crash, ADR-051).
//!
//! If the refresh line is never seen, a timer re-applies every [`FALLBACK_AFTER`]; one
//! refresh line switches it off for good. A change to `flags.json` is a trigger
//! of its own ([`watch`]). With nothing to keep, nothing happens.

use std::collections::BTreeMap;
use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use crate::flags::{Resolved, Source};

/// The shortest gap between two re-applies, whatever asks. Bounds the log to a
/// line every couple of seconds at worst and the engine to one document per gap
/// if somebody drags a live setting across a combo row.
pub const MIN_GAP: Duration = Duration::from_secs(2);

/// How long a client that has never seen the refresh line goes between
/// re-applies. The refresh has been measured at 120.1 to 121.5 s apart across
/// logs, so 150 s is past it with room to spare.
pub const FALLBACK_AFTER: Duration = Duration::from_secs(150);

/// How long to wait for the engine's flag cache line before sending anyway, for a
/// build that words it differently. The copy came 1.0 to 7.6 s into 14 launches.
pub const COPY_TIMEOUT: Duration = Duration::from_secs(30);

/// Whether the resolved flags include a Roblox flag some layer above the built-in
/// default asked for.
///
/// Every family counts, though only `DF*` is measured to be reverted: listing
/// what the reloader touches would have to be right on every build.
pub fn needs_reapply(resolved: &BTreeMap<String, Resolved>) -> bool {
    resolved.iter().any(|(key, r)| crate::client_settings::is_roblox_flag(key) && r.source != Source::Builtin)
}

/// Why a re-apply is happening, for the log line and the tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The engine's own log said its settings refresh finished.
    Refresh,
    /// The one confirmation a [`Reason::Refresh`] apply schedules, [`MIN_GAP`]
    /// after it, in case the engine's bookkeeping overwrote the early apply.
    Confirm,
    /// A live setting changed what is wanted, so the engine is told now.
    Requested,
    /// No refresh line has ever been seen and the interval ran out.
    Fallback,
}

impl Reason {
    fn describe(self) -> &'static str {
        match self {
            Reason::Refresh => "engine settings refresh seen",
            Reason::Confirm => "refresh apply confirmed",
            Reason::Requested => "live change",
            Reason::Fallback => "no refresh line seen, timer",
        }
    }
}

/// When to re-apply, as a pure state machine so the timing is testable without
/// a clock or an engine. The caller supplies `now`.
#[derive(Debug, Clone)]
pub struct Trigger {
    min_gap: Duration,
    fallback: Duration,
    started: Instant,
    refresh_pending: Option<Instant>,
    requested: bool,
    confirm_pending: bool,
    refreshes_seen: u64,
    last_applied: Option<Instant>,
    /// Nothing is due before this, while the engine may be copying the launch document.
    held_until: Option<Instant>,
}

impl Trigger {
    pub fn new(now: Instant) -> Self {
        Self::with_timing(now, MIN_GAP, FALLBACK_AFTER)
    }

    pub fn with_timing(now: Instant, min_gap: Duration, fallback: Duration) -> Self {
        Trigger {
            min_gap,
            fallback,
            started: now,
            refresh_pending: None,
            requested: false,
            confirm_pending: false,
            refreshes_seen: 0,
            last_applied: None,
            held_until: None,
        }
    }

    /// The launch document was just delivered, and the engine has yet to copy it.
    pub fn hold(&mut self, until: Instant) {
        self.held_until = Some(until);
    }

    /// The engine has its copy, so another document is safe.
    pub fn release(&mut self) {
        self.held_until = None;
    }

    /// The engine's log reported a finished refresh.
    pub fn refresh_seen(&mut self, now: Instant) {
        self.refreshes_seen += 1;
        self.refresh_pending.get_or_insert(now);
    }

    /// Something changed what is wanted and the engine should hear it at once.
    pub fn request(&mut self) {
        self.requested = true;
    }

    /// Whether, and why, a re-apply is due at `now`. A refresh line is due at
    /// once; the confirmation follows it only once the gap has passed, and a
    /// request or a newer refresh line takes the slot first.
    pub fn due(&self, now: Instant) -> Option<Reason> {
        if self.held_until.is_some_and(|until| now < until) {
            return None;
        }
        if let Some(last) = self.last_applied
            && now.saturating_duration_since(last) < self.min_gap
        {
            return None;
        }
        if self.requested {
            return Some(Reason::Requested);
        }
        if self.refresh_pending.is_some() {
            return Some(Reason::Refresh);
        }
        if self.confirm_pending {
            return Some(Reason::Confirm);
        }
        if self.refreshes_seen == 0 {
            let since = self.last_applied.unwrap_or(self.started);
            if now.saturating_duration_since(since) >= self.fallback {
                return Some(Reason::Fallback);
            }
        }
        None
    }

    /// The re-apply is starting. Clears what asked for it, so a refresh landing
    /// meanwhile stays pending. Only a refresh-triggered apply schedules a
    /// confirmation, and a confirmation schedules nothing.
    pub fn begin(&mut self, now: Instant) {
        self.requested = false;
        self.confirm_pending = self.refresh_pending.take().is_some();
        self.last_applied = Some(now);
    }

    /// The next moment [`Trigger::due`] could change its answer, or `None` if
    /// only a new event can.
    pub fn next_deadline(&self) -> Option<Instant> {
        let gap_end = self.last_applied.map(|l| l + self.min_gap).max(self.held_until);
        let later = |t: Instant| gap_end.map_or(t, |g| g.max(t));
        if self.requested {
            return Some(later(self.started));
        }
        if let Some(seen) = self.refresh_pending {
            return Some(later(seen));
        }
        if self.confirm_pending {
            // The confirmation can only fall once the gap from the last apply
            // passes; `last_applied` is at or after `started`, so this is it.
            return Some(gap_end.unwrap_or(self.started));
        }
        if self.refreshes_seen == 0 {
            return Some(later(self.last_applied.unwrap_or(self.started) + self.fallback));
        }
        None
    }
}

/// The engine's settings entry point: a document in, its return code out.
type Call = dyn Fn(&str) -> Result<i32, String> + Send;

/// What a worker needs from the outside, as closures so a test can supply an
/// engine that is not there.
pub struct Hooks {
    /// Hands the engine a settings document; the result is its return code.
    pub call: Box<Call>,
    /// Builds the document to hand over, or says there is nothing to keep.
    pub document: Box<dyn Fn(bool) -> Result<Option<crate::client_settings::Reapply>, String> + Send>,
}

struct Shared {
    trigger: Mutex<Trigger>,
    wake: Condvar,
}

fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    SHARED.get_or_init(|| Shared { trigger: Mutex::new(Trigger::new(Instant::now())), wake: Condvar::new() })
}

/// `CORDIAL_NO_FLAG_REDELIVERY=1` turns this off: the control for measuring the
/// revert in the same build.
pub fn enabled() -> bool {
    !std::env::var_os("CORDIAL_NO_FLAG_REDELIVERY").is_some_and(|v| !v.is_empty() && v != "0")
}

/// Called from the pump when the engine's log reports a finished refresh. One
/// lock and a notify; the work happens on the worker.
pub fn note_engine_refresh() {
    let s = shared();
    s.trigger.lock().unwrap_or_else(|e| e.into_inner()).refresh_seen(Instant::now());
    s.wake.notify_all();
}

/// Called from the pump when the engine's log says it has copied the launch document.
pub fn note_flag_cache_copied() {
    let s = shared();
    s.trigger.lock().unwrap_or_else(|e| e.into_inner()).release();
    s.wake.notify_all();
}

/// Asks for a re-apply now, because a live setting changed what is wanted.
pub fn request_apply() {
    let s = shared();
    s.trigger.lock().unwrap_or_else(|e| e.into_inner()).request();
    s.wake.notify_all();
}

/// Starts the worker. Called once, after the launch-time `nativeInitClientSettings`
/// has been answered; that call counts as the first apply, so the fallback timer
/// runs from here and a live request made before now is not repeated.
pub fn start(hooks: Hooks) {
    if !enabled() {
        tracing::info!(target: "flags", "CORDIAL_NO_FLAG_REDELIVERY is set: overrides are not re-applied after the engine's settings refresh");
        return;
    }
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        {
            let now = Instant::now();
            let mut t = shared().trigger.lock().unwrap_or_else(|e| e.into_inner());
            t.begin(now);
            t.hold(now + COPY_TIMEOUT);
        }
        std::thread::Builder::new()
            .name("flag-reapply".into())
            .spawn(move || worker(shared(), hooks))
            .expect("the re-apply worker thread starts");
        // The path is settled here, on the caller's thread: it reads the environment.
        let path = crate::flags::user_path();
        std::thread::Builder::new()
            .name("flag-watch".into())
            .spawn(move || watch(&path))
            .expect("the flag file watcher starts");
    });
}

/// Asks for a re-apply when `flags.json` changes. Polled with `stat`, because the
/// file is replaced by rename, which an inotify watch on it would lose.
fn watch(path: &std::path::Path) {
    let mut seen = stamp(path);
    loop {
        std::thread::sleep(Duration::from_secs(1));
        let now = stamp(path);
        if now != seen {
            seen = now;
            request_apply();
        }
    }
}

/// What changes when a file is written, replaced, created or deleted.
fn stamp(path: &std::path::Path) -> Option<(std::time::SystemTime, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    Some((meta.modified().ok()?, meta.len()))
}

fn worker(s: &'static Shared, hooks: Hooks) {
    loop {
        let reason = {
            let mut t = s.trigger.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                let now = Instant::now();
                if let Some(reason) = t.due(now) {
                    t.begin(now);
                    break reason;
                }
                t = match t.next_deadline() {
                    Some(at) => {
                        s.wake
                            .wait_timeout(t, at.saturating_duration_since(now).max(Duration::from_millis(1)))
                            .unwrap_or_else(|e| e.into_inner())
                            .0
                    }
                    None => s.wake.wait(t).unwrap_or_else(|e| e.into_inner()),
                };
            }
        };
        run_once(reason, &hooks);
    }
}

/// One re-apply, with its cost printed. One line when it happened, none when
/// there was nothing to keep.
fn run_once(reason: Reason, hooks: &Hooks) {
    let doc = match (hooks.document)(reason == Reason::Requested) {
        Ok(Some(doc)) => doc,
        Ok(None) => return,
        Err(why) => {
            tracing::warn!(target: "flags", "{}: not re-applied: {why}", reason.describe());
            return;
        }
    };
    let t = Instant::now();
    let outcome = (hooks.call)(&doc.body);
    let call = t.elapsed();
    let cost = format!(
        "({} override(s), {} bytes; base {}, load {} ms, merge {} ms, call {} ms)",
        doc.overrides,
        doc.body.len(),
        doc.source,
        doc.load.as_millis(),
        doc.merge.as_millis(),
        call.as_millis(),
    );
    match outcome {
        Ok(code) => {
            tracing::debug!(target: "flags", "re-applied {}: nativeInitClientSettings -> {code} {cost}", reason.describe())
        }
        Err(e) => {
            tracing::warn!(target: "flags", "re-apply {}: nativeInitClientSettings failed: {e} {cost}", reason.describe())
        }
    }
}

#[cfg(test)]
mod tests;
