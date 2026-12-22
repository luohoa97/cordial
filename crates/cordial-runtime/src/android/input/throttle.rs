//! When the engine is left to idle, the keepalive and the hover a new game is seeded with.

use std::sync::atomic::Ordering;
use std::sync::OnceLock;

use super::keyboard::{KEYS_HELD, KEYS_HELD_COUNT};
use super::mouse::{
    mouse_last_position, pass_mouse_move_delta, pointer_seen_at, send_mouse_move, since_last_mouse_move,
};
use super::touch::TOUCHSCREEN_REPORTED;

/// Send a zero-delta `nativePassMouseMove` while a key is held, so the engine's
/// own idle throttle does not mistake "walking in a straight line without
/// touching the mouse" for nobody playing.
///
/// **What this is answering.** `docs/analysis/log-window-graphics.md` §1d established that presents
/// collapse from ~60/s to exactly 1.0/s about thirteen seconds into an idle
/// app shell, and that driving `pass_mouse_move` continuously holds it at
/// 50-60/s indefinitely — but that measurement drove mouse movement, camera
/// look and held keys all together, so it could not say which one the engine
/// was actually watching. Measured in isolation (`CORDIAL_SCRIPT=key-on`,
/// `touch-on`, `look-on`, `ping-on` against a real `libroblox.so`, landing
/// page, no account): a single held key produces exactly one down event under
/// Wayland (`keyboard_repeat_info` in `wayland.rs` is a documented no-op, and
/// nothing here reintroduces repeat), and that one event does not stop the
/// collapse — it lands at the same ~15s mark as no input at all, twice.
/// Redriving `deliver_key`/`pass_key_event` on every tick, simulating what a
/// repeat timer would send, does not stop it either. Redriving
/// `deliver_mouse`'s AGDK touch queue every tick does not stop it. Only
/// `pass_mouse_move` — `NativeInputInterface.nativePassMouseMove`, the "V2"
/// interface call, not AGDK's `onTouchEventNative` — keeps it away, and it
/// does so with the delta held at exactly zero: a fixed position resent every
/// tick holds presents at a flat 60.0/s for the whole run, no less reliably
/// than a moving one, and collapses within about a second of stopping. So the
/// engine is watching this one call landing, not the camera actually turning.
///
/// **Why a real position matters.** The dex declares this native as an
/// absolute position plus a delta, and `MOUSE_LAST` is the last position a
/// genuine pointer event reported — reusing it, with a (0, 0) delta, tells the
/// engine truthfully where the pointer already is and that it has not moved,
/// which is honest in both halves. Inventing a position (window centre, say)
/// would tell the engine the pointer jumped there, and Roblox's UI does hit
/// testing against the reported absolute position — a jump risks nudging
/// whatever the real cursor happens to be hovering. If no genuine pointer
/// event has ever landed there is nothing honest to resend, so this does
/// nothing rather than guess.
///
/// Called from [`super::looper::pump`] every tick a key is held; harmless to
/// call when the interface native is not registered yet, since
/// [`pass_mouse_move_delta`] already falls through to
/// [`report_unregistered`](super::report_unregistered)'s deduplicated logging rather than spamming.
/// When Cordial stops sending [`idle_keepalive`], from `CORDIAL_THROTTLE`.
///
/// The shell's "Slow the game down in the background" row sets this; see
/// `cordial_shell::shell_config::ThrottleWhen`, which holds the reasoning for
/// why `Visible` is the default rather than `Unfocused`. Parsed from the
/// environment once for the starting value; the shell's live-settings socket
/// can change it afterwards ([`set_throttle_policy`], ADR-044), so the pump
/// reads it every tick instead of caching it.
///
/// **This governs the keepalive only.** `onWindowFocusChangedNative` is driven
/// on every genuine transition whatever this says — the engine is told the
/// truth about focus and this decides what Cordial does about it. Anything
/// unrecognised, including the variable being absent, is `Visible`: an old
/// shell launching a new client, or a client started by hand, gets the default
/// rather than a refusal.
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

/// Whether the keepalive should run this tick.
///
/// `focused` and `visible` are `None` when the backend does not track them —
/// X11 tracks neither — and `None` keeps the keepalive running. That is
/// deliberate and is the whole reason these are three-valued: throttling a
/// window because nothing was watching it would be the same class of bug as
/// never throttling at all, arriving from the other side.
///
/// Pure, and separate from [`idle_keepalive`], so the policy table is testable
/// without a window, a compositor or a loaded engine.
pub fn keepalive_wanted(policy: ThrottleWhen, focused: Option<bool>, visible: Option<bool>) -> bool {
    match policy {
        ThrottleWhen::Off => true,
        ThrottleWhen::Unfocused => focused != Some(false),
        // **Focused beats not-visible, and that is the second condition this
        // comment used to say would be needed one day.**
        //
        // The case it was written for -- a compositor that hides a window and
        // reports nothing -- is not the one that turned up. The opposite did:
        // mutter reports `FOCUSED | SUSPENDED` for a window that is merely
        // covered, and goes on reporting it after the window is uncovered
        // again. `android::backend_focused`'s own comment has the measurement:
        // 20 s and 7 s of stuck `SUSPENDED` across 15 runs.
        //
        // With `visible != Some(false)` alone that is a window the user has
        // alt-tabbed back to, is looking at, and which stays at the engine's
        // 1.0/s idle throttle until the compositor gets round to clearing a
        // flag. Reported exactly that way: alt-tabbing away and back "ruins
        // fps". The window being focused is the strongest evidence there is
        // that somebody is looking at it, and it should not be outvoted by a
        // visibility flag that is known to stick.
        //
        // This does not weaken the setting where it earns its keep. A
        // minimised window reports `focused = Some(false)` as well as not
        // visible, so it still throttles; so does a window on another
        // workspace. What changes is only the contradictory pair, and the
        // contradiction resolves towards the signal that cannot be stale
        // without the user noticing.
        ThrottleWhen::Visible => visible != Some(false) || focused == Some(true),
    }
}

pub fn idle_keepalive() {
    if KEYS_HELD_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    // Engine idle throttling triggers after ~13 seconds without pointer input;
    // a 10 Hz keepalive prevents throttling while keys are held without firing
    // zero-delta JNI calls on every pump wakeup.
    const KEEPALIVE_INTERVAL: std::time::Duration = std::time::Duration::from_millis(100);
    if since_last_mouse_move().is_some_and(|since| since < KEEPALIVE_INTERVAL) {
        return;
    }
    if KEYS_HELD.lock().unwrap_or_else(|e| e.into_inner()).is_empty() {
        return;
    }
    if let Some((x, y)) = mouse_last_position() {
        pass_mouse_move_delta(x, y, 0.0, 0.0);
    }
}

/// When, around a game starting, to tell the engine that a pointer exists: from
/// the moment it announces the experience, four times a second until
/// [`NEW_GAME_SEED_SECONDS`] after the last thing it announced.
///
/// ## Why this exists (#29)
///
/// After a join made with the Play button in Roblox's own app, WASD, Space and
/// the arrows do nothing until the character respawns, while Escape, the
/// camera and every mouse click still work. Measured 2026-10-05 on one
/// signed-in `CordialTest` client, nested headless sway, the same Play click
/// each time, movement scored by whether the character walked in a screenshot
/// pair across a 2.5 s hold of W (an idle pair is the control, a respawn at the
/// start of the session was the positive control, and every pair was read by
/// eye because UI animation fools the pixel score). All events below went
/// through `nativePassMouseMove` or `nativePassKeyEvent`:
///
/// Steal An Egg, events hand-driven:
///
/// | what reached the engine around the join | joins | walked |
/// |---|---|---|
/// | nothing | 9 | 0 |
/// | pointer motion from the click until the load finished | 4 | 4 |
/// | one move at the load, to where the pointer was | 2 | 2 |
/// | one move at the load, to somewhere else | 2 | 2 |
/// | pointer motion for five seconds from the load | 2 | 2 |
/// | shift taps until the load finished | 2 | 2 |
/// | pointer motion starting ten seconds after the load | 3 | 0 |
///
/// AI Town, the same client, the hovers this file sends switched off and the
/// events hand-driven, or the built schedule switched on:
///
/// | what reached the engine around the join | joins | walked |
/// |---|---|---|
/// | nothing | 4 | 0 |
/// | one move at the load | 2 | 0 |
/// | built schedule v1: once a second, from the load for six seconds | 7 | 4 |
/// | pointer motion from the click until the load | 3 | 3 |
/// | pointer motion for five seconds from the load | 1 | 1 |
/// | a hover every 250 ms from the click until six seconds after the load | 5 | 5 |
///
/// So input has to reach the new DataModel while it is deciding, one event is not
/// always enough, and the same events a few seconds late change nothing. In AI
/// Town the world is on screen about a second after the load callback, so the
/// decision sits close to the load and can fall before it. **`INFERRED`**: that
/// the movement controls are chosen once, at spawn, from the input the new
/// DataModel has seen by then, and that a DataModel that has seen none gets the
/// scheme a phone would. The mechanism has not been observed, only its
/// signature. It would also explain why a join from a link tends to escape: a
/// real pointer usually moves while the place loads.
///
/// Cordial's labels were not the cause. Every pointer event carries
/// `SOURCE_MOUSE`/`TOOL_TYPE_MOUSE`, the keyboard goes through
/// `nativePassKeyEvent`, which carries no device at all, and the engine is
/// never asked for an `InputDevice` or a keyboard `Configuration`.
///
/// ## What it sends, and when not to
///
/// A zero-delta hover at the last place the pointer was, through the same
/// native a mouse move uses. With no pointer seen yet, at the window's centre
/// -- but only when the engine was told there is no touchscreen: on a machine
/// with a touchscreen and no mouse, telling the engine one exists would be a
/// stub that lies, and the player there really is on touch. Without the centre
/// a join nobody moves a mouse through (a headless X server, a launch from a
/// script) got no seed at all, and Bee Swarm Simulator's ControlScript then
/// died in `MasterControl.Disable` with its loading screen up for good:
/// 15 of 16 such joins, 0 of 8 once the pointer moved. See [`seed_position`].
///
/// Four a second for the join, which is ten to twelve seconds of events, because
/// the cost of an extra hover is nil and the only schedule that held in every
/// hand-driven join was dense and began early. **The built schedule below has
/// not been run against a join**; it is the hand-driven one, moved into the
/// pump.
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
    /// count. Any change starts a fresh window, and a join moves it twice or
    /// more -- the start, then the load, a second or three later -- so the
    /// window runs from the start to the load plus [`NEW_GAME_SEED_SECONDS`],
    /// and a bump inside a window restarts the schedule rather than doubling it.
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
        // The window is over once the last hover's interval has passed.
        // Without this a tick arriving long afterwards would still find hovers
        // owed.
        if elapsed >= NEW_GAME_SEED_SECONDS * 1000 + NEW_GAME_SEED_INTERVAL_MS {
            return SeedDue::No;
        }
        // One hover per interval elapsed: the first at 0, the next once an
        // interval has passed, and so on. `sent` is how many have gone out, and
        // a late tick owes the one it is on, not the backlog.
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

/// Whether the hovers are sent at all. `CORDIAL_NO_GAME_SEED=1` turns them off
/// at launch and the control socket's `gameseed on|off` flips them while the
/// client runs, because the only way to show the hover is what moves the
/// character is to join with it off and with it on in the same session.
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
    // Not `pass_mouse_move_delta`, which records a seen pointer. The centre is
    // not one: recorded, it made every later join in the session hover at the
    // first window's centre after a resize, and dropped the note above.
    send_mouse_move(x, y, 0.0, 0.0);
    true
}

/// Where the seed hovers: the last pointer seen, else the canvas centre when
/// the engine was told there is no touchscreen, else nowhere.
///
/// The centre is not a guess about a device. With no touchscreen reported the
/// engine has already been told the player has none, a mouse event is the only
/// pointer event this client can deliver, and a join that gets no input at all
/// is left at the phone default that #29 is about. A canvas of no size means no
/// window yet, and a hover there would be at a place that does not exist.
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

    /// The whole policy table, because the interesting cases are the ones
    /// nobody thinks about: a backend that does not know, and a window that is
    /// unfocused but plainly visible on the other monitor.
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
        // Visible is the default, and the case it exists for: a window on the
        // second monitor, not focused, still being watched.
        assert!(keepalive_wanted(Visible, Some(false), Some(true)));
        assert!(!keepalive_wanted(Visible, Some(false), Some(false)));
        // **Focused but reported not visible keeps running.** This asserted
        // the opposite until 2026-09-05, and the opposite is the bug: mutter
        // leaves `SUSPENDED` set on a window that has been uncovered, so the
        // pair happens to a window the user is looking at and the engine sits
        // at its 1.0/s idle throttle until the flag clears. See
        // `keepalive_wanted` for the measurement.
        assert!(
            keepalive_wanted(Visible, Some(true), Some(false)),
            "a focused window is being looked at, whatever a sticky SUSPENDED says"
        );
        // And the throttle still works where it is meant to: minimised reports
        // both, and so does a window on another workspace.
        assert!(!keepalive_wanted(Visible, Some(false), Some(false)));
        // "Not known" is not "not visible". X11 tracks neither and must keep
        // the behaviour it has always had rather than throttling itself.
        assert!(keepalive_wanted(Visible, None, None));
        assert!(keepalive_wanted(Unfocused, None, None));
    }

    fn seed_at(base: std::time::Instant, ms: u64) -> std::time::Instant {
        base + std::time::Duration::from_millis(ms)
    }

    /// Nothing is owed before the engine has announced anything, however long
    /// the client has been up: the seed is for a new DataModel, not for the
    /// Home page.
    #[test]
    fn no_seed_before_any_game_has_started() {
        let base = std::time::Instant::now();
        let mut seed = NewGameSeed::new();
        for ms in [0, 500, 5_000, 60_000] {
            assert_eq!(seed.due(0, seed_at(base, ms)), SeedDue::No);
        }
    }

    /// The first tick after the count moves owes one hover, and only one until
    /// an interval has passed; the pump runs thousands of times a second.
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

    /// One every interval, for the whole window, then nothing for the rest of
    /// the session.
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

    /// A join moves the count twice or more. A second bump restarts the
    /// schedule from itself rather than adding a second set on top, and a
    /// genuinely later game starts a fresh one.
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

    /// A tick that arrives late does not owe the hovers it missed, only the
    /// one it is on: they would all land in the same instant and prove nothing.
    #[test]
    fn a_late_tick_owes_one_hover_not_a_backlog() {
        let base = std::time::Instant::now();
        let mut seed = NewGameSeed::new();
        assert_eq!(seed.due(1, seed_at(base, 0)), SeedDue::First);
        assert_eq!(seed.due(1, seed_at(base, 4_100)), SeedDue::Again);
        assert_eq!(seed.due(1, seed_at(base, 4_101)), SeedDue::No);
    }

    /// With no pointer ever seen, a touchscreen-only seat has nothing honest to
    /// hover and must not be handed a mouse; a seat with no touchscreen (a
    /// headless X server, where nobody moves one) gets the centre, because
    /// without any input its join is left at the phone default.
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

    /// The wiring around [`seed_position`]: what `report_touchscreen` told the
    /// engine decides whether there is a centre hover, and the centre is not
    /// then taken for a pointer somebody moved. The only test that writes
    /// either static, so it cannot race another.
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
