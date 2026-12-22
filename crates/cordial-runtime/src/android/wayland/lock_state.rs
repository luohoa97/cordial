//! What Cordial knows about the pointer lock and a camera drag held under it.
//!
//! The fields of [`PointerLock`] are private, so every write to them is in this file.
//! They are all written on the thread that pumps the window; the control socket's
//! thread reads some of them for `pointerlock`. Who touches what:
//! `docs/analysis/pointer-lock-state.md`.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};

use super::current;
use super::drag_hold::DragHold;
use super::pointer::pointer_event_is_the_engines;

pub(super) static LOCK: PointerLock = PointerLock::new();

pub(super) struct PointerLock {
    /// Whether the compositor has answered a lock request with `locked`.
    ///
    /// Not the same as `requested`: the compositor may decline, and then says nothing.
    /// Treating the request as the fact would wait for relative motion that never
    /// comes.
    active: AtomicBool,
    /// Whether Cordial has asked for the lock and not given it back.
    ///
    /// This is Cordial's decision, and `active` is the compositor's. A headless sway
    /// never confirms a lock, so a test of Cordial's decisions has to read this one.
    requested: AtomicBool,
    /// Whether the pointer is over the engine's canvas and not the rest of the window.
    ///
    /// Cordial's `wl_pointer` shares the seat with GDK's, so it also gets events aimed
    /// at the header bar. Without this the engine reacts to a click on the close
    /// button.
    on_canvas: AtomicBool,
    /// The engine holds the lock (shift lock or first person), not a right-button drag,
    /// so its pointer is kept at the canvas centre. Only ever set where the toplevel is
    /// the constrained surface; see `engine_owns_lock`.
    ///
    /// That recentring while locked puts the cursor back at the centre on release is
    /// shown on KWin and `INFERRED` on Hyprland.
    engine_owns: AtomicBool,
    /// Whether the lock has moved to the surface `constrain_toplevel` did not start
    /// with. Only Hyprland sets it; see
    /// [`WaylandWindow::lock_wants_the_other_surface`](super::WaylandWindow::lock_wants_the_other_surface).
    surface_switched: AtomicBool,
    /// Whether any lock has been confirmed this run.
    surface_proven: AtomicBool,
    /// A copy of `WaylandWindow::pointer_buttons`, for `pointer_lock_report`.
    buttons: AtomicI32,
    /// Whether the engine already wanted the pointer before the right button went down.
    ///
    /// mocktail's `src/window/window_pointer_capture_owner.cc` records that the engine
    /// starts asking as soon as it sees the right button, so its `true` outlives the
    /// drag and would keep the pointer captured. The state machine in `right_pressed`,
    /// `right_released` and `ignores_engine` is adapted from it (Apache-2.0; the state
    /// machine, not the code). The premise did not reproduce in the one session that
    /// looked for it; ADR-080 says why it is kept.
    wanted_before_drag: AtomicBool,
    /// Shift went down during a right drag. That engages shift lock, which must survive
    /// the button coming up.
    shift_in_drag: AtomicBool,
    /// Set when a right drag that was only a drag ends. The engine's answer is
    /// disregarded until it reads false once.
    awaiting_engine_unlock: AtomicBool,
    /// `now_ms` when `awaiting_engine_unlock` was set, or 0.
    ///
    /// The way out of the latch. An answer still true a second later is no leftover:
    /// the player entered first person during the drag. Without this the camera would
    /// stay dead.
    latch_since_ms: AtomicI64,
    hold: Mutex<DragHold>,
    /// Whether a second, version-5 `wl_pointer` exists to receive frames. Cordial's own
    /// is version 1, which gets none.
    frame_watch: AtomicBool,
    /// Events delivered by the frame-watching pointer and the relative pointer since
    /// the last `wl_pointer.frame`. Zero at a frame means it closed something the
    /// pointer was not allowed to report.
    events_since_frame: AtomicU32,
    /// `now_ms` of the last event counted into `events_since_frame`.
    last_counted_event_ms: AtomicI64,
}

impl PointerLock {
    const fn new() -> Self {
        PointerLock {
            active: AtomicBool::new(false),
            requested: AtomicBool::new(false),
            on_canvas: AtomicBool::new(false),
            engine_owns: AtomicBool::new(false),
            surface_switched: AtomicBool::new(false),
            surface_proven: AtomicBool::new(false),
            buttons: AtomicI32::new(0),
            wanted_before_drag: AtomicBool::new(false),
            shift_in_drag: AtomicBool::new(false),
            awaiting_engine_unlock: AtomicBool::new(false),
            latch_since_ms: AtomicI64::new(0),
            hold: Mutex::new(DragHold { deferred: 0, held: 0, since_ms: 0 }),
            frame_watch: AtomicBool::new(false),
            events_since_frame: AtomicU32::new(0),
            last_counted_event_ms: AtomicI64::new(0),
        }
    }

    pub(super) fn active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    pub(super) fn requested(&self) -> bool {
        self.requested.load(Ordering::Acquire)
    }

    pub(super) fn on_canvas(&self) -> bool {
        self.on_canvas.load(Ordering::Acquire)
    }

    pub(super) fn engine_owns(&self) -> bool {
        self.engine_owns.load(Ordering::Acquire)
    }

    pub(super) fn surface_switched(&self) -> bool {
        self.surface_switched.load(Ordering::Acquire)
    }

    pub(super) fn surface_proven(&self) -> bool {
        self.surface_proven.load(Ordering::Acquire)
    }

    pub(super) fn buttons(&self) -> i32 {
        self.buttons.load(Ordering::Relaxed)
    }

    pub(super) fn wanted_before_drag(&self) -> bool {
        self.wanted_before_drag.load(Ordering::Acquire)
    }

    pub(super) fn shift_in_drag(&self) -> bool {
        self.shift_in_drag.load(Ordering::Acquire)
    }

    pub(super) fn awaiting_engine_unlock(&self) -> bool {
        self.awaiting_engine_unlock.load(Ordering::Acquire)
    }

    pub(super) fn frame_watch(&self) -> bool {
        self.frame_watch.load(Ordering::Acquire)
    }

    pub(super) fn last_counted_event_ms(&self) -> i64 {
        self.last_counted_event_ms.load(Ordering::Relaxed)
    }

    pub(super) fn hold(&self) -> MutexGuard<'_, DragHold> {
        self.hold.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// [`pointer_event_is_the_engines`], for the state as it is now.
    pub(super) fn owns_pointer(&self) -> bool {
        pointer_event_is_the_engines(self.on_canvas(), self.active())
    }

    pub(super) fn set_requested(&self, on: bool) {
        self.requested.store(on, Ordering::Release);
    }

    /// The compositor sent `locked`.
    pub(super) fn confirmed(&self) {
        self.active.store(true, Ordering::Release);
        self.surface_proven.store(true, Ordering::Release);
    }

    /// The compositor sent `unlocked`, or the lock was destroyed.
    pub(super) fn deactivated(&self) {
        self.active.store(false, Ordering::Release);
    }

    pub(super) fn set_on_canvas(&self, on: bool) {
        self.on_canvas.store(on, Ordering::Release);
    }

    pub(super) fn set_engine_owns(&self, owned: bool) {
        self.engine_owns.store(owned, Ordering::Release);
    }

    pub(super) fn take_engine_owns(&self) -> bool {
        self.engine_owns.swap(false, Ordering::AcqRel)
    }

    pub(super) fn switch_surface(&self) {
        self.surface_switched.fetch_xor(true, Ordering::AcqRel);
    }

    pub(super) fn note_buttons(&self, held: i32) {
        self.buttons.store(held, Ordering::Relaxed);
    }

    /// A version-5 pointer is listening for frames.
    pub(super) fn watch_frames(&self) {
        self.frame_watch.store(true, Ordering::Release);
    }

    /// Count one pointer event towards the frame it will be closed by.
    pub(super) fn count_event(&self) {
        self.events_since_frame.fetch_add(1, Ordering::AcqRel);
        if let Some(w) = current() {
            self.last_counted_event_ms.store(w.now_ms(), Ordering::Relaxed);
        }
    }

    /// How many events the frame that just arrived closed.
    pub(super) fn take_frame_events(&self) -> u32 {
        self.events_since_frame.swap(0, Ordering::AcqRel)
    }

    /// Shift went down while the right button was held.
    pub(super) fn shift_pressed(&self) {
        self.shift_in_drag.store(true, Ordering::Release);
    }

    /// The right button went down, with the engine's answer at that moment.
    pub(super) fn right_pressed(&self, engine_wants: bool) {
        let already = engine_wants && !self.awaiting_engine_unlock();
        self.wanted_before_drag.store(already, Ordering::Release);
        self.shift_in_drag.store(false, Ordering::Release);
    }

    /// The right button came up. The engine is asked only when shift went down
    /// during the drag.
    pub(super) fn right_released(&self, engine_wants: impl FnOnce() -> bool, now_ms: impl FnOnce() -> i64) {
        let shift_locked = self.shift_in_drag() && engine_wants();
        let survives = self.wanted_before_drag() || shift_locked;
        self.awaiting_engine_unlock.store(!survives, Ordering::Release);
        self.latch_since_ms.store(if survives { 0 } else { now_ms() }, Ordering::Relaxed);
        if !survives && super::input::trace_mouse() {
            tracing::trace!(target: "input::mouse",
                "pointer lock: right drag ended without a lock behind it; \
                 disregarding the engine's request until it reads false once"
            );
        }
        self.wanted_before_drag.store(false, Ordering::Release);
        self.shift_in_drag.store(false, Ordering::Release);
    }

    /// Whether the end of a right drag is still being waited out, so the
    /// engine's answer must be fresh.
    pub(super) fn drag_latch_standing(&self) -> bool {
        self.awaiting_engine_unlock() || self.latch_since_ms.load(Ordering::Relaxed) != 0
    }

    /// The engine's answer read false, so a later true is a new request.
    pub(super) fn engine_let_go(&self) {
        if self.awaiting_engine_unlock.swap(false, Ordering::AcqRel) && super::input::trace_mouse() {
            tracing::trace!(target: "input::mouse",
                "pointer lock: the engine's request went false, so the \
                 right-drag leftover has expired; honouring it again"
            );
        }
        self.latch_since_ms.store(0, Ordering::Relaxed);
    }

    /// Whether the engine's answer is a leftover from a right drag, to be
    /// disregarded.
    pub(super) fn ignores_engine(&self, now_ms: impl FnOnce() -> i64) -> bool {
        let mut ignoring = self.awaiting_engine_unlock();
        // Logged, because the camera coming back a second late has no other explanation
        // on screen.
        if ignoring {
            let since = self.latch_since_ms.load(Ordering::Relaxed);
            if since != 0 && now_ms().saturating_sub(since) > 1_000 {
                self.awaiting_engine_unlock.store(false, Ordering::Release);
                self.latch_since_ms.store(0, Ordering::Relaxed);
                ignoring = false;
                tracing::info!(
                    target: "wayland",
                    "the engine has wanted the pointer for a second \
                     since a right-button drag ended, which is longer than a leftover \
                     from the drag lasts. Treating it as a real request and capturing. \
                     If the camera stuck for that second, this is why."
                );
            }
        }
        ignoring
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn not_asked<T>() -> T {
        panic!("should not have been asked")
    }

    /// The engine's `true` after a plain right drag is disregarded until it
    /// reads false once, or for a second, whichever comes first.
    #[test]
    fn a_right_drags_leftover_request_expires() {
        let lock = PointerLock::new();
        lock.right_pressed(false);
        lock.right_released(not_asked, || 5);
        assert!(lock.ignores_engine(|| 1_005));
        lock.engine_let_go();
        assert!(!lock.drag_latch_standing());
        assert!(!lock.ignores_engine(not_asked));

        lock.right_pressed(false);
        lock.right_released(not_asked, || 5);
        assert!(!lock.ignores_engine(|| 1_006), "a second is longer than a leftover lasts");
        assert!(!lock.drag_latch_standing());
    }

    /// First person before the drag and shift lock during it are real requests,
    /// so the button coming up leaves the engine's answer standing.
    #[test]
    fn a_lock_that_is_not_the_drags_outlives_it() {
        let lock = PointerLock::new();
        lock.right_pressed(true);
        assert!(lock.wanted_before_drag());
        lock.right_released(not_asked, not_asked);
        assert!(!lock.drag_latch_standing());

        lock.right_pressed(false);
        lock.shift_pressed();
        lock.right_released(|| true, not_asked);
        assert!(!lock.drag_latch_standing());
        assert!(!lock.shift_in_drag(), "one drag's shift is not the next one's");

        // Shift went down and the engine did not take it as shift lock.
        lock.right_pressed(false);
        lock.shift_pressed();
        lock.right_released(|| false, || 5);
        assert!(lock.ignores_engine(|| 6));
        // A press while the last drag's answer is still disregarded is not a
        // press from first person.
        lock.right_pressed(true);
        assert!(!lock.wanted_before_drag());
    }
}
