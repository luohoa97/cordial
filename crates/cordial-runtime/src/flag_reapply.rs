//! Keeping the profile's flag overrides in force after the engine's own
//! settings refresh. [ADR-051](../../../docs/adr/ADR-051-overrides-are-reapplied-after-the-engines-refresh.md).
//!
//! The engine runs a `DynamicFastVariableReloader`. It fetches Roblox's settings
//! document again and applies it over whatever is in force, which puts every
//! `DF*` key that document contains back to Roblox's value (`client_settings.rs`,
//! `docs/analysis/flag-init.md` section 47). A flag Cordial merged in at launch
//! therefore holds until the next refresh and then quietly stops: a user who set
//! `DFIntTaskSchedulerTargetFps` saw 144 for a couple of minutes and 60 after.
//!
//! The cure is to hand the engine the same document again, with the overrides
//! merged in, once the refresh has landed. `nativeInitClientSettings` takes a
//! second call, answers `0` and the new values take effect (measured 2026-09-01,
//! `client_settings.rs`), and it is the entry point the engine already exports
//! and Cordial already calls at launch, so nothing new reaches into the process
//! (ADR-001).
//!
//! **When** is the part that was open. The engine says when it has finished, in
//! its own log, which `game_log` already tails from the pump:
//!
//! ```text
//! 120.525764 [FLog::DynamicFastVariableReloader] DynamicFastVariableReloader finished flag fetch. Tombstone status: invalid
//! ```
//!
//! That line closes the refresh (it follows the flag-cache write), and it is in
//! every earlier log that ran past two minutes, signed in or out, at about 120,
//! 241 and 362 seconds. So the re-apply is triggered by it, and not by a timer
//! that has to guess, and it follows the line at once. It used to wait a 250 ms
//! debounce, which left every frame at ~17 ms for ~16 frames after each refresh
//! until the apply landed: 23 to 41 % of all 12-25 ms hitches, measured in
//! three Phantom Forces recordings at 240 fps.
//! `game_log::poll` calls [`note_engine_refresh`]; a worker thread does the
//! work, because building the document means reading and re-serialising about
//! 1.3 MB of JSON and the call hands the engine the same amount, and none of
//! that belongs on the pump.
//!
//! **The early apply is confirmed once.** The debounce existed so the engine
//! could finish its own bookkeeping before the document landed; if it overwrites
//! the early apply the player sits at Roblox's value for two minutes, far worse
//! than the frames the debounce cost. So a refresh-triggered apply is followed
//! by exactly one more apply [`MIN_GAP`] later ([`Reason::Confirm`]). A refresh
//! line or a live request landing in between takes that slot instead, a
//! confirmation never schedules another, and nothing confirms a live change or
//! the fallback timer.
//!
//! **A timer exists only as a net.** If a process has gone [`FALLBACK_AFTER`]
//! without ever seeing the refresh line, the line is evidently not reaching us
//! (a future build logging it differently, an unreadable log directory), and the
//! worker re-applies on that interval instead. One refresh line seen switches
//! the net off for good: a profile that is offline would otherwise repeat a
//! pointless call every interval, but the trade is one call per [`FALLBACK_AFTER`]
//! and only for a client whose trigger has never fired.
//!
//! **With nothing to keep, nothing happens.** The check is made when the
//! trigger fires, against the flags as they are then. A change to the user's
//! `flags.json` while the client runs is a trigger of its own ([`watch`]).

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

/// Whether the resolved flags include anything worth keeping in force.
///
/// "Worth keeping" is any Roblox flag a layer above Cordial's own built-in
/// default asked for: the user's file, a plugin, the performance mode, the frame
/// rate limit. The built-in default is an `FFlag`, the family the reloader does
/// not revert, and a client that carries nothing else has no override to defend.
/// Cordial's own keys (`Cordial...`) are never sent to the engine, so they are
/// not overrides either.
///
/// Every family counts, not just `DF*`. Only the dynamic family is measured to
/// be reverted, so a profile whose overrides are all `FFlag`s pays for a call it
/// may not need; that was chosen over teaching this function which names the
/// reloader touches, a list that would have to be right on every Roblox build.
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
        }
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
        if let Some(last) = self.last_applied {
            if now.saturating_duration_since(last) < self.min_gap {
                return None;
            }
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

    /// The re-apply is starting. Clears what asked for it, so a refresh that
    /// lands while it runs is still pending afterwards and gets its own. A
    /// refresh-triggered apply schedules exactly one confirmation [`MIN_GAP`]
    /// later, also when a live change asked at the same moment; an apply without
    /// a refresh behind it does not, and a confirmation schedules nothing, so
    /// the net never chains.
    pub fn begin(&mut self, now: Instant) {
        self.requested = false;
        self.confirm_pending = self.refresh_pending.take().is_some();
        self.last_applied = Some(now);
    }

    /// The next moment [`Trigger::due`] could change its answer, or `None` if
    /// only a new event can.
    pub fn next_deadline(&self) -> Option<Instant> {
        let gap_end = self.last_applied.map(|l| l + self.min_gap);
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

/// What [`Hooks::document`] answers: a document, nothing to keep, or why not.
type Built = Result<Option<crate::client_settings::Reapply>, String>;

/// What a worker needs from the outside, as closures so a test can supply an
/// engine that is not there.
pub struct Hooks {
    /// Hands the engine a settings document; the result is its return code.
    pub call: Box<dyn Fn(&str) -> Result<i32, String> + Send>,
    /// Builds the document to hand over, or says there is nothing to keep.
    pub document: Box<dyn Fn(bool) -> Built + Send>,
}

struct Shared {
    trigger: Mutex<Trigger>,
    wake: Condvar,
}

fn shared() -> &'static Shared {
    static SHARED: OnceLock<Shared> = OnceLock::new();
    SHARED.get_or_init(|| Shared { trigger: Mutex::new(Trigger::new(Instant::now())), wake: Condvar::new() })
}

/// `CORDIAL_NO_FLAG_REDELIVERY=1` turns the mechanism off. Not a setting: it
/// exists so a measurement can show the flag reverting with the re-apply
/// withdrawn, in the same build, which is the control this fix needs. The name
/// is the one a contributor's pull request (73) gave the same switch.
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
        shared().trigger.lock().unwrap_or_else(|e| e.into_inner()).begin(Instant::now());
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

/// Asks for a re-apply when the user's `flags.json` changes, so a rate picked in
/// Settings does not wait up to two minutes for the engine's own refresh. One
/// `stat` a second: the file is replaced by a rename, which an inotify watch on
/// the file itself would lose.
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
mod tests {
    use super::*;
    use crate::flags::{resolve, Layer};

    fn layer(source: Source, pairs: &[(&str, &str)]) -> Layer {
        Layer { source, values: pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
    }

    // ---- the decision: is there anything to keep? ----------------------------

    #[test]
    fn a_profile_with_no_overrides_has_nothing_to_reapply() {
        assert!(!needs_reapply(&resolve(vec![])));
    }

    #[test]
    fn cordials_own_default_is_not_an_override() {
        let r = resolve(vec![layer(Source::Builtin, &[("FFlagUserLaunchedWithBloxstrap", "True")])]);
        assert!(!needs_reapply(&r));
    }

    #[test]
    fn a_cordial_key_is_never_sent_so_it_is_not_one_either() {
        let r = resolve(vec![layer(Source::User, &[("CordialSomething", "144")])]);
        assert!(!needs_reapply(&r));
    }

    #[test]
    fn any_user_flag_is_worth_keeping_not_just_the_frame_rate() {
        for key in ["DFIntTaskSchedulerTargetFps", "DFFlagDebugPauseVoxelizer", "DFLogHttpTrace", "FFlagFoo"] {
            let r = resolve(vec![
                layer(Source::Builtin, &[("FFlagUserLaunchedWithBloxstrap", "True")]),
                layer(Source::User, &[(key, "1")]),
            ]);
            assert!(needs_reapply(&r), "{key}");
        }
    }

    #[test]
    fn creating_replacing_and_deleting_the_flag_file_are_each_seen() {
        let dir = std::env::temp_dir().join(format!("cordial-flag-watch-{}", std::process::id()));
        let path = dir.join("flags.json");
        let write = |fps: &str| {
            let flags = [("DFIntTaskSchedulerTargetFps".to_string(), fps.to_string())].into_iter().collect();
            cordial_plugins::flag_document::write(&path, &flags).unwrap();
            stamp(&path)
        };
        let absent = stamp(&path);
        let first = write("60");
        assert_ne!(absent, first);
        assert_eq!(first, stamp(&path), "an untouched file is not a change");
        std::thread::sleep(Duration::from_millis(20));
        assert_ne!(first, write("90"), "the same length, so the time has to tell them apart");
        std::fs::remove_file(&path).unwrap();
        assert_eq!(stamp(&path), absent);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_plugin_or_a_chosen_mode_counts_the_same_as_the_users_file() {
        for source in [Source::Plugin("hide-gui".into()), Source::Performance, Source::DisplayRefresh] {
            let r = resolve(vec![layer(source.clone(), &[("DFIntTaskSchedulerTargetFps", "144")])]);
            assert!(needs_reapply(&r), "{source:?}");
        }
    }

    #[test]
    fn a_user_value_over_the_builtin_one_still_counts() {
        let r = resolve(vec![
            layer(Source::Builtin, &[("FFlagUserLaunchedWithBloxstrap", "True")]),
            layer(Source::User, &[("FFlagUserLaunchedWithBloxstrap", "False")]),
        ]);
        assert!(needs_reapply(&r), "the winner's source is the user, not the default it replaced");
    }

    // ---- the trigger ---------------------------------------------------------

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    fn trigger(base: Instant) -> Trigger {
        Trigger::with_timing(base, Duration::from_secs(2), Duration::from_secs(150))
    }

    #[test]
    fn nothing_is_due_until_something_happens() {
        let t0 = Instant::now();
        let t = trigger(t0);
        assert_eq!(t.due(at(t0, 0)), None);
        assert_eq!(t.due(at(t0, 120_000)), None, "no timer fires before the fallback interval");
    }

    #[test]
    fn a_refresh_is_acted_on_at_once() {
        let t0 = Instant::now();
        let mut t = trigger(t0);
        t.refresh_seen(at(t0, 120_500));
        assert_eq!(t.due(at(t0, 120_500)), Some(Reason::Refresh), "no debounce: the line applies at once");
        t.begin(at(t0, 120_500));
        assert_eq!(t.due(at(t0, 120_500)), None, "the minimum gap holds the next one");
    }

    #[test]
    fn a_burst_of_refresh_lines_is_bounded_by_the_minimum_gap() {
        let t0 = Instant::now();
        let mut t = trigger(t0);
        t.refresh_seen(at(t0, 120_000));
        assert_eq!(t.due(at(t0, 120_000)), Some(Reason::Refresh), "the first line applies at once");
        t.begin(at(t0, 120_000));
        t.refresh_seen(at(t0, 120_100));
        assert_eq!(t.due(at(t0, 120_100)), None, "the second line waits out the gap");
        assert_eq!(t.due(at(t0, 121_999)), None);
        assert_eq!(t.due(at(t0, 122_000)), Some(Reason::Refresh), "and applies when the gap passes");
        t.begin(at(t0, 122_000));
        assert_eq!(t.due(at(t0, 123_999)), None);
        assert_eq!(t.due(at(t0, 124_000)), Some(Reason::Confirm), "one confirmation, and no chain");
        t.begin(at(t0, 124_000));
        assert_eq!(t.due(at(t0, 126_000)), None, "the confirmation schedules nothing");
    }

    #[test]
    fn a_request_during_the_wait_replaces_the_confirmation() {
        let t0 = Instant::now();
        let mut t = trigger(t0);
        t.refresh_seen(at(t0, 120_000));
        t.begin(at(t0, 120_000));
        t.request();
        assert_eq!(t.due(at(t0, 121_999)), None, "inside the gap");
        assert_eq!(t.due(at(t0, 122_000)), Some(Reason::Requested), "the request takes the slot");
        t.begin(at(t0, 122_000));
        assert_eq!(t.due(at(t0, 124_000)), None, "no confirmation follows a live change");
        assert_eq!(t.due(at(t0, 900_000)), None);
    }

    #[test]
    fn a_refresh_that_lands_with_a_request_is_still_confirmed() {
        let t0 = Instant::now();
        let mut t = trigger(t0);
        t.refresh_seen(at(t0, 120_000));
        t.request();
        assert_eq!(t.due(at(t0, 120_000)), Some(Reason::Requested));
        t.begin(at(t0, 120_000));
        assert_eq!(t.due(at(t0, 122_000)), Some(Reason::Confirm), "the engine may still overwrite the early apply");
        t.begin(at(t0, 122_000));
        assert_eq!(t.due(at(t0, 900_000)), None);
    }

    #[test]
    fn a_refresh_line_during_the_wait_replaces_the_confirmation() {
        let t0 = Instant::now();
        let mut t = trigger(t0);
        t.refresh_seen(at(t0, 120_000));
        t.begin(at(t0, 120_000));
        t.refresh_seen(at(t0, 121_000));
        assert_eq!(t.due(at(t0, 121_999)), None, "inside the gap");
        assert_eq!(t.due(at(t0, 122_000)), Some(Reason::Refresh), "the new line takes the slot");
        t.begin(at(t0, 122_000));
        assert_eq!(t.due(at(t0, 124_000)), Some(Reason::Confirm), "the new apply gets its own one");
    }

    #[test]
    fn a_refresh_that_lands_during_an_apply_gets_its_own() {
        let t0 = Instant::now();
        let mut t = trigger(t0);
        t.refresh_seen(at(t0, 1_000));
        t.begin(at(t0, 1_250));
        t.refresh_seen(at(t0, 1_300));
        assert_eq!(t.due(at(t0, 1_600)), None, "inside the minimum gap");
        assert_eq!(t.due(at(t0, 3_300)), Some(Reason::Refresh));
    }

    #[test]
    fn applies_are_never_closer_than_the_minimum_gap() {
        let t0 = Instant::now();
        let mut t = trigger(t0);
        t.begin(at(t0, 10_000));
        t.request();
        assert_eq!(t.due(at(t0, 10_500)), None);
        assert_eq!(t.due(at(t0, 11_999)), None);
        assert_eq!(t.due(at(t0, 12_000)), Some(Reason::Requested));
    }

    #[test]
    fn a_live_request_is_immediate_and_wins_over_a_pending_refresh() {
        let t0 = Instant::now();
        let mut t = trigger(t0);
        t.refresh_seen(at(t0, 5_000));
        t.request();
        assert_eq!(t.due(at(t0, 5_000)), Some(Reason::Requested));
        t.begin(at(t0, 5_000));
        assert_eq!(
            t.due(at(t0, 60_000)),
            Some(Reason::Confirm),
            "the request also consumed the refresh, which still gets its confirmation"
        );
    }

    #[test]
    fn the_timer_fires_only_for_a_client_that_has_never_seen_a_refresh() {
        let t0 = Instant::now();
        let mut t = trigger(t0);
        assert_eq!(t.due(at(t0, 149_999)), None);
        assert_eq!(t.due(at(t0, 150_000)), Some(Reason::Fallback));
        t.begin(at(t0, 150_000));
        assert_eq!(t.due(at(t0, 299_999)), None);
        assert_eq!(t.due(at(t0, 300_000)), Some(Reason::Fallback), "and it repeats");

        // One refresh line proves the trigger works; the net comes down.
        let mut t = trigger(t0);
        t.refresh_seen(at(t0, 120_500));
        assert_eq!(t.due(at(t0, 120_500)), Some(Reason::Refresh), "the line applies at once");
        t.begin(at(t0, 120_500));
        assert_eq!(t.due(at(t0, 122_499)), None, "inside the gap");
        assert_eq!(t.due(at(t0, 122_500)), Some(Reason::Confirm), "the one confirmation");
        t.begin(at(t0, 122_500));
        assert_eq!(t.due(at(t0, 900_000)), None, "and the fallback never comes back");
    }

    #[test]
    fn the_next_deadline_follows_what_is_pending() {
        let t0 = Instant::now();
        let mut t = trigger(t0);
        assert_eq!(t.next_deadline(), Some(at(t0, 150_000)), "the net, for a client with no evidence");
        t.refresh_seen(at(t0, 1_000));
        assert_eq!(t.next_deadline(), Some(at(t0, 1_000)), "a refresh line is due at once");
        t.begin(at(t0, 1_250));
        assert_eq!(t.next_deadline(), Some(at(t0, 3_250)), "the confirmation waits out the gap");
        t.request();
        assert_eq!(t.next_deadline(), Some(at(t0, 3_250)), "a request waits out the gap");
    }

    // ---- the worker's one apply ---------------------------------------------

    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    fn doc(overrides: usize) -> crate::client_settings::Reapply {
        crate::client_settings::Reapply {
            body: "{\"applicationSettings\":{}}".into(),
            overrides,
            source: crate::client_settings::Source::EngineDocumentCached,
            load: Duration::from_millis(1),
            merge: Duration::from_millis(2),
        }
    }

    #[test]
    fn an_apply_hands_the_engine_the_document_once() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let hooks = Hooks {
            call: Box::new(move |body| {
                assert!(body.contains("applicationSettings"));
                seen.fetch_add(1, Ordering::SeqCst);
                Ok(0)
            }),
            document: Box::new(|_| Ok(Some(doc(3)))),
        };
        run_once(Reason::Refresh, &hooks);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn with_nothing_to_keep_the_engine_is_not_called() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let hooks = Hooks {
            call: Box::new(move |_| {
                seen.fetch_add(1, Ordering::SeqCst);
                Ok(0)
            }),
            document: Box::new(|_| Ok(None)),
        };
        run_once(Reason::Refresh, &hooks);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn a_document_that_could_not_be_built_is_reported_and_not_sent() {
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let hooks = Hooks {
            call: Box::new(move |_| {
                seen.fetch_add(1, Ordering::SeqCst);
                Ok(0)
            }),
            document: Box::new(|_| Err("no base document".into())),
        };
        run_once(Reason::Fallback, &hooks);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn only_a_live_request_forces_a_document_when_nothing_is_overridden() {
        let forced = Arc::new(Mutex::new(Vec::new()));
        let log = forced.clone();
        let hooks = Hooks {
            call: Box::new(|_| Ok(0)),
            document: Box::new(move |force| {
                log.lock().unwrap().push(force);
                Ok(None)
            }),
        };
        run_once(Reason::Refresh, &hooks);
        run_once(Reason::Confirm, &hooks);
        run_once(Reason::Fallback, &hooks);
        run_once(Reason::Requested, &hooks);
        assert_eq!(*forced.lock().unwrap(), vec![false, false, false, true]);
    }

    #[test]
    fn the_worker_applies_after_a_refresh_and_stays_quiet_otherwise() {
        // The shared singleton would make this order-dependent against anything
        // else that touches it, so it drives its own `Shared` and a worker.
        let s: &'static Shared = Box::leak(Box::new(Shared {
            trigger: Mutex::new(Trigger::with_timing(
                Instant::now(),
                Duration::from_millis(30),
                Duration::from_secs(3600),
            )),
            wake: Condvar::new(),
        }));
        let calls = Arc::new(AtomicUsize::new(0));
        let seen = calls.clone();
        let hooks = Hooks {
            call: Box::new(move |_| {
                seen.fetch_add(1, Ordering::SeqCst);
                Ok(0)
            }),
            document: Box::new(|_| Ok(Some(doc(1)))),
        };
        std::thread::spawn(move || worker(s, hooks));

        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "no refresh, no call");

        s.trigger.lock().unwrap().refresh_seen(Instant::now());
        s.wake.notify_all();
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(calls.load(Ordering::SeqCst), 2, "one refresh: the apply and its one confirmation");

        s.trigger.lock().unwrap().request();
        s.wake.notify_all();
        std::thread::sleep(Duration::from_millis(250));
        assert_eq!(calls.load(Ordering::SeqCst), 3, "a live request is another");
    }
}
