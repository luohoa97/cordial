//! Mouse buttons, motion, the wheel and the engine's pointer lock.

use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use super::keyboard::KEYS_HELD_COUNT;
use super::trace::{no_agdk_touch, trace_mouse, trace_wheel};
use super::{
    report_unregistered, ACTION_BUTTON_PRESS, ACTION_BUTTON_RELEASE, ACTION_DOWN, ACTION_HOVER_MOVE, ACTION_MOVE,
    ACTION_UP, BUTTON_BACK, BUTTON_FORWARD, BUTTON_PRIMARY, BUTTON_SECONDARY, BUTTON_TERTIARY, GET_MOUSE_LOCKED_CENTER,
    PASS_MOUSE_BUTTON, PASS_MOUSE_MOVE, PASS_MOUSE_WHEEL,
};

/// `nativePassMouseButton`'s own button index, which is not Android's bitmask.
///
/// 0 for the left button is established: clicking Roblox's interface works. The other
/// two are `INFERRED` from Roblox's `Enum.UserInputType`, where `MouseButton1`/`2`/`3`
/// are left, right and middle.
///
/// `None` is a button the GameActivity path can represent and this interface has no
/// established ordinal for. A wrong one would not be silent: a side button would act as
/// a primary click.
pub fn roblox_mouse_button(android_button: i32) -> Option<i32> {
    match android_button {
        BUTTON_PRIMARY => Some(0),
        BUTTON_SECONDARY => Some(1),
        BUTTON_TERTIARY => Some(2),
        BUTTON_BACK | BUTTON_FORWARD => None,
        _ => None,
    }
}

/// Deliver one mouse event through AGDK's `onTouchEventNative`.
///
/// The `MotionEvent` it builds reports `SOURCE_MOUSE`/`TOOL_TYPE_MOUSE`. Fingers go to
/// [`touch_down`](super::touch::touch_down) and friends, and reach the same native
/// through [`cordial_linker_sys::game_activity::touch_multi`]. On a phone the APK's own
/// Java decides which is which; here these two functions do.
#[allow(clippy::too_many_arguments)]
pub fn deliver_mouse(
    handle: i64,
    action: i32,
    x: f32,
    y: f32,
    button_state: i32,
    action_button: i32,
    event_time_ms: i64,
    down_time_ms: i64,
) {
    if no_agdk_touch() {
        return;
    }
    // The AGDK half of a click, beside the `nativePassMouseButton` half.
    // `android::trace` aborts the engine.
    if trace_mouse() && action != ACTION_MOVE && action != ACTION_HOVER_MOVE {
        tracing::trace!(target: "input::mouse",
            "onTouchEventNative(action={action}, buttons={button_state}, \
             action_button={action_button})"
        );
    }
    match cordial_linker_sys::game_activity::touch(
        handle,
        action,
        x,
        y,
        button_state,
        action_button,
        event_time_ms,
        down_time_ms,
    ) {
        Ok(Some(consumed)) => super::trace(format_args!("onTouchEventNative(action={action}) -> {consumed}")),
        Ok(None) => report_unregistered("onTouchEventNative"),
        Err(e) => super::trace(format_args!("onTouchEventNative(action={action}) failed: {e}")),
    }
}

/// The AGDK `MotionEvent`s one mouse button press or release produces, as `(action,
/// button_state, action_button)` in delivery order.
///
/// `ACTION_DOWN` starts a gesture and `ACTION_UP` ends it, and a second button does
/// neither. Sending the full pair for every button tells the engine a held left button
/// came up when the right one is released.
///
/// `held_before` is the mask before this change; `button` is the one changing.
pub fn mouse_button_events(press: bool, held_before: i32, button: i32) -> Vec<(i32, i32, i32)> {
    if press {
        let after = held_before | button;
        let mut out = Vec::with_capacity(2);
        if held_before == 0 {
            out.push((ACTION_DOWN, after, 0));
        }
        out.push((ACTION_BUTTON_PRESS, after, button));
        out
    } else {
        let after = held_before & !button;
        let mut out = vec![(ACTION_BUTTON_RELEASE, after, button)];
        if after == 0 {
            out.push((ACTION_UP, after, 0));
        }
        out
    }
}

/// Deliver [`mouse_button_events`] for one button, through AGDK.
#[allow(clippy::too_many_arguments)]
pub fn deliver_mouse_button(
    handle: i64,
    press: bool,
    held_before: i32,
    button: i32,
    x: f32,
    y: f32,
    event_time_ms: i64,
    down_time_ms: i64,
) {
    for (action, state, action_button) in mouse_button_events(press, held_before, button) {
        deliver_mouse(handle, action, x, y, state, action_button, event_time_ms, down_time_ms);
    }
}

/// Deliver one AGDK wheel event as `ACTION_SCROLL` with the scroll axes filled.
///
/// Private, and reached only through [`wheel`], so that the sign and scale
/// policy cannot be applied to one of the two wheel paths and not the other.
fn deliver_scroll(handle: i64, x: f32, y: f32, hscroll: f32, vscroll: f32, event_time_ms: i64) {
    if no_agdk_touch() {
        return;
    }
    match cordial_linker_sys::game_activity::scroll(handle, x, y, hscroll, vscroll, event_time_ms) {
        Ok(Some(consumed)) => {
            super::trace(format_args!("onTouchEventNative(ACTION_SCROLL h={hscroll} v={vscroll}) -> {consumed}"))
        }
        Ok(None) => report_unregistered("onTouchEventNative"),
        Err(e) => super::trace(format_args!("onTouchEventNative(ACTION_SCROLL) failed: {e}")),
    }
}

/// `NativeInputInterface.nativeGetMainWindowIsMouseLockedCenter()Z`, resolved apart
/// from [`set_input_natives`](super::set_input_natives) because it is the only one
/// Cordial reads.
pub fn set_mouse_lock_native(native: *mut c_void) {
    GET_MOUSE_LOCKED_CENTER.store(native, std::sync::atomic::Ordering::Relaxed);
}

/// The `fakeenginelock` override: 0 off, 1 force false, 2 force true.
///
/// A test seam. Only the `fakeenginelock` control verb sets it, and a run with it on
/// tests Cordial's reaction to the engine's answer, not the engine.
pub static FAKE_ENGINE_LOCK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

/// Whether the engine currently wants the pointer locked to the centre of the
/// window: first person, shift lock, or anything else that turns the camera with
/// the mouse rather than with a cursor.
///
/// `None` means Cordial does not know: the native is not exported, is not resolved
/// yet, or has failed. It is not a polite `false`. What the engine was seen to
/// answer, and when, is in ADR-080.
pub fn engine_wants_pointer_lock() -> Option<bool> {
    match FAKE_ENGINE_LOCK.load(std::sync::atomic::Ordering::Relaxed) {
        1 => return Some(false),
        2 => return Some(true),
        _ => {}
    }
    let f = GET_MOUSE_LOCKED_CENTER.load(std::sync::atomic::Ordering::Relaxed);
    if f.is_null() {
        return None;
    }
    // A native that throws once will throw every pump, so it is reported once and never
    // called again.
    static FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if FAILED.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    match unsafe {
        cordial_linker_sys::game_activity::call_static_bare_bool(f, "com/roblox/engine/jni/NativeInputInterface")
    } {
        Ok(v) => {
            if trace_mouse() {
                static LAST: Mutex<Option<bool>> = Mutex::new(None);
                let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
                if *last != Some(v) {
                    *last = Some(v);
                    tracing::trace!(target: "input::mouse", "nativeGetMainWindowIsMouseLockedCenter() -> {v}");
                }
            }
            Some(v)
        }
        Err(e) => {
            FAILED.store(true, std::sync::atomic::Ordering::Relaxed);
            tracing::warn!(
                target: "input::mouse",
                "nativeGetMainWindowIsMouseLockedCenter() failed ({e}); \
                 not asking again this session. Pointer capture now depends on the \
                 mouse button alone."
            );
            None
        }
    }
}

/// "No position", or "no movement waiting", where two `f32`s share one atomic word.
pub(super) const NO_MOUSE_POSITION: u64 = u64::MAX;
/// Where the pointer was, and relative movement not yet sent to the engine.
///
/// Pairs of floats are packed into one word, so a reader never sees half of one and the
/// hottest input path takes no lock.
pub struct MouseMotion {
    /// The last position reported, for the next report to be measured from.
    last: AtomicU64,
    /// Accelerated relative motion waiting for the absolute report it belongs to. The
    /// two are separate events for one physical movement, in no guaranteed order; see
    /// `relative_pointer_motion`.
    pending: AtomicU64,
    /// When `pending` started waiting, or 0. A sample trailing its own motion does not start
    /// it; see [`Self::accumulate`].
    pending_since_ms: AtomicU64,
    /// When `wl_pointer.motion` last arrived, on [`super::looper::clock_ms`] plus one
    /// so that `0` means never.
    last_motion_ms: AtomicU64,
}

pub static MOUSE_MOTION: MouseMotion = MouseMotion::new();

impl MouseMotion {
    const fn new() -> Self {
        MouseMotion {
            last: AtomicU64::new(NO_MOUSE_POSITION),
            pending: AtomicU64::new(NO_MOUSE_POSITION),
            pending_since_ms: AtomicU64::new(0),
            last_motion_ms: AtomicU64::new(0),
        }
    }

    pub(super) fn last_position(&self) -> Option<(f32, f32)> {
        let position = self.last.load(Ordering::Acquire);
        (position != NO_MOUSE_POSITION).then(|| unpack_mouse_position(position))
    }

    /// Forget where the pointer was and any movement still waiting. For when the
    /// pointer enters or leaves the canvas and when a lock is taken or released.
    ///
    /// Without it the next move would carry the distance from the old position, and a
    /// delta is what turns the camera, so the view would snap round.
    pub fn reset(&self) {
        self.last.store(NO_MOUSE_POSITION, Ordering::Release);
        self.forget_pending();
    }

    /// Discard relative motion waiting for an absolute report that is no longer coming.
    pub fn forget_pending(&self) {
        self.pending.store(NO_MOUSE_POSITION, Ordering::Release);
        self.pending_since_ms.store(0, Ordering::Release);
    }

    /// The movement since the last absolute position, which `x, y` replaces.
    fn delta(&self, x: f32, y: f32) -> (f32, f32) {
        let previous = self.last.swap(pack_mouse_position(x, y), Ordering::AcqRel);
        if previous == NO_MOUSE_POSITION {
            (0.0, 0.0)
        } else {
            let (px, py) = unpack_mouse_position(previous);
            (x - px, y - py)
        }
    }

    /// Add one accelerated relative sample to what is waiting for the next absolute
    /// report.
    ///
    /// Summed, because a fast mouse can put several samples between two absolute
    /// reports.
    pub fn accumulate(&self, dx: f32, dy: f32) {
        let previous = self.pending.load(Ordering::Acquire);
        let (px, py) = if previous == NO_MOUSE_POSITION { (0.0, 0.0) } else { unpack_mouse_position(previous) };
        self.pending.store(pack_mouse_position(px + dx, py + dy), Ordering::Release);
        // Start the staleness clock unless this sample trails an absolute report that
        // has already gone out. KWin and Mutter write `wl_pointer.motion` first, so
        // that movement has been sent, and flushing its relative twin would send it
        // twice. A pointer pinned at a screen edge gives relative samples with no
        // motion beside them, which do start it.
        let now_ms = super::looper::clock_ms().saturating_add(1);
        let trails = relative_trails_motion(self.last_motion_ms.load(Ordering::Relaxed), now_ms);
        if self.pending_since_ms.load(Ordering::Acquire) == 0 && !trails {
            self.pending_since_ms.store(now_ms, Ordering::Release);
        }
    }

    /// Record a `wl_pointer.motion`, whatever becomes of it afterwards.
    pub fn note_motion(&self) {
        self.last_motion_ms.store(super::looper::clock_ms().saturating_add(1), Ordering::Relaxed);
    }

    /// Take what has accumulated since the last absolute report. `None` means no
    /// relative sample has arrived, and the caller falls back to the difference of two
    /// positions.
    fn take_pending(&self) -> Option<(f32, f32)> {
        let previous = self.pending.swap(NO_MOUSE_POSITION, Ordering::AcqRel);
        self.pending_since_ms.store(0, Ordering::Release);
        (previous != NO_MOUSE_POSITION).then(|| unpack_mouse_position(previous))
    }

    /// Send relative motion that no `wl_pointer.motion` has drained within
    /// `max_age_ms`, as when an unlocked pointer is pinned against a screen edge.
    /// Leaves the last position alone, so the next absolute report keeps its baseline.
    ///
    /// If a sample that trailed a motion is followed by relative-only ones it is
    /// flushed with them, which sends that one sample twice.
    pub fn flush_stale(&self, x: f32, y: f32, max_age_ms: u64) -> bool {
        let since_ms = self.pending_since_ms.load(Ordering::Acquire);
        let now_ms = super::looper::clock_ms().saturating_add(1);
        if !stale_unlocked_delta_due(since_ms, now_ms, max_age_ms) {
            return false;
        }
        let Some((dx, dy)) = self.take_pending() else {
            return false;
        };
        pass_mouse_move_delta(x, y, dx, dy);
        true
    }
}

fn pack_mouse_position(x: f32, y: f32) -> u64 {
    ((x.to_bits() as u64) << 32) | y.to_bits() as u64
}

fn unpack_mouse_position(position: u64) -> (f32, f32) {
    (f32::from_bits((position >> 32) as u32), f32::from_bits(position as u32))
}

/// Where the pointer last reported itself to the engine, kept when it leaves the
/// canvas, unlike [`MouseMotion`]'s.
///
/// [`NewGameSeed`](super::throttle::NewGameSeed) asks whether there has ever been a
/// pointer here and roughly where. A player who clicked Play and moved off the window
/// still has a mouse.
pub(super) static POINTER_SEEN_AT: AtomicU64 = AtomicU64::new(NO_MOUSE_POSITION);

pub(super) fn pointer_seen_at() -> Option<(f32, f32)> {
    let position = POINTER_SEEN_AT.load(Ordering::Acquire);
    (position != NO_MOUSE_POSITION).then(|| unpack_mouse_position(position))
}

/// How close to a `wl_pointer.motion` a `relative_motion` has to land to count
/// as the same physical sample. Both are written in one compositor frame and
/// read in one dispatch, so a millisecond of clock resolution plus one of slack.
const TRAILING_WINDOW_MS: u64 = 2;

fn relative_trails_motion(motion_ms: u64, now_ms: u64) -> bool {
    motion_ms != 0 && now_ms.saturating_sub(motion_ms) <= TRAILING_WINDOW_MS
}

fn stale_unlocked_delta_due(since_ms: u64, now_ms: u64, max_age_ms: u64) -> bool {
    since_ms != 0 && now_ms.saturating_sub(since_ms) >= max_age_ms
}

/// Which delta an absolute report carries: the desktop's own accelerated motion if any
/// arrived for it, or the difference of two positions.
fn resolve_mouse_delta(pending: Option<(f32, f32)>, from_position_diff: (f32, f32)) -> (f32, f32) {
    pending.unwrap_or(from_position_diff)
}

/// `nativePassMouseMove(F x, F y, F dx, F dy)`.
///
/// `INFERRED` that the last two are the delta: the dex declares `(FFFF)V` and strips
/// the names.
///
/// The position is recorded whichever delta is sent, because a later report with no
/// relative sample subtracts from it.
pub fn pass_mouse_move(x: f32, y: f32) {
    let from_position_diff = MOUSE_MOTION.delta(x, y);
    let (dx, dy) = resolve_mouse_delta(MOUSE_MOTION.take_pending(), from_position_diff);
    pass_mouse_move_delta(x, y, dx, dy);
}

/// As [`pass_mouse_move`], but with the movement supplied rather than derived. For a
/// captured pointer, whose position does not change.
///
/// The last position is left alone: it tracks where the cursor is, and a locked cursor
/// is not going anywhere.
pub fn pass_mouse_move_delta(x: f32, y: f32, dx: f32, dy: f32) {
    POINTER_SEEN_AT.store(pack_mouse_position(x, y), Ordering::Release);
    send_mouse_move(x, y, dx, dy);
}

/// When `nativePassMouseMove` last reached the engine, whoever sent it: the engine's
/// idle throttle answers to the call landing and not to a hand on the mouse.
///
/// Milliseconds on [`super::looper::clock_ms`], plus one so that `0` can mean "never".
static LAST_MOUSE_MOVE_MS: AtomicU64 = AtomicU64::new(0);

/// Whether the player has moved the mouse within `window`, or is holding a key.
pub fn recently_active(window: std::time::Duration) -> bool {
    KEYS_HELD_COUNT.load(Ordering::Acquire) > 0 || since_last_mouse_move().is_some_and(|since| since < window)
}

/// How long since the engine was last sent a mouse move, or `None` if it never
/// has been.
pub fn since_last_mouse_move() -> Option<std::time::Duration> {
    let last = LAST_MOUSE_MOVE_MS.load(Ordering::Relaxed);
    (last != 0).then(|| {
        let now = super::looper::clock_ms().saturating_add(1);
        std::time::Duration::from_millis(now.saturating_sub(last))
    })
}

/// The native call alone, for the one caller whose position is not a pointer
/// anybody saw: `throttle::seed_pointer_on`'s window centre.
pub(super) fn send_mouse_move(x: f32, y: f32, dx: f32, dy: f32) {
    let f = PASS_MOUSE_MOVE.load(std::sync::atomic::Ordering::Relaxed);
    if f.is_null() {
        report_unregistered("nativePassMouseMove");
        return;
    }
    let [x, y, dx, dy] = [x, y, dx, dy].map(crate::android::px_to_dp);
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    let r = unsafe { cordial_linker_sys::game_activity::pass_mouse_move(f, x, y, dx, dy) };
    LAST_MOUSE_MOVE_MS.store(super::looper::clock_ms().saturating_add(1), Ordering::Relaxed);
    if trace_mouse() {
        tracing::trace!(target: "input::mouse", "nativePassMouseMove(x={x}, y={y}, dx={dx}, dy={dy}) -> {r:?}");
    }
}

/// `nativePassMouseButton(F x, F y, Z down, I button)`.
///
/// `android_button` is the `MotionEvent.BUTTON_*` bit the backend decoded.
pub fn pass_mouse_button(x: f32, y: f32, down: bool, android_button: i32) {
    let Some(button) = roblox_mouse_button(android_button) else {
        return;
    };
    let f = PASS_MOUSE_BUTTON.load(std::sync::atomic::Ordering::Relaxed);
    if f.is_null() {
        report_unregistered("nativePassMouseButton");
        return;
    }
    let [x, y] = [x, y].map(crate::android::px_to_dp);
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    let r = unsafe { cordial_linker_sys::game_activity::pass_mouse_button(f, x, y, down, button) };
    if trace_mouse() {
        tracing::trace!(target: "input::mouse",
            "nativePassMouseButton(x={x}, y={y}, down={down}, \
             android={android_button}, roblox={button}) -> {r:?}"
        );
    }
}

/// One wheel movement, through both input paths, in detents: one notch of a mouse wheel
/// is 1.0. X11 reports that directly and Wayland's distance is converted to it.
///
/// Positive is away from the user and to the right, as Android documents. Whether
/// Roblox agrees is `INFERRED`; `CORDIAL_WHEEL_SCALE` multiplies both axes, so `-1`
/// inverts.
///
/// `nativePassMouseWheel` takes one float, so horizontal scroll reaches only the AGDK
/// path.
pub fn wheel(handle: i64, x: f32, y: f32, hscroll: f32, vscroll: f32, event_time_ms: i64) {
    let scale = wheel_scale();
    let (h, v) = (hscroll * scale, vscroll * scale);
    if handle != 0 {
        deliver_scroll(handle, x, y, h, v, event_time_ms);
    }
    let f = PASS_MOUSE_WHEEL.load(std::sync::atomic::Ordering::Relaxed);
    if f.is_null() {
        report_unregistered("nativePassMouseWheel");
    }
    let [x, y] = [x, y].map(crate::android::px_to_dp);
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    let passed = (!f.is_null()).then(|| unsafe { cordial_linker_sys::game_activity::pass_mouse_wheel(f, x, y, v) });
    if trace_wheel() {
        // Which of the two paths ran matters as much as the numbers.
        tracing::trace!(target: "input::wheel",
            "nativePassMouseWheel(x={x}, y={y}, delta={v}) -> {passed:?}; \
             AGDK ACTION_SCROLL h={h} v={v} handle={handle}"
        );
    }
}

/// `CORDIAL_WHEEL_SCALE=<f>`, applied to both scroll axes. A rejected value is
/// reported, because a silently ignored one reads as "the wheel still does not work".
fn wheel_scale() -> f32 {
    static SCALE: OnceLock<f32> = OnceLock::new();
    *SCALE.get_or_init(|| {
        let Some(v) = std::env::var_os("CORDIAL_WHEEL_SCALE") else {
            return 1.0;
        };
        match v.to_string_lossy().trim().parse::<f32>() {
            Ok(f) if f.is_finite() && f != 0.0 => f,
            _ => {
                tracing::warn!(
                    target: "input::wheel",
                    "CORDIAL_WHEEL_SCALE={} is not a non-zero number; using 1.0",
                    v.to_string_lossy()
                );
                1.0
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two buttons are one gesture, as Android's own mouse input reports it.
    #[test]
    fn a_second_mouse_button_neither_starts_nor_ends_the_gesture() {
        use super::{
            mouse_button_events as ev, ACTION_BUTTON_PRESS as PRESS, ACTION_BUTTON_RELEASE as RELEASE,
            ACTION_DOWN as DOWN, ACTION_UP as UP, BUTTON_PRIMARY as L, BUTTON_SECONDARY as R,
        };
        // Left down, right down, right up, left up.
        assert_eq!(ev(true, 0, L), vec![(DOWN, L, 0), (PRESS, L, L)]);
        assert_eq!(ev(true, L, R), vec![(PRESS, L | R, R)], "no second ACTION_DOWN");
        assert_eq!(ev(false, L | R, R), vec![(RELEASE, L, R)], "no ACTION_UP while left is down");
        assert_eq!(ev(false, L, L), vec![(RELEASE, 0, L), (UP, 0, 0)]);
        // The other order, and a release of the first button before the second.
        assert_eq!(ev(false, L | R, L), vec![(RELEASE, R, L)]);
        assert_eq!(ev(false, R, R), vec![(RELEASE, 0, R), (UP, 0, 0)]);
    }

    #[test]
    fn every_mouse_button_maps_to_its_own_index() {
        // Distinct, so that a future edit cannot collapse them into one.
        assert_eq!(roblox_mouse_button(BUTTON_PRIMARY), Some(0));
        assert_eq!(roblox_mouse_button(BUTTON_SECONDARY), Some(1));
        assert_eq!(roblox_mouse_button(BUTTON_TERTIARY), Some(2));
        assert_eq!(roblox_mouse_button(BUTTON_BACK), None);
        assert_eq!(roblox_mouse_button(BUTTON_FORWARD), None);
    }

    #[test]
    fn the_first_move_after_the_pointer_arrives_has_no_delta() {
        let motion = MouseMotion::new();
        // A pointer that re-enters at the far side must not report the width of the
        // window as a movement.
        motion.reset();
        assert_eq!(motion.delta(100.0, 50.0), (0.0, 0.0));
        assert_eq!(motion.delta(103.0, 47.0), (3.0, -3.0));
        assert_eq!(motion.delta(103.0, 47.0), (0.0, 0.0));
        motion.reset();
        assert_eq!(motion.delta(900.0, 47.0), (0.0, 0.0));
        motion.reset();
    }

    #[test]
    fn unaccelerated_diff_is_only_a_fallback_for_a_relative_sample() {
        assert_eq!(resolve_mouse_delta(Some((5.0, -2.0)), (1.0, 1.0)), (5.0, -2.0));
        assert_eq!(resolve_mouse_delta(None, (1.0, 1.0)), (1.0, 1.0));
    }

    #[test]
    fn pending_unlocked_delta_sums_until_taken_and_then_is_gone() {
        let motion = MouseMotion::new();
        // Overwriting instead of summing would drop movement; not clearing would send
        // it twice.
        motion.forget_pending();
        assert_eq!(motion.take_pending(), None, "nothing accumulated yet");
        motion.accumulate(2.0, -1.0);
        motion.accumulate(1.5, 0.5);
        assert_eq!(motion.take_pending(), Some((3.5, -0.5)));
        assert_eq!(motion.take_pending(), None, "taking drains it");
        motion.accumulate(9.0, 9.0);
        motion.forget_pending();
        assert_eq!(motion.take_pending(), None, "reset discards a pending sample");
    }

    /// Records a gap the code does not defend against: a relative sample that arrives
    /// after its own absolute report. The next report then carries that sample's
    /// movement in place of its own. `INFERRED` that no compositor varies the order
    /// from sample to sample, which is when movement would be lost.
    #[test]
    fn a_relative_sample_delivered_after_its_own_absolute_report_corrupts_the_next_one() {
        let motion = MouseMotion::new();
        motion.forget_pending();
        motion.reset();

        let from_diff_a = motion.delta(10.0, 10.0);
        let (dx_a, dy_a) = resolve_mouse_delta(motion.take_pending(), from_diff_a);
        assert_eq!((dx_a, dy_a), (0.0, 0.0), "first report has nothing to diff against");

        // A's own relative sample, arriving late.
        motion.accumulate(4.0, -2.0);

        let from_diff_b = motion.delta(22.0, 18.0);
        assert_eq!(from_diff_b, (12.0, 8.0), "B's own true movement, computed correctly");
        let (dx_b, dy_b) = resolve_mouse_delta(motion.take_pending(), from_diff_b);
        assert_eq!(
            (dx_b, dy_b),
            (4.0, -2.0),
            "B is sent A's leftover delta instead of its own — the gap this test records"
        );

        motion.forget_pending();
        motion.reset();
    }

    #[test]
    fn a_relative_sample_beside_its_motion_does_not_start_the_flush_clock() {
        // Same frame, either side of a millisecond boundary.
        assert!(relative_trails_motion(100, 100));
        assert!(relative_trails_motion(100, 102));
        // A relative sample with no motion near it: the pinned-at-the-edge case.
        assert!(!relative_trails_motion(100, 103));
        assert!(!relative_trails_motion(100, 150));
        // No motion has ever arrived.
        assert!(!relative_trails_motion(0, 5));
    }

    #[test]
    fn stale_unlocked_delta_triggers_only_after_max_age() {
        assert!(!super::stale_unlocked_delta_due(0, 100, 8));
        assert!(!super::stale_unlocked_delta_due(100, 105, 8));
        assert!(super::stale_unlocked_delta_due(100, 108, 8));
        assert!(super::stale_unlocked_delta_due(100, 150, 8));
    }
}
