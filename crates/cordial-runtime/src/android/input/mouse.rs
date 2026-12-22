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
/// Only one value here is established: 0 is the left button, because that is
/// what Cordial has always sent and clicking Roblox's interface works. The
/// other two are `INFERRED` from Roblox's own `Enum.UserInputType`, where
/// `MouseButton1`/`2`/`3` are left/right/middle in that order — a zero-based
/// index whose 0 is the left button is that enum minus one. The dex declares
/// the parameter as a bare `I` and strips parameter names, so nothing readable
/// settles it; a human with a mouse does, in one click.
///
/// `None` means Android has a button the GameActivity path can represent but
/// this native interface has no established ordinal for. Getting that wrong is
/// not silent: a side button would act as a primary click rather than doing
/// nothing.
pub fn roblox_mouse_button(android_button: i32) -> Option<i32> {
    match android_button {
        BUTTON_PRIMARY => Some(0),
        BUTTON_SECONDARY => Some(1),
        BUTTON_TERTIARY => Some(2),
        // Android has well-defined back and forward button bits, and the
        // GameActivity path below carries those bits directly. The native
        // interface instead takes a small ordinal whose meaning past middle
        // is not established, so treating either as left would be a false
        // click. Leave that path out until a run establishes its mapping.
        BUTTON_BACK | BUTTON_FORWARD => None,
        _ => None,
    }
}

/// Deliver one **mouse** event through AGDK's `onTouchEventNative`.
///
/// Called `deliver_touch` until the touch path arrived and made the name a
/// liability: this is the pipe a `wl_pointer` or an X11 pointer event takes,
/// and the `MotionEvent` it builds reports `SOURCE_MOUSE`/`TOOL_TYPE_MOUSE`.
/// Fingers go to [`touch_down`](super::touch::touch_down) and friends instead, and reach the same native
/// through [`cordial_linker_sys::game_activity::touch_multi`]. The Android
/// native has one name for both because on a phone the APK's own Java decides
/// which is which before calling it; here that decision is Cordial's, and these
/// two functions are where it is written down.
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
    // `input::mouse` tracing shows the AGDK half of a click as well as the
    // `nativePassMouseButton` half. `android::trace` is the general switch that
    // aborts the engine, so until now the action sequence a held button chord
    // produced could not be read at all.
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

/// The AGDK `MotionEvent`s one mouse button press or release produces, as
/// `(action, button_state, action_button)` in delivery order.
///
/// **`ACTION_DOWN` starts a gesture and `ACTION_UP` ends it, and a second button
/// does neither.** Android reports the first button down as `ACTION_DOWN` then
/// `ACTION_BUTTON_PRESS`, every further button as `ACTION_BUTTON_PRESS` alone,
/// and the last button up as `ACTION_BUTTON_RELEASE` then `ACTION_UP`. Both
/// backends sent the full pair for every button, so a right press under a held
/// left restarted the gesture and the right release ended it while the left was
/// still down -- the engine was told the left button had come up, and nothing
/// more was said about it until the real release. Reported as the left click
/// stopping when the right button is held.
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

/// `NativeInputInterface.nativeGetMainWindowIsMouseLockedCenter()Z`, resolved
/// separately from [`set_input_natives`](super::set_input_natives) because it is the only one of these
/// that Cordial *reads* rather than writes.
pub fn set_mouse_lock_native(native: *mut c_void) {
    GET_MOUSE_LOCKED_CENTER.store(native, std::sync::atomic::Ordering::Relaxed);
}

/// Whether the engine currently wants the pointer locked to the centre of the
/// window — first person, or anything else that turns the camera with the mouse
/// rather than with a cursor.
///
/// `None` means Cordial does not know, and that is a third answer rather than a
/// polite `false`: the native may not be exported by this build, may not be
/// resolvable yet during startup, or may have failed. A caller that treats
/// "unknown" as "no lock wanted" is making the stub lie in the sense AGENTS.md
/// means it; here the caller keeps its own drag-driven lock instead, which is
/// honest about resting on something other than the engine's word.
///
/// **The direction of this call was the hypothesis worth being explicit about,
/// and half of it is now measured.** The native is a getter on
/// `NativeInputInterface` that Cordial had never called, so nothing
/// distinguished "the platform is supposed to poll it" from "the engine calls
/// something else and this is dead" — and a `false` that never changes is what
/// a dead getter and an idle one both look like.
///
/// Two runs on 2026-08-28, `CORDIAL_TRACE_MOUSE=1`, 30 seconds each, identical:
///
/// ```text
/// input: nativeGetMainWindowIsMouseLockedCenter resolved
/// [cordial] nativeGetMainWindowIsMouseLockedCenter() -> false
/// ```
///
/// So it resolves, it is called every pump, it answers, and it does not throw —
/// the `FAILED` latch below never fires and `None` is never returned for that
/// reason. **The dead-getter branch is closed.**
///
/// **And it answers `true`, observed 2026-09-04.** This used to say the true
/// case was unmeasured and that the engine-driven half of pointer capture was
/// `INFERRED` until somebody ran a session in first person. One was: a signed-in
/// profile, a joined experience, the camera scrolled in, on engine
/// 2.736.0.1408 under a nested sway. `pointerlock` went from `engine=false` to
/// `engine=true` on the scroll and Cordial requested the lock in response, and
/// back to false on scrolling out. The engine-driven half is measured now.
///
/// Two things that came out of the same session and are worth having here,
/// because both contradict something this tree believed:
///
/// - **Escape makes the engine stop asking.** It is Roblox's menu key and
///   still reaches the engine, and opening the menu drops the request:
///   `engine=true` before, `engine=false` immediately after, `true` again when
///   a second Escape closes the menu. See
///   `wayland::toggle_pointer_lock_suppression`.
/// - **A right-button press does not make the engine ask.** Held in third
///   person it stayed `engine=false` for the whole drag. mocktail documents
///   the opposite for its build; see `wayland::LOCK_WANTED_BEFORE_RIGHT_DRAG`.
///
/// Called through `call_static_bare_bool`, the same `(JNIEnv*, jclass)` shape
/// every other `NativeInputInterface` native here is called with — see
/// `native/game_activity.cpp`'s `cordial_input_mouse_move`, which passes the
/// class object in exactly this position.
/// The `fakeenginelock` override: 0 off, 1 force false, 2 force true.
///
/// See [`engine_wants_pointer_lock`] for what a reading taken with this set is
/// and is not evidence of.
pub static FAKE_ENGINE_LOCK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

pub fn engine_wants_pointer_lock() -> Option<bool> {
    // **A test seam, and it tests Cordial and not the engine.** 0 is off, 1
    // false, 2 true. Nothing sets it but the `fakeenginelock` control verb,
    // which is only reachable with `CORDIAL_DEV_CONTROL=1`.
    //
    // It exists because the state machine around this answer cannot otherwise
    // be exercised at all. The comment above says why: this getter has never
    // been observed returning true, because that needs first person or shift
    // lock and cannot be had from the home page. The right-drag latch keys
    // entirely off a false-then-true transition, so without a seam the only
    // available evidence for it is reading the code -- which is how it shipped
    // and how its own wedge got in.
    //
    // What a run with this on proves is that Cordial reacts correctly to that
    // transition. That the engine *makes* it stays `INFERRED`, from mocktail's
    // `window_pointer_capture_owner.cc` documenting the same behaviour, and
    // nothing here upgrades that.
    match FAKE_ENGINE_LOCK.load(std::sync::atomic::Ordering::Relaxed) {
        1 => return Some(false),
        2 => return Some(true),
        _ => {}
    }
    let f = GET_MOUSE_LOCKED_CENTER.load(std::sync::atomic::Ordering::Relaxed);
    if f.is_null() {
        return None;
    }
    // A native that throws once will throw every pump, and 20 identical lines a
    // second buries whatever the session was actually about. One line, then
    // never again — and never again also means never *called* again, because
    // the failure was in the call itself.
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

/// Where the pointer was the last time one was reported, so the next report
/// can carry how far it moved. `None` means "no previous position to subtract"
/// — see [`reset_mouse_delta`].
// Motion can arrive at a mouse's full report rate. Keeping the last absolute
// position behind a mutex made every report contend with the control socket's
// keepalive read, despite the two floats fitting in one atomic word. All
// producers still observe a complete pair: `swap` publishes x and y together.
pub(super) const NO_MOUSE_POSITION: u64 = u64::MAX;
/// Where the pointer was, and relative movement not yet sent to the engine.
pub struct MouseMotion {
    last: AtomicU64,
    /// An accelerated relative-motion delta waiting for the absolute position
    /// report it belongs to.
    ///
    /// `zwp_relative_pointer_v1.relative_motion` and `wl_pointer.motion` describe
    /// the same physical movement through two different protocol objects on the
    /// same seat, and nothing in the relative-pointer extension's text says which
    /// one a compositor writes to the wire first — see `relative_pointer_motion`
    /// in `wayland.rs` for what was checked before settling on "unspecified"
    /// rather than guessing an order. Stashing the delta here rather than handing
    /// it straight to the engine is what lets [`pass_mouse_move`] decide, once the
    /// matching absolute position turns up, whether to use it or fall back to the
    /// old arithmetic — see [`resolve_mouse_delta`] for that choice and
    /// [`accumulate_unlocked_delta`]/[`take_pending_unlocked_delta`] for the
    /// producer and consumer either side of it.
    ///
    /// The same packing as `MOUSE_LAST` and the same sentinel, because the trick
    /// — two `f32`s in one atomic word — is about the storage and not about what
    /// the pair means.
    pending: AtomicU64,
    pending_since_ms: AtomicU64,
    /// When `wl_pointer.motion` last arrived, on [`super::looper::clock_ms`] plus
    /// one so that `0` means never.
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

    /// Forget the last reported pointer position, so the next move reports a zero
    /// delta rather than the distance from wherever the pointer was before.
    ///
    /// Called when the pointer enters or leaves the canvas. Without it, a pointer
    /// that left at one edge and came back at the other would report the whole
    /// width of the window as a single movement — and a delta is what turns the
    /// camera, so that is not a cosmetic error but a view that snaps round.
    ///
    /// Deliberately touches only `MOUSE_LAST` and not [`PENDING_UNLOCKED_DELTA`],
    /// even though every call site also wants that one forgotten — see
    /// [`forget_pending_unlocked_delta`], kept separate for exactly the reason its
    /// own doc gives: two statics behind one reset function would coincidentally
    /// couple this function's own test to that one's.
    pub fn reset(&self) {
        self.last.store(NO_MOUSE_POSITION, Ordering::Release);
        self.forget_pending();
    }

    /// Discard any accelerated relative-motion sample waiting for an absolute
    /// position report that is no longer coming.
    ///
    /// Called at every site that also calls [`reset_mouse_delta`] — the pointer
    /// entering or leaving the canvas, and a lock being taken or released — for
    /// the same reason that function exists: a relative-motion sample that
    /// arrived just before the pointer left the canvas, or just before a lock
    /// engaged, describes movement that is about to become meaningless once the
    /// thing it was going to be attached to changes. Carrying it forward would
    /// apply somebody else's movement to whatever happens next, which is the same
    /// "distance from wherever it was before" bug `reset_mouse_delta` already
    /// exists to prevent, arriving through the other producer.
    ///
    /// Kept as a second function rather than folded into `reset_mouse_delta`
    /// itself, even though every current call site wants both: that function has
    /// its own test (`the_first_move_after_the_pointer_arrives_has_no_delta`) built
    /// on the same "one test, not several, because two tests sharing global state
    /// would race" reasoning [`PENDING_UNLOCKED_DELTA`]'s own test relies on, and
    /// folding the two statics behind one call would silently make each test's
    /// `reset_mouse_delta()` call touch the other test's state too — turning two
    /// independent, deliberately single-owner tests back into the exact kind of
    /// shared-global race this file's tests already go out of their way to avoid.
    pub fn forget_pending(&self) {
        self.pending.store(NO_MOUSE_POSITION, Ordering::Release);
        self.pending_since_ms.store(0, Ordering::Release);
    }

    /// Split a new absolute position into itself and the movement since the last
    /// one. Separate from [`pass_mouse_move`] so the arithmetic — specifically the
    /// first-event case — is testable without a loaded engine.
    fn delta(&self, x: f32, y: f32) -> (f32, f32) {
        let previous = self.last.swap(pack_mouse_position(x, y), Ordering::AcqRel);
        if previous == NO_MOUSE_POSITION {
            (0.0, 0.0)
        } else {
            let (px, py) = unpack_mouse_position(previous);
            (x - px, y - py)
        }
    }

    /// Add one accelerated relative-motion sample to what is waiting for the next
    /// absolute position report.
    ///
    /// Called from `relative_pointer_motion` for every `relative_motion` event
    /// that arrives while the pointer is *not* locked — see that function for why
    /// unlocked motion is acted on at all now. Summed rather than overwritten
    /// because a mouse reports at its own rate and `wl_pointer.motion` at the
    /// compositor's; a fast mouse or a slow compositor frame can put several
    /// relative samples between two absolute ones, and overwriting would silently
    /// drop all but the last.
    pub fn accumulate(&self, dx: f32, dy: f32) {
        let previous = self.pending.load(Ordering::Acquire);
        let (px, py) = if previous == NO_MOUSE_POSITION { (0.0, 0.0) } else { unpack_mouse_position(previous) };
        self.pending.store(pack_mouse_position(px + dx, py + dy), Ordering::Release);
        // Start the staleness clock unless this sample is the trailing half of an
        // absolute report that has already gone out. A compositor that writes
        // `wl_pointer.motion` before `relative_motion` (KWin and Mutter do) has had
        // that movement sent through the position-difference fallback already, so
        // flushing its relative twin 8 ms later would send it a second time. The
        // sample still waits for the next absolute report, as it always did. The
        // case the flush exists for, a pointer pinned at a screen edge, produces
        // relative samples with no motion beside them, which do start the clock.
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

    /// Take whatever accelerated delta has accumulated since the last absolute
    /// position report, leaving nothing behind for the one after it.
    ///
    /// `None` means no `relative_motion` event has arrived since the last time
    /// this was called — either this compositor has no
    /// `zwp_relative_pointer_v1`, or (see `relative_pointer_motion`'s ordering
    /// note) the matching one has not been written to the wire yet. Either way,
    /// [`pass_mouse_move`] falls back to the arithmetic difference of absolute
    /// positions, which is what this whole path replaces only when it has
    /// something better to offer.
    fn take_pending(&self) -> Option<(f32, f32)> {
        let previous = self.pending.swap(NO_MOUSE_POSITION, Ordering::AcqRel);
        self.pending_since_ms.store(0, Ordering::Release);
        (previous != NO_MOUSE_POSITION).then(|| unpack_mouse_position(previous))
    }

    /// Flush an unlocked relative-motion delta when no `wl_pointer.motion` has
    /// drained it within `max_age_ms` (for example, when an unlocked pointer is
    /// pinned against a screen edge during camera rotation and `wl_pointer.motion`
    /// stops firing). Leaves `MOUSE_LAST` intact so the next real absolute report
    /// keeps its baseline.
    ///
    /// A sample that trailed a motion is not on the clock at all; see
    /// [`accumulate_unlocked_delta`]. When such a sample is followed by more
    /// relative-only ones, it is flushed with them, which sends that one sample
    /// twice. That is one sample at the moment the pointer reaches the edge.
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

/// Where the pointer last reported itself to the engine, **kept when the
/// pointer leaves the canvas**, unlike [`MOUSE_LAST`].
///
/// `MOUSE_LAST` is cleared by [`reset_mouse_delta`] so that a pointer coming
/// back at the far edge does not report the window's width as one movement.
/// That is right for deltas and wrong for the question [`NewGameSeed`](super::throttle::NewGameSeed) asks,
/// which is "has there ever been a pointer here, and roughly where": a player
/// who clicked Play and then moved off the window still has a mouse.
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

/// Which delta an absolute position report should carry: the desktop's own
/// accelerated relative motion if one arrived for it, or the arithmetic
/// fallback otherwise.
///
/// Pure and separate from [`pass_mouse_move`] so the precedence is testable
/// without a compositor to send either kind of event — the same reason
/// `vulkan.rs`'s `resolve_present_mode` takes its inputs as plain values
/// rather than reading the environment itself.
fn resolve_mouse_delta(pending: Option<(f32, f32)>, from_position_diff: (f32, f32)) -> (f32, f32) {
    pending.unwrap_or(from_position_diff)
}

/// `nativePassMouseMove(F x, F y, F dx, F dy)`.
///
/// The last two arguments used to be sent as constant zeros, which is the
/// likeliest reason the mouse would not turn the camera: an absolute position
/// says where the cursor is, and a camera is rotated by how far it *moved*. The
/// dex declares `(FFFF)V` and strips parameter names, so "the last two are the
/// delta" is `INFERRED` — but it is the shape this file already assumed when it
/// hardcoded zeros, and a real delta is strictly closer to the truth than a
/// value that says the pointer never moves.
///
/// While the pointer is unlocked, `dx`/`dy` prefer the compositor's own
/// accelerated relative motion over the arithmetic difference of two absolute
/// positions — see [`resolve_mouse_delta`] for the precedence and
/// `relative_pointer_motion` in `wayland.rs` for why the two used to disagree
/// only in theory and the maintainer's report says they do not in practice.
/// `mouse_delta` still runs unconditionally: `MOUSE_LAST` has to track the
/// true absolute position regardless of which delta gets sent, because a
/// later report with no matching relative sample falls back to subtracting
/// from it.
pub fn pass_mouse_move(x: f32, y: f32) {
    let from_position_diff = MOUSE_MOTION.delta(x, y);
    let (dx, dy) = resolve_mouse_delta(MOUSE_MOTION.take_pending(), from_position_diff);
    pass_mouse_move_delta(x, y, dx, dy);
}

/// As [`pass_mouse_move`], but with the movement supplied rather than derived
/// from the previous position.
///
/// This is what a captured pointer needs. Under `zwp_pointer_constraints_v1`
/// the cursor stops moving on purpose, so there is no new absolute position to
/// subtract a previous one from — the movement arrives on its own, through
/// `zwp_relative_pointer_v1`, and the absolute pair stays wherever the lock
/// caught it. Subtracting two identical positions would report that the mouse
/// had not moved, which is the same "constant zeros" bug the delta arguments
/// were added to fix, arriving by a different route.
///
/// `MOUSE_LAST` is deliberately left alone: it tracks where the *cursor* is,
/// and while the pointer is locked the cursor is not going anywhere.
pub fn pass_mouse_move_delta(x: f32, y: f32, dx: f32, dy: f32) {
    POINTER_SEEN_AT.store(pack_mouse_position(x, y), Ordering::Release);
    send_mouse_move(x, y, dx, dy);
}

/// When `nativePassMouseMove` last reached the engine, whoever sent it.
///
/// The keepalive's and the new-game seed's hovers count, because the engine's
/// idle throttle answers to the call landing and not to a hand on the mouse
/// (see [`idle_keepalive`](super::throttle::idle_keepalive)).
///
/// Milliseconds on [`super::looper::clock_ms`], plus one so that `0` can mean
/// "never". An atomic rather than a `Mutex<Option<Instant>>` because every mouse
/// move writes it, and the pump reads it on every wakeup.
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
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    let r = unsafe { cordial_linker_sys::game_activity::pass_mouse_move(f, x, y, dx, dy) };
    LAST_MOUSE_MOVE_MS.store(super::looper::clock_ms().saturating_add(1), Ordering::Relaxed);
    if trace_mouse() {
        tracing::trace!(target: "input::mouse", "nativePassMouseMove(x={x}, y={y}, dx={dx}, dy={dy}) -> {r:?}");
    }
}

/// `nativePassMouseButton(F x, F y, Z down, I button)`.
///
/// `android_button` is the `MotionEvent.BUTTON_*` bit the backend decoded;
/// [`roblox_mouse_button`] turns it into this interface's own index.
///
/// Only the primary button used to be delivered here at all, and always as
/// index 0. Roblox turns the camera on a right-button drag, so a client that
/// never reports a right button cannot turn its camera with the mouse however
/// well the rest of the path works.
pub fn pass_mouse_button(x: f32, y: f32, down: bool, android_button: i32) {
    let Some(button) = roblox_mouse_button(android_button) else {
        return;
    };
    let f = PASS_MOUSE_BUTTON.load(std::sync::atomic::Ordering::Relaxed);
    if f.is_null() {
        report_unregistered("nativePassMouseButton");
        return;
    }
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    let r = unsafe { cordial_linker_sys::game_activity::pass_mouse_button(f, x, y, down, button) };
    if trace_mouse() {
        tracing::trace!(target: "input::mouse",
            "nativePassMouseButton(x={x}, y={y}, down={down}, \
             android={android_button}, roblox={button}) -> {r:?}"
        );
    }
}

/// One wheel movement, through both input paths, in detents.
///
/// This is what both backends call, and it is the whole of the scroll wheel:
/// `nativePassMouseWheel` is a real export that Cordial had never called once,
/// which is why scrolling did nothing anywhere in the client. X11 dropped
/// buttons 4-7 on the floor and Wayland's `wl_pointer.axis` handler was an
/// empty function.
///
/// **The unit is the detent** — one notch of a mouse wheel is 1.0 — because
/// that is the one unit both backends can produce honestly. X11 gives it for
/// free (button 4 *is* one notch); Wayland reports a distance instead and
/// `wayland.rs` converts. `MotionEvent.AXIS_VSCROLL` is documented in the same
/// unit, and Roblox's own `MouseWheel` input reports ±1 per notch, so it is
/// also the likeliest thing the third float wants.
///
/// Sign: positive is away from the user, and positive horizontal is to the
/// right, which is what Android documents for the two scroll axes. Whether
/// Roblox agrees is `INFERRED` — nothing readable declares it, and it is one
/// scroll for a human to settle. `CORDIAL_WHEEL_SCALE` is that experiment
/// without a rebuild: it multiplies both axes, so `-1` inverts and `3` makes
/// each notch scroll three.
///
/// `nativePassMouseWheel` takes one float, not two, so horizontal scroll
/// reaches only the AGDK path. `nativePassMousePan(FFFF)` is the plausible
/// home for it and is not driven here, because "plausible" is how this file
/// acquires bugs that take a session to find.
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
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    let passed = (!f.is_null()).then(|| unsafe { cordial_linker_sys::game_activity::pass_mouse_wheel(f, x, y, v) });
    if trace_wheel() {
        // The arguments as the engine receives them, and what the call
        // answered. Which of the two paths ran matters as much as the numbers:
        // "the wheel does nothing" has two quite different causes, and this
        // line tells them apart without a debugger.
        tracing::trace!(target: "input::wheel",
            "nativePassMouseWheel(x={x}, y={y}, delta={v}) -> {passed:?}; \
             AGDK ACTION_SCROLL h={h} v={v} handle={handle}"
        );
    }
}

/// `CORDIAL_WHEEL_SCALE=<f>`, applied to both scroll axes. Negative inverts.
///
/// A knob rather than a constant because neither the sign nor the size of a
/// notch is declared anywhere Cordial can read, and both are a single scroll
/// for a human to check. Rejected values fall back to 1.0 loudly: a silently
/// ignored scale reads as "the wheel still does not work".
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

    /// Two buttons are one gesture. `ACTION_DOWN` for the first, `ACTION_UP` for
    /// the last, a press and a release for each: the sequence Android's own mouse
    /// input produces, and what both backends failed to send.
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
        // The bug this replaces was not a wrong index, it was no index at all:
        // only the primary button was ever delivered, and always as 0. A test
        // that the three are distinct is what stops a future edit collapsing
        // them back into one.
        assert_eq!(roblox_mouse_button(BUTTON_PRIMARY), Some(0));
        assert_eq!(roblox_mouse_button(BUTTON_SECONDARY), Some(1));
        assert_eq!(roblox_mouse_button(BUTTON_TERTIARY), Some(2));
        assert_eq!(roblox_mouse_button(BUTTON_BACK), None);
        assert_eq!(roblox_mouse_button(BUTTON_FORWARD), None);
    }

    #[test]
    fn the_first_move_after_the_pointer_arrives_has_no_delta() {
        let motion = MouseMotion::new();
        // One test rather than several, because `mouse_delta` reads and writes
        // a process-wide last-position and Rust runs tests in parallel threads
        // — two tests sharing it would race and fail intermittently, which is
        // worse than no test.
        //
        // The case that matters is the first one. A pointer that re-enters the
        // canvas at the far side must not report the width of the window as a
        // single movement: a delta is what turns the camera, so that would
        // snap the view round rather than merely be slightly wrong.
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
        // `resolve_mouse_delta` is the whole of the precedence, and it wants no
        // global state at all — the same reason `resolve_present_mode` takes
        // plain values instead of reading the environment.
        assert_eq!(resolve_mouse_delta(Some((5.0, -2.0)), (1.0, 1.0)), (5.0, -2.0));
        assert_eq!(resolve_mouse_delta(None, (1.0, 1.0)), (1.0, 1.0));
    }

    #[test]
    fn pending_unlocked_delta_sums_until_taken_and_then_is_gone() {
        let motion = MouseMotion::new();
        // One test rather than several, for the reason given above
        // `mouse_delta`'s own test: `PENDING_UNLOCKED_DELTA` is process-wide,
        // and parallel tests sharing it would race.
        //
        // A fast mouse can put several `relative_motion` samples between two
        // `wl_pointer.motion` reports — that is what `accumulate_unlocked_delta`
        // is for, and summing rather than overwriting is the property this
        // checks. Taking it has to both return the sum and clear it, or the
        // next absolute position would reapply movement that was already sent.
        motion.forget_pending();
        assert_eq!(motion.take_pending(), None, "nothing accumulated yet");
        motion.accumulate(2.0, -1.0);
        motion.accumulate(1.5, 0.5);
        assert_eq!(motion.take_pending(), Some((3.5, -0.5)));
        assert_eq!(motion.take_pending(), None, "taking drains it");
        // A lock or a canvas transition invalidates whatever was waiting, the
        // same way `reset_mouse_delta` invalidates `MOUSE_LAST` — see
        // `forget_pending_unlocked_delta`'s own comment for why carrying it
        // forward would be the bug that function exists to prevent, arriving
        // through the other producer.
        motion.accumulate(9.0, 9.0);
        motion.forget_pending();
        assert_eq!(motion.take_pending(), None, "reset discards a pending sample");
    }

    /// Characterises a gap `relative_pointer_motion`'s own comment on
    /// ordering used to undersell, calling the residual case "a smear of at
    /// most one report and not a double count". That is only true if a
    /// relative sample never arrives after its *own* physical sample's
    /// absolute report has already been drained. This test is the case where
    /// it does: sample A's absolute report goes out first, using the
    /// arithmetic fallback because nothing has accumulated yet, and only then
    /// does A's own `relative_motion` turn up and accumulate. The next
    /// absolute report, for an unrelated sample B, then drains *A*'s leftover
    /// delta instead of computing its own — A's movement is sent twice and
    /// B's is not sent at all, which is a double count and a drop on that one
    /// pair of reports, not a harmless one-report delay.
    ///
    /// One test, not several, for the reason this file's other
    /// `PENDING_UNLOCKED_DELTA`/`MOUSE_LAST` tests already give: both are
    /// process-wide statics and parallel tests sharing them would race.
    ///
    /// This does not establish that any real compositor delivers events in
    /// this order for consecutive samples — see this test's own name being
    /// cited from `relative_pointer_motion`'s comment in `wayland.rs`, and
    /// `docs/analysis/log-platform.md`'s "Ordering was checked rather than assumed" section,
    /// both of which mark that question `INFERRED` rather than observed. What
    /// this test does establish is that the code does not defend against it
    /// if it happens.
    #[test]
    fn a_relative_sample_delivered_after_its_own_absolute_report_corrupts_the_next_one() {
        let motion = MouseMotion::new();
        motion.forget_pending();
        motion.reset();

        // Sample A's absolute report: first-ever position, so the fallback is
        // (0, 0) regardless — nothing to corrupt yet, but it establishes
        // `MOUSE_LAST` for B's diff below.
        let from_diff_a = motion.delta(10.0, 10.0);
        let (dx_a, dy_a) = resolve_mouse_delta(motion.take_pending(), from_diff_a);
        assert_eq!((dx_a, dy_a), (0.0, 0.0), "first report has nothing to diff against");

        // A's own relative sample, arriving late — after A's absolute report
        // already went out and was resolved above.
        motion.accumulate(4.0, -2.0);

        // Sample B's absolute report. The true movement since A was
        // (12.0, 8.0); `resolve_mouse_delta` computes that correctly as the
        // fallback, but prefers the stale accumulated value unconditionally.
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
