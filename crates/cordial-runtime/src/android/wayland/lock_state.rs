//! What Cordial knows about the pointer lock and a camera drag held under it.
//!
//! Every value is a field of [`PointerLock`], and the fields are private, so
//! this file holds every write to them.

use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard};

use super::current;
use super::drag_hold::DragHold;
use super::pointer::pointer_event_is_the_engines;

pub(super) static LOCK: PointerLock = PointerLock::new();

pub(super) struct PointerLock {
    /// Whether the compositor has answered a lock request with `locked`.
    ///
    /// Distinct from "Cordial asked for one", which is `locked_pointer` being
    /// non-null. Activation is the compositor's decision — the surface has to have
    /// pointer focus and the compositor may decline entirely — so treating the
    /// request as the fact is how a client ends up feeding a camera relative motion
    /// that is never going to arrive.
    active: AtomicBool,
    /// Whether a `zwp_locked_pointer_v1` currently exists, as opposed to whether
    /// the compositor has confirmed it.
    ///
    /// **These are two states and conflating them cost a whole test run.** The
    /// object is created the moment Cordial asks; `POINTER_LOCK_ACTIVE` is set only
    /// when the compositor sends `locked`, and it may never send it -- the protocol
    /// gives it no way to refuse, so silence is the refusal. A headless nested sway
    /// is silent for every request, so a harness asserting on `POINTER_LOCK_ACTIVE`
    /// measures the compositor and reports it as a verdict on Cordial's decision,
    /// which is the broken instrument AGENTS.md opens with.
    ///
    /// Everything the lock *decides* -- the Escape toggle, the right-drag latch,
    /// its timeout -- lands here. What the compositor then does with it is a
    /// separate fact and is reported separately.
    requested: AtomicBool,
    /// Whether the pointer is currently over the engine's canvas rather than over
    /// the rest of the window.
    ///
    /// Cordial's `wl_pointer` is a second pointer object on the seat GDK also has
    /// one on, so the compositor delivers *every* enter, motion and button to both
    /// — including the ones aimed at the header bar and the window controls. The
    /// engine used to own the whole toplevel and there was nothing else for a
    /// click to mean; now there is. Without this the engine reacts to a click on
    /// the close button, and the cursor vanishes over the titlebar because
    /// `hide_pointer` fired for it.
    on_canvas: AtomicBool,
    /// The engine, not a right-button drag, is what holds the pointer lock -- shift
    /// lock or first person -- and so Cordial keeps the engine's pointer at the
    /// canvas centre while it is held. Set from `sync_pointer_lock`, read when the
    /// compositor confirms the lock and when it is released.
    ///
    /// **Set only where the toplevel is the constrained surface.** The PR that
    /// added it showed, on Plasma, that leaving shift lock puts the cursor back at
    /// the canvas centre when the stored position is recentred while the lock is
    /// held and the hint is committed on release. That is now KWin and Hyprland up
    /// to 0.56 (see [`constrain_toplevel`]). The recentre-on-release is `INFERRED`
    /// on Hyprland, because the run that settled the lock did not single that half
    /// out. On Mutter and sway the subsurface is constrained and the flag is never
    /// set, which is where [`engine_owns_lock`] is decided and tested.
    engine_owns: AtomicBool,
    /// Whether the lock has moved to the surface [`constrain_toplevel`] did not
    /// start with, and whether any lock has been confirmed this run. Only Hyprland
    /// sets the first; see [`WaylandWindow::lock_wants_the_other_surface`].
    surface_switched: AtomicBool,
    surface_proven: AtomicBool,
    /// The buttons the Wayland handler last saw held, mirrored out of the window so
    /// [`pointer_lock_report`] can quote them beside the lock state. A report that
    /// said "not locked" without saying whether a button was even down would leave
    /// the reader unable to tell a bug from a test that failed to press anything.
    buttons: AtomicI32,
    /// Whether the engine already wanted the pointer *before* the right button
    /// went down, and the two flags that follow from it.
    ///
    /// mocktail's `src/window/window_pointer_capture_owner.cc` records that
    /// `nativeGetMainWindowIsMouseLockedCenter` starts answering true as soon as
    /// Roblox sees the right button press, whether or not the box was locked
    /// before, and works around it this way (Apache-2.0; the state machine is
    /// adapted, not the code). If that holds, then on release `dragging` goes
    /// false while `engine_wants` is still true from the drag itself,
    /// `sync_pointer_lock` reads that as first person, and the pointer stays
    /// captured after an ordinary camera drag.
    ///
    /// **It did not reproduce here, and that is measured rather than assumed.**
    /// On engine 2.736.0.1408, in a joined experience in third person, holding the
    /// right button left `pointerlock` reading `engine=false` for the whole drag
    /// and after it. One build, one game, one camera state -- so this is not a
    /// refutation of mocktail's note, which may be about a different build or a
    /// game that sets `MouseBehavior` itself. It does mean the bookkeeping below
    /// is defending against something nothing here has yet seen happen.
    ///
    /// It is kept rather than deleted because it costs nothing when the engine
    /// does not do this -- the latch only engages on a false-to-true crossing
    /// across a drag, which never occurred in that session -- and because it has a
    /// timeout, so the failure mode if the premise is wrong is a second of delay
    /// and a printed line, not a dead camera. Measured in the same session: a
    /// right drag *inside* first person left `awaiting_drag_unlock` false and
    /// `requested` true throughout, so it does not disturb a real lock either.
    wanted_before_drag: AtomicBool,
    /// Shift pressed during a right drag engages shift lock, which is a real
    /// lock that must survive the release the drag does not.
    shift_in_drag: AtomicBool,
    /// Set on a right-button release that was *only* a drag. While it is set
    /// the engine's own answer is disregarded, until it reads false once and
    /// proves the drag's true has expired.
    awaiting_engine_unlock: AtomicBool,
    /// `now_ms` when `await_engine_unlock_after_right_drag` was set, or 0.
    ///
    /// **The latch needs a way out, and this is it.** Disregarding the
    /// engine's answer is only sound while the answer is a leftover from the
    /// drag, and that expires as soon as Roblox processes the button-up --
    /// a frame or two. If it has not expired after a second, the premise is
    /// wrong for this case: the player entered first person *during* the drag,
    /// say by scrolling in, so the engine means it. Holding the latch then
    /// would kill the camera for good with nothing on screen to explain it,
    /// which is the same shape as the Escape latch this release just removed.
    latch_since_ms: AtomicI64,
    hold: Mutex<DragHold>,
    /// Whether a second, version-5 `wl_pointer` exists to receive frames. Cordial's
    /// own pointer is version 1, which the compositor sends no frames to.
    frame_watch: AtomicBool,
    /// Events the frame-watching pointer, and the relative-pointer object, have
    /// delivered since the last `wl_pointer.frame`. Zero at a frame means the frame
    /// closed something the pointer was not allowed to report.
    events_since_frame: AtomicU32,
    /// `now_ms` of the last event counted into [`EVENTS_SINCE_FRAME`].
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

    /// [`pointer_event_is_the_engines`] for the state as it is now.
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
        // Shift pressed mid-drag engages shift lock, which is a real
        // lock and outlives the drag; without this the release would
        // discard it and the camera would come unstuck a moment after
        // the player asked for it to stick.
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
        // **A latch that never lifts has to say so and let go.** See
        // `right_drag_latch_since`: a leftover `true` expires within a frame or
        // two of the button coming up, so one still standing a second later is
        // not a leftover -- it is the engine meaning it, and Cordial is now the
        // thing holding the camera down. Reported rather than merely fixed
        // because a silent self-correction is indistinguishable from the bug
        // it corrects: the camera comes back late, nobody knows why, and the
        // next person to see it has nothing to search for.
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
