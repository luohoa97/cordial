//! Holding a camera drag through the release Hyprland invents when a lock activates.

/// The camera buttons, as the bits `pointer_buttons` holds them in.
pub(super) const CAMERA_BUTTONS: i32 = super::input::BUTTON_SECONDARY | super::input::BUTTON_TERTIARY;

/// Keeps a camera drag alive through the release Hyprland invents when its lock
/// activates, and finds the real release afterwards. Mechanism:
/// [ADR-060](../../../../../docs/adr/ADR-060-hyprland-takes-the-camera-button-when-the-lock-activates.md).
///
/// Hyprland then releases every held button and never sends the physical release,
/// only an empty `wl_pointer.frame`. So a camera-button release while the lock is
/// pending is set aside: a `leave` next means it was Hyprland's, a frame or the
/// batch's end first means it was the player's. The frame matters because a quick
/// click's real release and the lock's `leave` can share a batch.
///
/// Pure bookkeeping, testable without a compositor.
#[derive(Default, Debug, PartialEq, Eq)]
pub(super) struct DragHold {
    /// Camera buttons whose release arrived with the lock pending and is waiting
    /// to learn whether a `leave` or a frame comes next.
    pub(super) deferred: i32,
    /// Camera buttons the compositor released for us, still down for real.
    pub(super) held: i32,
    /// `now_ms` at which `held` last became non-zero.
    pub(super) since_ms: i64,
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

    /// The batch has been dispatched: a release still set aside was real, and a
    /// hold whose lock never confirmed has run out. Returns the buttons to
    /// release. A hold also gives up after a long silence (`last_event_ms`), in
    /// case a compositor stops sending the frame and the camera keeps turning.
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

    /// A `wl_pointer.frame` that carried `events` events; returns the buttons to
    /// release. A release still set aside was the player's, since Hyprland sends
    /// no frame between its release and the `leave`. An empty frame under a
    /// confirmed lock releases every held button.
    pub(super) fn frame(&mut self, events: u32, lock_active: bool) -> i32 {
        let mut out = std::mem::take(&mut self.deferred);
        if events == 0 && lock_active {
            out |= std::mem::take(&mut self.held);
        }
        out
    }

    /// A press of a button already believed held, or whose release is still set
    /// aside. The player cannot press what is down, so it was let go.
    pub(super) fn press(&mut self, button: i32) -> i32 {
        let stale = (self.held | self.deferred) & button;
        self.forget(button);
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

/// How long a held drag may go without any pointer event before it is let go. Longer
/// than anybody holds a camera button still.
const DRAG_HOLD_SILENCE_MS: i64 = 20_000;

/// How long a held drag waits for `locked` before it stops waiting. The refusal
/// timeout beside it, for the same reason.
const DRAG_HOLD_CONFIRM_MS: i64 = 1_000;

#[cfg(test)]
mod tests {
    use super::*;

    const RIGHT: i32 = super::super::input::BUTTON_SECONDARY;

    /// The order a nested Hyprland put it on the wire: the lock is requested at the
    /// press, the compositor releases the button and takes the canvas's focus before it
    /// answers, and the physical release is only a frame with nothing in it.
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

    /// Without this a click shorter than the compositor's reply would never reach the
    /// engine.
    #[test]
    fn a_release_with_no_leave_behind_it_is_delivered_at_the_batch_end() {
        let mut hold = DragHold::default();
        assert!(hold.release(RIGHT, true, true));
        assert_eq!(hold.batch_end(5, false, 0), RIGHT);
        assert!(!hold.holding());
    }

    /// A click quicker than the lock, as Hyprland 0.56.2 sent it: the player's release,
    /// its frame, and then the `leave` the activation causes, all in one batch.
    #[test]
    fn a_release_a_frame_closes_before_the_leave_is_the_players() {
        let mut hold = DragHold::default();
        assert!(hold.release(RIGHT, true, true));
        assert_eq!(hold.frame(1, false), RIGHT, "a frame came before any `leave`");
        assert_eq!(hold.left_canvas(0), 0);
        assert_eq!(hold.batch_end(1, false, 0), 0);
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
        assert_eq!(hold.press(RIGHT), RIGHT, "the release set aside was the player's");
        assert_eq!(hold.batch_end(0, false, 0), 0, "and must not end the new press");

        hold.release(RIGHT, true, true);
        hold.left_canvas(0);
        assert_eq!(hold.lock_lost(), RIGHT, "`unlocked` leaves nothing to report the release");

        hold.release(RIGHT, true, true);
        hold.left_canvas(0);
        assert_eq!(hold.batch_end(DRAG_HOLD_CONFIRM_MS, false, 0), 0, "within the wait");
        assert_eq!(hold.batch_end(DRAG_HOLD_CONFIRM_MS + 1, false, 0), RIGHT, "the lock never confirmed");
        assert!(!hold.holding());
    }

    /// A confirmed lock does not time out while the pointer is doing anything, however
    /// long the drag. After twenty seconds of nothing the compositor has stopped
    /// reporting.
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
