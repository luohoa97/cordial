//! When the engine is left to idle, the keepalive and the hover a new game is seeded with.

use std::sync::atomic::Ordering;
use std::sync::OnceLock;

use super::keyboard::{KEYS_HELD, KEYS_HELD_COUNT};
use super::mouse::{pass_mouse_move_delta, pointer_seen_at, send_mouse_move, since_last_mouse_move, MOUSE_MOTION};
use super::touch::TOUCHSCREEN_REPORTED;

/// When Cordial stops sending [`idle_keepalive`], from `CORDIAL_THROTTLE`, which
/// the shell's "Slow the game down in the background" row sets (why `Visible` is
/// the default: `cordial_shell::shell_config::ThrottleWhen`). The shell can
/// change it while the client runs (ADR-044), so read it every tick. Anything
/// unrecognised, or unset, is `Visible`.
///
/// It governs the keepalive only: focus changes are reported to the engine
/// whatever this says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThrottleWhen {
    Visible,
    Unfocused,
    Off,
}

pub fn throttle_policy() -> ThrottleWhen {
    match throttle_cell().load(std::sync::atomic::Ordering::Relaxed) {
        1 => ThrottleWhen::Unfocused,
        2 => ThrottleWhen::Off,
        _ => ThrottleWhen::Visible,
    }
}

fn throttle_cell() -> &'static std::sync::atomic::AtomicU8 {
    static POLICY: std::sync::OnceLock<std::sync::atomic::AtomicU8> = std::sync::OnceLock::new();
    POLICY.get_or_init(|| {
        std::sync::atomic::AtomicU8::new(match std::env::var("CORDIAL_THROTTLE").as_deref() {
            Ok("unfocused") => 1,
            Ok("off") => 2,
            _ => 0,
        })
    })
}

/// Change the keepalive policy in a running client.
pub fn set_throttle_policy(policy: ThrottleWhen) {
    let code = match policy {
        ThrottleWhen::Visible => 0,
        ThrottleWhen::Unfocused => 1,
        ThrottleWhen::Off => 2,
    };
    throttle_cell().store(code, std::sync::atomic::Ordering::Relaxed);
}

/// Whether the keepalive should run this tick. `None` means the backend does not
/// track that state (X11 tracks neither) and keeps the keepalive running. Pure,
/// so the policy table is testable without a compositor or engine.
pub fn keepalive_wanted(policy: ThrottleWhen, focused: Option<bool>, visible: Option<bool>) -> bool {
    match policy {
        ThrottleWhen::Off => true,
        ThrottleWhen::Unfocused => focused != Some(false),
        // Focused beats not-visible: mutter can leave `SUSPENDED` set on a window that
        // has been uncovered, which would hold a window the user is looking at to
        // 1 present/s (`docs/analysis/log-startup.md`). Minimised and other-workspace
        // windows report unfocused too, so they still throttle.
        ThrottleWhen::Visible => visible != Some(false) || focused == Some(true),
    }
}

/// Send a zero-delta `nativePassMouseMove` while a key is held, or walking
/// without touching the mouse is throttled to 1 present/s. Only this native
/// holds the throttle off, not the held key or touch events, and the delta can
/// be zero (`docs/analysis/log-window-graphics.md` §1d).
///
/// The position is the last one a real pointer reported. The engine takes it as
/// absolute and hit-tests it, so an invented one would hover whatever is there;
/// with none seen, nothing is sent.
pub fn idle_keepalive() {
    if KEYS_HELD_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
        // Well inside the second or so the throttle takes to return once moves stop,
        // without a JNI call on every pump wakeup.
    const KEEPALIVE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);
    if since_last_mouse_move().is_some_and(|since| since < KEEPALIVE_INTERVAL) {
        return;
    }
    if KEYS_HELD.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
        return;
    }
    if let Some((x, y)) = MOUSE_MOTION.last_position() {
        pass_mouse_move_delta(x, y, 0.0, 0.0);
    }
}

/// When, around a game starting, to tell the engine that a pointer exists: from
/// the experience announcement, four times a second until
/// [`NEW_GAME_SEED_SECONDS`] after the last announcement.
///
/// Without it, movement keys are dead after a join from Roblox's own Play button
/// until the character respawns (#29). Input has to reach the new DataModel while
/// it is loading: one event is not always enough, and the same events a few
/// seconds late change nothing. `INFERRED`: the movement controls are chosen
/// once, at spawn, and a DataModel that has seen no input gets a phone's scheme.
/// The schedule is dense and early because no sparser one held in every join.
/// Measurements are in `docs/analysis/movement-keys.md`.
///
/// The hover is zero-delta at the last place the pointer was; see
/// [`seed_position`] for when none has been seen. Without that fallback, joins
/// nobody moves a mouse through can leave Bee Swarm Simulator's loading screen
/// up for good.
#[derive(Debug, Default)]
pub struct NewGameSeed {
    seen_bumps: u32,
    since: Option<std::time::Instant>,
    sent: u32,
}

/// How long after the last announcement the seed keeps being offered, in
/// seconds.
pub const NEW_GAME_SEED_SECONDS: u64 = 8;
/// The gap between hovers, in milliseconds.
pub const NEW_GAME_SEED_INTERVAL_MS: u64 = 250;

/// What [`NewGameSeed::due`] says to do on this tick.
#[derive(Debug, PartialEq, Eq)]
pub enum SeedDue {
    No,
    /// The first hover of a new game; worth one log line.
    First,
    Again,
}

impl NewGameSeed {
    pub const fn new() -> Self {
        Self { seen_bumps: 0, since: None, sent: 0 }
    }

        /// `bumps` is the engine's experience-start count plus its game-loaded
        /// count. Any change restarts the schedule, so the window runs from a join's
        /// start to [`NEW_GAME_SEED_SECONDS`] after its load.
    pub fn due(&mut self, bumps: u32, now: std::time::Instant) -> SeedDue {
        if bumps != self.seen_bumps {
            self.seen_bumps = bumps;
            self.since = Some(now);
            self.sent = 0;
        }
        let Some(since) = self.since else {
            return SeedDue::No;
        };
        let elapsed = now.saturating_duration_since(since).as_millis() as u64;
                // Or a tick arriving long afterwards would still find hovers owed.
        if elapsed >= NEW_GAME_SEED_SECONDS * 1000 + NEW_GAME_SEED_INTERVAL_MS {
            return SeedDue::No;
        }
                // One hover per interval elapsed; a late tick owes only the current one.
        let owed = elapsed / NEW_GAME_SEED_INTERVAL_MS + 1;
        if u64::from(self.sent) >= owed {
            return SeedDue::No;
        }
        let first = self.sent == 0;
        self.sent = owed as u32;
        if first {
            SeedDue::First
        } else {
            SeedDue::Again
        }
    }
}

/// Whether the hovers are sent. `CORDIAL_NO_GAME_SEED=1` turns them off, and
/// `gameseed on|off` on the control socket flips it live, so a join can be
/// compared with and without in one session.
static GAME_SEED_ON: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

pub fn set_game_seed(on: bool) {
    GAME_SEED_ON.store(on, Ordering::Release);
}

fn game_seed_enabled() -> bool {
    static ENV_OFF: OnceLock<bool> = OnceLock::new();
    !*ENV_OFF.get_or_init(|| std::env::var_os("CORDIAL_NO_GAME_SEED").is_some()) && GAME_SEED_ON.load(Ordering::Acquire)
}

/// Deliver the hover [`NewGameSeed`] has decided is due. Returns whether a
/// pointer was known to deliver it at.
pub fn seed_pointer_for_new_game(first: bool) -> bool {
    seed_pointer_on(super::canvas_size(), first)
}

/// [`seed_pointer_for_new_game`] with the canvas passed in, because a test has
/// no window and `canvas_size` is `(0, 0)` there.
fn seed_pointer_on(canvas: (i32, i32), first: bool) -> bool {
    if !game_seed_enabled() {
        return false;
    }
    let seen = pointer_seen_at();
    let touch = TOUCHSCREEN_REPORTED.load(Ordering::Acquire);
    let Some((x, y)) = seed_position(seen, touch, canvas) else {
        return false;
    };
    if first {
        let at = if seen.is_some() { "" } else { " (no pointer seen yet: the window centre)" };
        tracing::debug!(
            target: "input",
            "a game is starting: handing the engine pointer hovers at ({x:.0}, {y:.0}){at} so its \
             input state is not left at the phone default (#29)"
        );
    }
        // Not `pass_mouse_move_delta`: that records a seen pointer, and every later
        // join would then hover at this window's centre, even after a resize.
    send_mouse_move(x, y, 0.0, 0.0);
    true
}

/// Where the seed hovers: the last pointer seen; else the canvas centre, but only
/// if the engine was told there is no touchscreen (a touch-only player has no
/// mouse, and saying otherwise would be a stub that lies); else nowhere. A canvas
/// of no size means there is no window yet.
fn seed_position(seen: Option<(f32, f32)>, touch_reported: bool, canvas: (i32, i32)) -> Option<(f32, f32)> {
    if seen.is_some() {
        return seen;
    }
    let (w, h) = canvas;
    (!touch_reported && w > 0 && h > 0).then(|| (w as f32 / 2.0, h as f32 / 2.0))
}

#[cfg(test)]
mod tests {
    use super::super::mouse::{NO_MOUSE_POSITION, POINTER_SEEN_AT};
    use super::super::touch::report_touchscreen;
    use super::*;

        /// The whole policy table.
    #[test]
    fn the_keepalive_stops_only_where_the_setting_says_it_should() {
        use ThrottleWhen::*;
        // Off never throttles, whatever the window is doing.
        for f in [None, Some(true), Some(false)] {
            for v in [None, Some(true), Some(false)] {
                assert!(keepalive_wanted(Off, f, v), "Off must keep going: {f:?} {v:?}");
            }
        }
        // Unfocused throttles on lost focus and ignores visibility.
        assert!(!keepalive_wanted(Unfocused, Some(false), Some(true)));
        assert!(keepalive_wanted(Unfocused, Some(true), Some(false)));
                // The default's own case: unfocused on a second monitor, still watched.
        assert!(keepalive_wanted(Visible, Some(false), Some(true)));
        assert!(!keepalive_wanted(Visible, Some(false), Some(false)));
                // Mutter can leave `SUSPENDED` on an uncovered window, so this pair
                // happens to a window the user is looking at.
        assert!(
            keepalive_wanted(Visible, Some(true), Some(false)),
            "a focused window is being looked at, whatever a sticky SUSPENDED says"
        );
                // Minimised and other-workspace windows report both, so still throttle.
        assert!(!keepalive_wanted(Visible, Some(false), Some(false)));
                // "Not known" is not "not visible": X11 tracks neither.
        assert!(keepalive_wanted(Visible, None, None));
        assert!(keepalive_wanted(Unfocused, None, None));
    }

    fn seed_at(base: std::time::Instant, ms: u64) -> std::time::Instant {
        base + std::time::Duration::from_millis(ms)
    }

        /// The seed is for a new DataModel, not for the Home page.
    #[test]
    fn no_seed_before_any_game_has_started() {
        let base = std::time::Instant::now();
        let mut seed = NewGameSeed::new();
        for ms in [0, 500, 5_000, 60_000] {
            assert_eq!(seed.due(0, seed_at(base, ms)), SeedDue::No);
        }
    }

        /// One hover at once, and no more until an interval has passed.
    #[test]
    fn an_announcement_owes_one_hover_at_once() {
        let base = std::time::Instant::now();
        let mut seed = NewGameSeed::new();
        assert_eq!(seed.due(1, seed_at(base, 0)), SeedDue::First);
        for ms in [1, 10, 100, NEW_GAME_SEED_INTERVAL_MS - 1] {
            assert_eq!(seed.due(1, seed_at(base, ms)), SeedDue::No, "{ms} ms is inside the first interval");
        }
        assert_eq!(seed.due(1, seed_at(base, NEW_GAME_SEED_INTERVAL_MS)), SeedDue::Again);
    }

        /// One every interval for the whole window, then nothing.
    #[test]
    fn hovers_continue_at_the_interval_then_stop() {
        let base = std::time::Instant::now();
        let mut seed = NewGameSeed::new();
        let mut sent = 0;
        let mut first = 0;
        for ms in (0..60_000).step_by(16) {
            match seed.due(3, seed_at(base, ms)) {
                SeedDue::No => {}
                SeedDue::First => {
                    first += 1;
                    sent += 1;
                }
                SeedDue::Again => sent += 1,
            }
        }
        assert_eq!(first, 1);
        assert_eq!(
            sent,
            NEW_GAME_SEED_SECONDS * 1000 / NEW_GAME_SEED_INTERVAL_MS + 1,
            "one at the start and one per interval after it"
        );
    }

        /// A second bump restarts the schedule rather than adding a second set, and
        /// a later game gets its own.
    #[test]
    fn a_second_bump_restarts_the_window_and_a_later_game_gets_its_own() {
        let base = std::time::Instant::now();
        let mut seed = NewGameSeed::new();
        assert_eq!(seed.due(1, seed_at(base, 0)), SeedDue::First);
        assert_eq!(seed.due(2, seed_at(base, 40)), SeedDue::First, "a new count is a new window");
        assert_eq!(seed.due(2, seed_at(base, 80)), SeedDue::No);
        // The restarted window runs its own length from the second bump.
        let end = 40 + NEW_GAME_SEED_SECONDS * 1000;
        assert_eq!(seed.due(2, seed_at(base, end)), SeedDue::Again, "still inside the window");
        assert_eq!(seed.due(2, seed_at(base, end + NEW_GAME_SEED_INTERVAL_MS + 1)), SeedDue::No);
        // Long after the window closed, a different game.
        assert_eq!(seed.due(2, seed_at(base, 120_000)), SeedDue::No);
        assert_eq!(seed.due(3, seed_at(base, 120_001)), SeedDue::First);
    }

        /// Missed hovers would all land in the same instant and prove nothing.
    #[test]
    fn a_late_tick_owes_one_hover_not_a_backlog() {
        let base = std::time::Instant::now();
        let mut seed = NewGameSeed::new();
        assert_eq!(seed.due(1, seed_at(base, 0)), SeedDue::First);
        assert_eq!(seed.due(1, seed_at(base, 4_100)), SeedDue::Again);
        assert_eq!(seed.due(1, seed_at(base, 4_101)), SeedDue::No);
    }

        /// A seat with a touchscreen and no pointer must not be handed a mouse; one
        /// without (a headless X server) gets the centre.
    #[test]
    fn where_the_seed_hovers() {
        let canvas = (1920, 1080);
        assert_eq!(
            seed_position(Some((10.0, 20.0)), true, canvas),
            Some((10.0, 20.0)),
            "a seen pointer wins, touch or not"
        );
        assert_eq!(seed_position(Some((10.0, 20.0)), false, canvas), Some((10.0, 20.0)));
        assert_eq!(seed_position(None, true, canvas), None, "touch-only: no invented mouse");
        assert_eq!(seed_position(None, false, canvas), Some((960.0, 540.0)));
        assert_eq!(seed_position(None, false, (0, 0)), None, "no window yet");
    }

        /// The reported touchscreen decides the centre hover, which is then not taken
        /// for a real pointer. The only test that writes either static, so it cannot
        /// race another.
    #[test]
    fn the_seed_follows_the_reported_touchscreen_and_records_no_pointer() {
        let canvas = (1920, 1080);
        let saved = POINTER_SEEN_AT.swap(NO_MOUSE_POSITION, Ordering::AcqRel);
        report_touchscreen(true, false);
        assert!(!seed_pointer_on(canvas, false), "touchscreen reported, no pointer: no hover");
        report_touchscreen(false, false);
        assert!(seed_pointer_on(canvas, false), "no touchscreen reported: the centre");
        assert_eq!(pointer_seen_at(), None, "the centre is not a seen pointer");
        pass_mouse_move_delta(10.0, 20.0, 0.0, 0.0);
        assert_eq!(pointer_seen_at(), Some((10.0, 20.0)), "a real move still is");
        POINTER_SEEN_AT.store(saved, Ordering::Release);
    }
}
