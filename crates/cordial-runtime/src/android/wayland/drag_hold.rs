//! Holding a camera drag through the release Hyprland invents when a lock activates.

use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering};
use std::sync::Mutex;

use super::current;

/// The camera buttons, as the bits `pointer_buttons` holds them in.
pub(super) const CAMERA_BUTTONS: i32 = super::input::BUTTON_SECONDARY | super::input::BUTTON_TERTIARY;

/// How a camera drag survives the release Hyprland invents when its lock
/// activates, and how the real release is found afterwards.
///
/// **The mechanism, read from Hyprland 0.56.2's source and then seen on the
/// wire in a nested Hyprland.** Activating a lock on the toplevel moves pointer
/// focus off the canvas subsurface, and `CWLPointerResource::sendLeave` answers
/// a focus change by releasing every button that pointer had pressed, with the
/// *current* time (not the press's: the reporter's trace showed the two equal
/// only because they fell in the same millisecond). The pointer then holds no
/// pressed buttons, so when the physical release comes
/// `CWLPointerResource::sendButton` drops it as "a release on a non-pressed
/// button" -- no `wl_pointer.button` ever arrives -- but
/// `CInputManager::onMouseButton` still ends in `sendPointerFrame()`. A
/// `wl_pointer.frame` with nothing in front of it is therefore the one thing
/// that says the button came up.
///
/// So a camera-button release that arrives while the lock is still pending is
/// *set aside* rather than delivered. If the canvas's `leave` follows in the
/// same batch it was Hyprland's, and the drag carries on as held; if not it was
/// the player's, and the batch's end delivers it. Once held, a frame carrying no
/// event of any kind, seen after `locked`, is the physical release.
///
/// Pure bookkeeping, so every transition can be tested without a compositor.
#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct DragHold {
    /// Camera buttons whose release arrived with the lock pending and is waiting
    /// to learn whether a `leave` follows.
    pub(super) deferred: i32,
    /// Camera buttons the compositor released for us, still down for real.
    pub(super) held: i32,
    /// `now_ms` at which `held` last became non-zero.
    since_ms: i64,
}

impl DragHold {
    /// A release arrived. True when it was set aside.
    pub(super) fn release(&mut self, button: i32, lock_pending: bool, watching: bool) -> bool {
        if !watching || !lock_pending || button & CAMERA_BUTTONS == 0 {
            return false;
        }
        self.deferred |= button;
        true
    }

    /// The canvas lost pointer focus. Anything set aside just before it was the
    /// compositor's, not the player's. Returns the buttons now held.
    pub(super) fn left_canvas(&mut self, now_ms: i64) -> i32 {
        let promoted = std::mem::take(&mut self.deferred);
        if promoted != 0 {
            self.held |= promoted;
            self.since_ms = now_ms;
        }
        promoted
    }

    /// The batch of events has been dispatched. A release still set aside had no
    /// `leave` behind it, so it was real; a hold whose lock never confirmed has
    /// run out of time to. Returns the buttons to release now.
    ///
    /// **A hold also gives up after a long silence**, whatever the lock says. The
    /// frame that ends it is read off Hyprland 0.56.2's source and one nested
    /// run, and a compositor that stops sending it would leave the camera turning
    /// with the mouse until the next click. `last_event_ms` is the last pointer
    /// event of any kind; a button held that long without one is let go.
    pub(super) fn batch_end(&mut self, now_ms: i64, lock_active: bool, last_event_ms: i64) -> i32 {
        let mut out = std::mem::take(&mut self.deferred);
        if self.held != 0 {
            let waited = now_ms.saturating_sub(self.since_ms) > DRAG_HOLD_CONFIRM_MS && !lock_active;
            let silent = now_ms.saturating_sub(self.since_ms.max(last_event_ms)) > DRAG_HOLD_SILENCE_MS;
            if waited || silent {
                out |= std::mem::take(&mut self.held);
            }
        }
        out
    }

    /// A `wl_pointer.frame` arrived having carried `events` events. Returns the
    /// buttons to release: all of them, because every held button came up in
    /// something the pointer could not report, and only one is needed to say so.
    pub(super) fn frame(&mut self, events: u32, lock_active: bool) -> i32 {
        if events == 0 && lock_active {
            return std::mem::take(&mut self.held);
        }
        0
    }

    /// A press of a button already believed held. The player cannot press what
    /// is down, so its release went by unseen.
    pub(super) fn press(&mut self, button: i32) -> i32 {
        let stale = self.held & button;
        self.held &= !button;
        stale
    }

    /// A real release was delivered, or the engine was told one.
    pub(super) fn forget(&mut self, button: i32) {
        self.held &= !button;
        self.deferred &= !button;
    }

    /// The lock went away under a held drag; no frame will say when it ended.
    pub(super) fn lock_lost(&mut self) -> i32 {
        std::mem::take(&mut self.held) | std::mem::take(&mut self.deferred)
    }

    pub(super) fn holding(&self) -> bool {
        self.held != 0 || self.deferred != 0
    }
}

/// How long a held drag may go without any pointer event before it is let go.
/// Long enough that nobody holds a camera button this still, short enough that a
/// compositor which never reports the release costs seconds and not a session.
const DRAG_HOLD_SILENCE_MS: i64 = 20_000;

/// How long a held drag waits for `locked` before it stops waiting. The refusal
/// timeout beside it, for the same reason.
const DRAG_HOLD_CONFIRM_MS: i64 = 1_000;

static DRAG_HOLD: Mutex<DragHold> = Mutex::new(DragHold { deferred: 0, held: 0, since_ms: 0 });

/// Events the frame-watching pointer, and the relative-pointer object, have
/// delivered since the last `wl_pointer.frame`. Zero at a frame means the frame
/// closed something the pointer was not allowed to report.
pub(super) static EVENTS_SINCE_FRAME: AtomicU32 = AtomicU32::new(0);

/// `now_ms` of the last event counted into [`EVENTS_SINCE_FRAME`].
pub(super) static LAST_COUNTED_EVENT_MS: AtomicI64 = AtomicI64::new(0);

/// Count one pointer event towards the frame it will be closed by.
pub(super) fn count_pointer_event() {
    EVENTS_SINCE_FRAME.fetch_add(1, Ordering::AcqRel);
    if let Some(w) = current() {
        LAST_COUNTED_EVENT_MS.store(w.now_ms(), Ordering::Relaxed);
    }
}

/// Whether a second, version-5 `wl_pointer` exists to receive frames. Cordial's
/// own pointer is version 1, which the compositor sends no frames to.
pub(super) static FRAME_WATCH_ACTIVE: AtomicBool = AtomicBool::new(false);

pub(super) fn drag_hold() -> std::sync::MutexGuard<'static, DragHold> {
    DRAG_HOLD.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;

    const RIGHT: i32 = super::super::input::BUTTON_SECONDARY;

    /// #56 and #105, in the order the nested Hyprland put them on the wire: the
    /// lock is requested at the press, the compositor releases the button and
    /// takes the canvas's focus before it answers, and the physical release is
    /// only ever a frame with nothing in it. The drag must survive the first
    /// and end on the last.
    #[test]
    fn a_drag_survives_hyprlands_release_and_ends_on_the_empty_frame() {
        let mut hold = DragHold::default();
        // The compositor's release, with the lock requested and not yet answered.
        assert!(hold.release(RIGHT, true, true), "set aside rather than delivered");
        assert!(hold.holding());
        // The canvas's `leave` follows it: that was the compositor's doing.
        assert_eq!(hold.left_canvas(100), RIGHT);
        // The batch ends before `locked`: the drag is still the player's.
        assert_eq!(hold.batch_end(101, false, 100), 0);
        // Frames closing the activation (leave, enter) are not the release.
        assert_eq!(hold.frame(3, false), 0);
        assert_eq!(hold.frame(0, false), 0, "an empty frame before `locked` is the activation's");
        // Camera motion under the lock arrives as relative motion plus a frame.
        assert_eq!(hold.frame(1, true), 0);
        assert!(hold.holding(), "still dragging");
        // The player lets go: Hyprland drops the button and sends only a frame.
        assert_eq!(hold.frame(0, true), RIGHT);
        assert!(!hold.holding());
    }

    /// A release that no `leave` follows was the player's, and is delivered
    /// when the batch ends. Without this a click shorter than the compositor's
    /// reply would never reach the engine.
    #[test]
    fn a_release_with_no_leave_behind_it_is_delivered_at_the_batch_end() {
        let mut hold = DragHold::default();
        assert!(hold.release(RIGHT, true, true));
        assert_eq!(hold.batch_end(5, false, 0), RIGHT);
        assert!(!hold.holding());
    }

    #[test]
    fn nothing_is_set_aside_unless_it_could_be_hyprlands() {
        let mut hold = DragHold::default();
        assert!(!hold.release(RIGHT, false, true), "no lock pending: a normal release");
        assert!(!hold.release(RIGHT, true, false), "nothing is watching for frames, so it could never end");
        assert!(
            !hold.release(super::super::input::BUTTON_PRIMARY, true, true),
            "the primary button never takes the lock"
        );
        assert!(!hold.holding());
    }

    /// The ways a hold ends that are not the frame: the player presses again,
    /// the compositor takes the lock away, or the lock never arrived.
    #[test]
    fn a_held_drag_cannot_outlive_the_things_that_make_it_possible() {
        let mut hold = DragHold::default();
        hold.release(RIGHT, true, true);
        hold.left_canvas(0);
        assert_eq!(hold.press(RIGHT), RIGHT, "a press means its release went by unseen");
        assert!(!hold.holding());

        hold.release(RIGHT, true, true);
        hold.left_canvas(0);
        assert_eq!(hold.lock_lost(), RIGHT, "`unlocked` leaves nothing to report the release");

        hold.release(RIGHT, true, true);
        hold.left_canvas(0);
        assert_eq!(hold.batch_end(DRAG_HOLD_CONFIRM_MS, false, 0), 0, "within the wait");
        assert_eq!(hold.batch_end(DRAG_HOLD_CONFIRM_MS + 1, false, 0), RIGHT, "the lock never confirmed");
        assert!(!hold.holding());
    }

    /// A confirmed lock does not time out while the pointer is doing anything,
    /// however long the drag; with nothing at all for twenty seconds the compositor
    /// has stopped reporting and the button is let go rather than stuck.
    #[test]
    fn a_confirmed_hold_lasts_while_events_come_and_gives_up_in_silence() {
        let mut hold = DragHold::default();
        hold.release(RIGHT, true, true);
        hold.left_canvas(0);
        assert_eq!(hold.batch_end(60_000, true, 59_000), 0, "events a second ago");
        assert!(hold.holding());
        assert_eq!(hold.batch_end(60_000, true, 30_000), RIGHT, "thirty seconds of nothing");
        assert!(!hold.holding());
    }
}
