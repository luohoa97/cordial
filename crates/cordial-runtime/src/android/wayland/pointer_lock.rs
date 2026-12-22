//! When the pointer is locked, and taking and giving back the constraint.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, Ordering};
use std::sync::OnceLock;

use super::drag_hold::{drag_hold, CAMERA_BUTTONS, FRAME_WATCH_ACTIVE};
use super::pointer::{cordial_ui_in_front, pointer_event_is_the_engines, POINTER_ON_CANVAS};
use super::protocol::{
    LockedPointerListener, LOCKED_POINTER_DESTROY, LOCKED_POINTER_INTERFACE, LOCKED_POINTER_SET_CURSOR_POSITION_HINT,
    POINTER_CONSTRAINTS_LOCK_POINTER, POINTER_CONSTRAINT_LIFETIME_PERSISTENT, WL_MARSHAL_FLAG_DESTROY,
    WL_SURFACE_COMMIT,
};
use super::relative::LOCKED_POINTER_LISTENER;
use super::{current, WaylandWindow};

// ----------------------------------------------------------- pointer capture
//
// Two things wanted a captured pointer and neither had one. A right-button
// camera drag ran until the cursor reached the edge of the window and then
// stopped turning, with the cursor left sitting on whatever was outside; first
// person had no capture at all, so looking around meant the pointer walking out
// of the window. Both are the same missing mechanism: `zwp_pointer_constraints_v1`
// to stop the cursor moving, and `zwp_relative_pointer_v1` to keep being told
// how far it tried to.
//
// **The escape path is the part to be careful with.** A lock this module takes
// and does not give back is not a bug in a game client, it is the developer's
// own desktop with a cursor they cannot move, and it has to survive Cordial
// misbehaving rather than only Cordial behaving. There are four ways out and
// they are deliberately independent: the button coming up, the engine saying it
// no longer wants it, Escape (which also latches the lock off until whatever
// asked for it stops asking), and the process ending — the compositor releases
// a constraint when the client that made it goes, so even a kill returns the
// cursor.

/// Whether the compositor has answered a lock request with `locked`.
///
/// Distinct from "Cordial asked for one", which is `locked_pointer` being
/// non-null. Activation is the compositor's decision — the surface has to have
/// pointer focus and the compositor may decline entirely — so treating the
/// request as the fact is how a client ends up feeding a camera relative motion
/// that is never going to arrive.
pub(super) static POINTER_LOCK_ACTIVE: AtomicBool = AtomicBool::new(false);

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
pub(super) static LOCK_WANTED_BEFORE_RIGHT_DRAG: AtomicBool = AtomicBool::new(false);
/// Set on a right-button release that was *only* a drag. While it is set
/// the engine's own answer is disregarded, until it reads false once and
/// proves the drag's true has expired.
pub(super) static AWAIT_ENGINE_UNLOCK_AFTER_RIGHT_DRAG: AtomicBool = AtomicBool::new(false);
/// Shift pressed during a right drag engages shift lock, which is a real
/// lock that must survive the release the drag does not.
pub(super) static SHIFT_DURING_RIGHT_DRAG: AtomicBool = AtomicBool::new(false);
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
pub(super) static RIGHT_DRAG_LATCH_SINCE: AtomicI64 = AtomicI64::new(0);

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
pub(super) static ENGINE_OWNS_LOCK: AtomicBool = AtomicBool::new(false);

/// Whether the lock has moved to the surface [`constrain_toplevel`] did not
/// start with, and whether any lock has been confirmed this run. Only Hyprland
/// sets the first; see [`WaylandWindow::lock_wants_the_other_surface`].
static LOCK_SURFACE_SWITCHED: AtomicBool = AtomicBool::new(false);
pub(super) static LOCK_SURFACE_PROVEN: AtomicBool = AtomicBool::new(false);

/// Whether this tick's lock is the engine's to recentre. `toplevel_lock` is
/// `constrain_toplevel()`: true on KWin and on Hyprland up to 0.56, unless
/// `CORDIAL_POINTER_LOCK_SURFACE` says otherwise.
///
/// A right-button drag Cordial started itself is not the engine's, and
/// recentring under it would snap the camera to the middle of the canvas every
/// tick -- unless the engine had the lock before the drag or shift went down
/// during it, in which case the engine does own it.
fn engine_owns_lock(
    toplevel_lock: bool,
    engine_wants: bool,
    dragging: bool,
    wanted_before_drag: bool,
    shift_during_drag: bool,
) -> bool {
    toplevel_lock && engine_wants && (!dragging || wanted_before_drag || shift_during_drag)
}

/// Where to tell the compositor the cursor should reappear when a lock is given
/// back, in the coordinates of the surface the lock was on.
///
/// **A lock on the toplevel is in toplevel coordinates, and the engine's pointer
/// is in canvas coordinates.** The canvas sits below the header bar, so a hint
/// that forgot the difference put the cursor `offset` up and to the left of where
/// the drag had left it, and a right-button drag ended with the cursor jumping by
/// the height of the title bar. Seen in a nested Hyprland as the press point
/// climbing 46 px with every drag (y = 185, 139, 93, 47, 1 over five drags
/// without moving the pointer), and in a nested KWin as a hint of (640, 360.5)
/// for a press at that canvas point whose toplevel position is (665, 431.5).
/// Only the shift-lock path, which recentres and so already added the offset,
/// was right.
///
/// `canvas_pointer` is the engine's pointer, already recentred by the caller
/// when the engine owned the lock.
fn release_hint(toplevel: bool, canvas_pointer: (f32, f32), offset: (i32, i32)) -> (f32, f32) {
    if toplevel {
        (canvas_pointer.0 + offset.0 as f32, canvas_pointer.1 + offset.1 as f32)
    } else {
        canvas_pointer
    }
}

/// Whether releasing the lock sends an extra `wl_surface.commit` on the parent
/// to deliver the cursor hint now.
///
/// Never while the stacking gate is waiting for GTK's frame
/// ([ADR-047](../../../../docs/adr/ADR-047-the-canvas-is-lowered-only-under-a-presented-frame.md)):
/// a commit of ours resolves GDK's pending presentation feedback, and the gate
/// would take that as GTK having attached a buffer. Focusing the chat box
/// while in shift lock releases the lock and arms the gate in the same tick,
/// which is exactly the overlap. The hint then rides on GTK's own next commit,
/// which the gate is already waiting for; `INFERRED`, not observed.
fn release_commits_parent(owned: bool, gate_arming: bool) -> bool {
    owned && !gate_arming
}

/// `CORDIAL_NO_POINTER_LOCK=1` — never capture the pointer, whatever the engine
/// or the mouse buttons say.
///
/// The control for every claim made about this path: with it set the cursor
/// leaves the window on a camera drag exactly as it did before any of this
/// existed, in the same session, which is the comparison AGENTS.md asks for.
/// It is also the honest answer to "Cordial has my cursor and I want it to stop
/// doing that" without editing anything.
pub(super) fn no_pointer_lock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_NO_POINTER_LOCK").is_some())
}

/// Whether a held camera button asks for the pointer lock.
///
/// Pure so the Hyprland case can be tested without a compositor: the inputs are
/// the switch, whether the drag lock is usable here ([`drag_lock_usable`]),
/// whether a camera button is down, and whether the pointer is the engine's to
/// capture.
fn drag_takes_the_lock(
    no_drag_lock: bool,
    drag_lock_usable: bool,
    camera_button_held: bool,
    owns_pointer: bool,
) -> bool {
    !no_drag_lock && drag_lock_usable && camera_button_held && owns_pointer
}

/// Whether another button is held under a camera button, on a compositor that
/// takes every held button away when a lock moves pointer focus.
///
/// **Hyprland releases every button the pointer had pressed, not only the
/// camera's.** [`DragHold`](super::drag_hold::DragHold) finds the camera button's real release afterwards,
/// but a left button held under a right-button drag is not a camera button, so
/// its invented release was delivered as a real one: the engine saw the left
/// button come up the instant the right one went down, and heard nothing more
/// about it until the physical release arrived (reproduced in a nested Hyprland
/// 0.56.2, `tools/hyprland-drag-e2e.py`). A chord therefore takes no drag lock
/// where the lock is on the toplevel, as before 0.26.0 -- the camera still
/// turns, on a cursor that is free to leave the window, and the held button stays held. Elsewhere a lock leaves
/// the buttons alone and nothing changes.
///
/// Only the *taking* of the lock is refused. A lock already held when the second
/// button goes down is kept, because dropping it mid-drag would be the same
/// focus change.
fn chord_defeats_drag_lock(lock_moves_focus: bool, held: i32) -> bool {
    lock_moves_focus && held & !CAMERA_BUTTONS != 0
}

/// Whether a held camera button may ask for the pointer lock on this compositor.
///
/// Everywhere but Hyprland, always. **On Hyprland it needs the means to find the
/// button coming up**, because Hyprland takes the button away from the client
/// when the lock activates and never reports the physical release (see
/// [`DragHold`](super::drag_hold::DragHold) for the whole mechanism). Without a version-5 pointer to
/// receive frames there is no way to see it, and a drag that took the lock
/// would last until the next click -- which is what the reporter of #56 tried
/// with a grace window and rejected. So there the answer is no, and the camera
/// pans on an unlocked cursor as it did before 0.26.0.
///
/// 0.28.0 answered no on Hyprland unconditionally, which kept the camera but let
/// the cursor drift and jump on release (#56 again). `CORDIAL_DRAG_LOCK=0`
/// restores that; anything else, or nothing, takes the lock.
///
/// `CORDIAL_DRAG_LOCK=1` used to mean "put the lock back at the press". It now
/// means the same as unset, because the lock at the press without the hold is
/// the bug.
fn drag_lock_usable() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let allowed =
        *ON.get_or_init(|| drag_lock_allowed(on_hyprland(), std::env::var("CORDIAL_DRAG_LOCK").ok().as_deref()));
    allowed && (!on_hyprland() || FRAME_WATCH_ACTIVE.load(Ordering::Acquire))
}

/// The environment half of [`drag_lock_usable`], pure so it can be tested.
pub(super) fn drag_lock_allowed(hyprland: bool, var: Option<&str>) -> bool {
    !(hyprland && var == Some("0"))
}

/// Whether the compositor is Hyprland, by the same two variables
/// `constrain_toplevel` reads plus the instance signature Hyprland exports to
/// every client it starts.
pub(super) fn on_hyprland() -> bool {
    let var = |name: &str| std::env::var(name).unwrap_or_default();
    hyprland_from(
        &var("XDG_CURRENT_DESKTOP"),
        &var("XDG_SESSION_DESKTOP"),
        std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some(),
    )
}

fn hyprland_from(current_desktop: &str, session_desktop: &str, has_signature: bool) -> bool {
    current_desktop.to_ascii_lowercase().contains("hyprland")
        || session_desktop.to_ascii_lowercase().contains("hyprland")
        || has_signature
}

/// `CORDIAL_NO_DRAG_LOCK=1` — leave the engine's own request as the only thing
/// that captures the pointer.
///
/// The drag lock is Cordial's policy, not the engine's: while a mouse button is
/// held over the canvas the pointer is captured, because that is what a camera
/// drag is on every desktop and it is the reported bug. It is separable from the
/// engine-driven lock so that the two can be told apart in a trace rather than
/// guessed at from one combined behaviour.
pub(super) fn no_drag_lock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_NO_DRAG_LOCK").is_some())
}

/// `CORDIAL_FORCE_POINTER_LOCK=1` — ask for the lock unconditionally, with no
/// button held and whatever the engine says.
///
/// This exists because the request cannot otherwise be exercised without a
/// human holding a mouse button, and "the wire format of a request nobody has
/// ever sent" is precisely the thing this module has been bitten by twice. With
/// it set, `lock_pointer` and the `set_cursor_position_hint`/`destroy` pair go
/// on the wire on a schedule and the connection either survives them or does
/// not.
///
/// **Do not set this on a session you are using.** It takes the cursor as soon
/// as the pointer is over the canvas and the only ways back are Escape, moving
/// focus away, or the process ending. It is meant for a nested headless
/// compositor, which has no pointer to take. It announces itself loudly for
/// that reason.
fn force_pointer_lock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("CORDIAL_FORCE_POINTER_LOCK").is_some();
        if on {
            tracing::info!(
                target: "wayland",
                "CORDIAL_FORCE_POINTER_LOCK=1 — the pointer will be \
                 captured as soon as it is over the canvas, with no button held. Escape \
                 releases it."
            );
        }
        on
    })
}

impl WaylandWindow {
    /// One relative movement while the pointer is captured.
    ///
    /// The absolute position stays where the lock caught it, deliberately. A
    /// locked pointer *has* no absolute position — the compositor is not moving
    /// it — and inventing one that drifts would put the engine's idea of the
    /// cursor somewhere the cursor is not, which is what the cursor position
    /// hint on release then has to undo.
    ///
    /// `INFERRED`, and it is the load-bearing inference of this whole path:
    /// that `nativePassMouseMove`'s last two floats are the delta and that the
    /// camera turns on them rather than on the first two. It is the same
    /// inference `pass_mouse_move` already documents and was already relying on
    /// — real deltas are what made the camera turn at all — so a locked pointer
    /// is not a new assumption, it is the existing one with the absolute pair
    /// held still. If a captured camera turns out not to turn, this is the
    /// first thing to doubt and `CORDIAL_LOG=input::mouse=trace` prints every argument.
    pub(super) fn dispatch_relative_motion(&self, dx: f32, dy: f32) {
        let (x, y) = self.pointer_position();
        // Deliberately not also `deliver_mouse`. AGDK's touch path carries an
        // absolute position and nothing else; while the pointer is locked that
        // position does not change, so every event would say the finger had not
        // moved. The `NativeInputInterface` path is the one that moves anything
        // here anyway — see `input.rs`'s note on why `nativePassMouseMove`
        // rather than `onTouchEventNative` is what the interface reads.
        super::input::pass_mouse_move_delta(x, y, dx, dy);
    }

    /// Whether a lock Cordial holds has been deactivated long enough to treat
    /// as gone rather than paused.
    ///
    /// One second, matching the refusal timeout beside it, and only while the
    /// pointer is over the canvas: a deactivation with the pointer elsewhere is
    /// the compositor doing its job, and re-requesting into that would be a
    /// destroy and a create per second for as long as the user is in another
    /// window.
    ///
    /// `INFERRED`. The mechanism is read off the protocol -- a `persistent`
    /// lock may be deactivated and reactivated at the compositor's discretion,
    /// and nothing obliges it to reactivate -- and off this file's own state
    /// machine, which has no path out of that combination. It is not measured:
    /// exercising it needs a compositor that deactivates a lock without
    /// restoring it, and the headless harness cannot even give Cordial a
    /// pointer (`SEAT_CAPS` is read once at `open`).
    fn lock_went_dead(&self) -> bool {
        if POINTER_LOCK_ACTIVE.load(Ordering::Acquire) || !POINTER_ON_CANVAS.load(Ordering::Acquire) {
            return false;
        }
        self.lock_inactive_since
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|at| at.elapsed() > std::time::Duration::from_secs(1))
    }

    /// Whether this lock request is on the surface this Hyprland ignores.
    ///
    /// 0.56 answers only on the toplevel and 0.57 only on the canvas, at once in
    /// both cases, so 200 ms of silence over the canvas is the answer. It stops
    /// at the first `locked` of the run, and a surface the user named is kept.
    fn lock_wants_the_other_surface(&self) -> bool {
        static CHOSEN: OnceLock<bool> = OnceLock::new();
        let chosen = *CHOSEN.get_or_init(|| {
            matches!(std::env::var("CORDIAL_POINTER_LOCK_SURFACE").as_deref(), Ok("toplevel" | "canvas"))
        });
        on_hyprland()
            && !chosen
            && !LOCK_SURFACE_PROVEN.load(Ordering::Acquire)
            && POINTER_ON_CANVAS.load(Ordering::Acquire)
            && self
                .lock_requested_at
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some_and(|at| at.elapsed() > std::time::Duration::from_millis(200))
    }

    /// Take or release the pointer to match what the engine and the mouse are
    /// currently asking for. Called once per pump.
    pub(super) fn sync_pointer_lock(&self) {
        self.sync_pointer_lock_inner(false);
    }

    pub(super) fn sync_pointer_lock_inner(&self, force: bool) {
        // Two independent reasons to capture. The engine's own is the one that
        // covers first person, where nothing about the mouse buttons says a
        // camera is being turned; the drag is Cordial's policy and covers the
        // reported bug directly.
        //
        // The engine is asked *before* the control gate deliberately: with
        // `CORDIAL_NO_POINTER_LOCK=1` this still polls and still traces, so the
        // control run answers "what would it have done" rather than only "it
        // did nothing". A control that also turns off the instrumentation is
        // not a control, it is a second unknown.
        // Periodic pump ticks wake at full mouse rate; cache the JNI getter for
        // one frame unless a button edge or right-drag unlock handshake needs
        // an immediate answer.
        const LOCK_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(16);
        let bypass_cache = force
            || super::input::FAKE_ENGINE_LOCK.load(Ordering::Relaxed) != 0
            || AWAIT_ENGINE_UNLOCK_AFTER_RIGHT_DRAG.load(Ordering::Acquire)
            || RIGHT_DRAG_LATCH_SINCE.load(Ordering::Relaxed) != 0
            || self.lock_requested_at.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        let cached = if !bypass_cache {
            self.engine_lock_poll
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .filter(|(at, _)| at.elapsed() < LOCK_POLL_INTERVAL)
                .map(|(_, says)| says)
        } else {
            None
        };
        let engine_says = match cached {
            Some(says) => says,
            None => {
                let says = super::input::engine_wants_pointer_lock() == Some(true);
                *self.engine_lock_poll.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((std::time::Instant::now(), says));
                says
            }
        };
        // A `true` left over from a right-button drag is not a request. See
        // `lock_wanted_before_right_drag`: the engine answers true from the
        // moment it sees the press, so after a drag that was only a drag its
        // answer has to read false once before it means anything again.
        if !engine_says {
            if AWAIT_ENGINE_UNLOCK_AFTER_RIGHT_DRAG.swap(false, Ordering::AcqRel) && super::input::trace_mouse() {
                tracing::trace!(target: "input::mouse",
                    "pointer lock: the engine's request went false, so the \
                     right-drag leftover has expired; honouring it again"
                );
            }
            RIGHT_DRAG_LATCH_SINCE.store(0, Ordering::Relaxed);
        }
        let mut ignoring = AWAIT_ENGINE_UNLOCK_AFTER_RIGHT_DRAG.load(Ordering::Acquire);

        // **A latch that never lifts has to say so and let go.** See
        // `right_drag_latch_since`: a leftover `true` expires within a frame or
        // two of the button coming up, so one still standing a second later is
        // not a leftover -- it is the engine meaning it, and Cordial is now the
        // thing holding the camera down. Reported rather than merely fixed
        // because a silent self-correction is indistinguishable from the bug
        // it corrects: the camera comes back late, nobody knows why, and the
        // next person to see it has nothing to search for.
        if ignoring {
            let since = RIGHT_DRAG_LATCH_SINCE.load(Ordering::Relaxed);
            if since != 0 && self.now_ms().saturating_sub(since) > 1_000 {
                AWAIT_ENGINE_UNLOCK_AFTER_RIGHT_DRAG.store(false, Ordering::Release);
                RIGHT_DRAG_LATCH_SINCE.store(0, Ordering::Relaxed);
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
        let engine_wants = engine_says && !ignoring;
        if self.pointer_constraints.is_null() || no_pointer_lock() {
            return;
        }

        // **While the window is not focused, decide nothing.**
        //
        // The lock is requested `PERSISTENT`, which means the compositor
        // deactivates it when focus goes away and reactivates it when focus
        // comes back. That is the whole contract, and it is the compositor's
        // job rather than ours -- it is also what gives the user a way out
        // (Super, an overview, a workspace switch) that no client can take
        // away from them.
        //
        // Acting here anyway is what broke it. Alt-tab makes the engine stop
        // asking, `asked` goes false, and the arm below calls
        // `release_pointer`, which *destroys* the very object the compositor
        // was holding for us. The reactivation then has nothing to reactivate:
        // coming back needs the engine to re-assert, a fresh `lock_pointer`,
        // and a fresh activation, and if the engine is slow or does not
        // re-assert at all the cursor simply stays loose. Reported as the lock
        // not surviving an alt-tab, and it is Cordial interrupting something
        // that was working.
        //
        // `Some(false)` only. `None` is "this backend does not track focus" --
        // X11 answers that for every window -- and must keep behaving as it
        // always has rather than freezing the lock state forever.
        if self.host.0.focused() == Some(false) {
            return;
        }

        // The right and middle buttons, and emphatically **not the left one**.
        // A left-button drag is how every draggable thing in Roblox's own
        // interface is used — a slider, a scrollbar, a window in Studio — and
        // capturing the pointer for those would freeze the cursor mid-drag and
        // leave the control chasing a delta it cannot show. Right is the camera
        // drag this was reported for and middle is the pan; both are gestures
        // where the cursor is meant to stay put, which is exactly the
        // distinction Roblox's own desktop client draws.
        let dragging = drag_takes_the_lock(
            no_drag_lock(),
            drag_lock_usable(),
            self.pointer_buttons.load(Ordering::Relaxed) & CAMERA_BUTTONS != 0,
            // A drag the compositor released for us is still the engine's
            // between the canvas's `leave` and the lock's `locked`, when
            // neither of the other two says so.
            pointer_event_is_the_engines(
                POINTER_ON_CANVAS.load(Ordering::Acquire),
                POINTER_LOCK_ACTIVE.load(Ordering::Acquire),
            ) || drag_hold().holding(),
        );
        let asked = engine_wants || dragging || force_pointer_lock();

        // **A dialog on top of the canvas takes the cursor back, whatever the
        // engine wants.** Reported on 2026-08-28: a verification web view opens
        // in-experience -- the one that gates joining a group -- and "while in a
        // game your cursor will always be in the game not the webview... the
        // cursor breaks and goes under into the game", and once unfocused "the
        // mouse will never go over the webview again".
        //
        // Both halves are this. A locked pointer has no absolute position: the
        // compositor stops moving the cursor and sends relative motion instead,
        // so there is no path by which it can travel onto a dialog. In first
        // person or shift lock the engine goes on answering
        // `nativeGetMainWindowIsMouseLockedCenter` with true regardless of what
        // Cordial has drawn over it -- it cannot see the dialog, and asking it
        // to would be the engine introspection ADR-001 rules out -- so `asked`
        // stays true, and each pump re-locks the moment the pointer re-enters
        // the canvas. That is the "never again" half exactly.
        //
        // The signal already existed and only the stacking used it.
        // `webview_dialog_opened` lowers the canvas below the parent surface so
        // the dialog is visible at all, and `update_text_overlay` raises and
        // lowers it for the editor. Reusing the same two conditions here keeps
        // one answer to "is something of Cordial's own in front of the engine",
        // rather than a second rule that can disagree with the first about
        // which frame it is.
        //
        // `INFERRED` that this is the whole of the reported bug: the reasoning
        // is read off the pointer-constraints protocol and this file, and has
        // not been run against a live verification dialog, which needs an
        // experience that opens one. The check is one session: open a group
        // that asks for verification while in first person and see whether the
        // cursor reaches the dialog.
        let asked = asked && !cordial_ui_in_front(self);

        // The Escape latch lifts only when nothing is asking any more, so
        // pressing Escape in first person gives the cursor back for as long as
        // the engine keeps wanting it — until the user leaves first person,
        // at which point the next request is honoured normally.
        // **No second opinion about what the engine asked for.** Cordial used
        // to keep a suppression latch that Escape set, so a focused window
        // could be told to lock and decline. That is the one thing a client
        // should not do: while the window has focus the engine's answer is the
        // answer, the way it is in any other game.
        //
        // The escape route is the compositor's and is better than ours was --
        // Super, an overview, a workspace switch -- because the protocol
        // requires one and no client can take it away. Ours could be reached
        // only if Cordial was still running well enough to read a key.
        //
        // Escape needed no help in any case, which is the measurement that
        // settled this: it is Roblox's own menu key and reaches the engine, and
        // opening the menu drops the engine's request by itself. Measured
        // 2026-09-04 in a first-person session -- `engine=true` before,
        // `false` with the menu open, `true` again on closing it. The latch was
        // duplicating a decision the engine had already made correctly.
        let want = asked;
        if want {
            let owned = engine_owns_lock(
                Self::constrain_toplevel(),
                engine_wants,
                dragging,
                LOCK_WANTED_BEFORE_RIGHT_DRAG.load(Ordering::Acquire),
                SHIFT_DURING_RIGHT_DRAG.load(Ordering::Acquire),
            );
            ENGINE_OWNS_LOCK.store(owned, Ordering::Release);
            if owned && POINTER_LOCK_ACTIVE.load(Ordering::Acquire) {
                let (cx, cy) = self.canvas_centre();
                self.set_pointer_position(cx, cy);
            }
        }

        let held = !self.locked_pointer.lock().unwrap_or_else(|e| e.into_inner()).is_null();
        // On Hyprland always over the canvas, so that an unanswered request means
        // the wrong surface and not a pointer that was elsewhere.
        let lockable_here = !(Self::constrain_toplevel() || on_hyprland()) || POINTER_ON_CANVAS.load(Ordering::Acquire);
        // A drag with another button already down is not given the lock where
        // taking it would release that button. See `chord_defeats_drag_lock`.
        // The engine's own request and the forced one still are: they are not
        // a camera drag, and refusing them would strand first person.
        let chord = !engine_wants
            && !force_pointer_lock()
            && chord_defeats_drag_lock(
                on_hyprland() && Self::constrain_toplevel(),
                self.pointer_buttons.load(Ordering::Relaxed),
            );
        if chord && want && !held && super::input::trace_mouse() {
            static SAID: AtomicBool = AtomicBool::new(false);
            if !SAID.swap(true, Ordering::Relaxed) {
                tracing::trace!(target: "input::mouse",
                    "pointer lock: not taken for a camera button held beside another                      button; Hyprland would release the other one"
                );
            }
        }
        if want && !held {
            if lockable_here && !chord {
                self.lock_pointer();
            }
        } else if !want && held {
            self.release_pointer();
        } else if want && held && self.lock_went_dead() {
            // **A lock the compositor switched off and never switched back
            // on.** `locked_pointer_unlocked` deliberately keeps the object
            // alive, because a `persistent` lock may be reactivated and
            // destroying it on every deactivation would turn a pause into a
            // permanent loss. The gap that left is this branch: if it is never
            // reactivated, `held` stays true, `want` stays true, and neither
            // arm above fires -- so Cordial believes it holds a lock, the
            // compositor has it switched off, relative motion is discarded,
            // and nothing ever asks again. The camera is dead with no way out.
            //
            // Reported on Discord as shift lock that "sometimes won't undo ...
            // then it works", and separately as behaving "like shift lock if
            // it would do nothing" -- by someone on a tiling WM, which is the
            // kind of compositor that activates and deactivates constraints
            // far more readily than GNOME does.
            //
            // Dropping the object makes the next tick request a fresh one.
            // Gated on the pointer being over the canvas so that being
            // alt-tabbed away -- where deactivation is correct and expected --
            // does not churn a destroy and a create every second.
            tracing::debug!(
                target: "wayland",
                "pointer lock: deactivated and not restored; asking again"
            );
            self.release_pointer();
            *self.lock_inactive_since.lock().unwrap_or_else(|e| e.into_inner()) = None;
        } else if want && held && self.lock_wants_the_other_surface() {
            // Released before the switch, so the position hint is in the old
            // surface's coordinates. The next tick asks again.
            self.release_pointer();
            let toplevel = !Self::constrain_toplevel();
            LOCK_SURFACE_SWITCHED.fetch_xor(true, Ordering::AcqRel);
            self.host.0.set_canvas_in_input_region(toplevel);
            if super::input::trace_mouse() {
                tracing::trace!(target: "input::mouse",
                    "pointer lock: no answer, trying the {}",
                    if toplevel { "toplevel" } else { "canvas" }
                );
            }
            // Back where it started: neither surface was answered.
            if !LOCK_SURFACE_SWITCHED.load(Ordering::Acquire) {
                report_lock_refused();
            }
        }

        // A compositor may decline, and the protocol gives it no way to say so
        // — there is no error and no reply, only the absence of `locked`. Say
        // that plainly once rather than leaving a dead camera to be explained
        // as a bug in the input path.
        let mut requested = self.lock_requested_at.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(at) = *requested {
            if at.elapsed() > std::time::Duration::from_secs(1) {
                *requested = None;
                report_lock_refused();
            }
        }
    }

    /// Whether to constrain the GTK toplevel rather than the engine's subsurface.
    ///
    /// **Two compositors need this, for opposite reasons.** KWin activates a lock
    /// on a constrained subsurface and then still lets the physical cursor leave it
    /// (KDE bug 463088), which is why the toplevel is constrained there at all --
    /// and the canvas being cut out of the toplevel's input region is why the
    /// constraint alone was not enough; see `lock_pointer`. Hyprland up to 0.56
    /// never answers `locked` for a constraint on a subsurface, which the engine's
    /// canvas is (ADR-011). On the compositors that are neither, the subsurface is
    /// the surface that actually holds pointer focus over the canvas, and
    /// constraining anything else is a lock that is granted and never activates.
    ///
    /// **Hyprland 0.57 is one of those**: `hyprwm/Hyprland#16311` made it look the
    /// constraint up on the pointer's own surface, so the toplevel is now the one
    /// it never answers. The version cannot be read from inside a Flatpak, so
    /// Hyprland starts on the canvas and [`WaylandWindow::lock_wants_the_other_surface`]
    /// moves it when nothing answers. Measured both ways in ADR-060.
    ///
    /// This is also the gate for everything the toplevel lock needed beyond the
    /// constraint itself: the canvas in the input region, recentring the engine's
    /// pointer while it holds the lock, and the hint commit on release.
    ///
    /// Observed on Hyprland 0.56.2 by the reporter of #56: with the constraint on
    /// the toplevel the lock confirms and shift lock holds the cursor in the
    /// window, where before it walked out. The reasoning above came first and is
    /// left as it was written; the run is what settled it.
    pub(super) fn constrain_toplevel() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| {
            let var = |name: &str| std::env::var(name).unwrap_or_default();
            // The decision is shared with Rosemary's host, so the two cannot drift.
            cordial_window_policy::lock_on_toplevel(
                &var("CORDIAL_POINTER_LOCK_SURFACE"),
                &var("XDG_CURRENT_DESKTOP"),
                &var("XDG_SESSION_DESKTOP"),
            )
        }) ^ LOCK_SURFACE_SWITCHED.load(Ordering::Acquire)
    }

    fn lock_pointer(&self) {
        POINTER_LOCK_REQUESTED.store(true, Ordering::Release);
        let mut slot = self.locked_pointer.lock().unwrap_or_else(|e| e.into_inner());
        if !slot.is_null() {
            return;
        }
        // **Which surface to constrain is compositor-dependent, and getting it
        // wrong silently does nothing.**
        //
        // `zwp_pointer_constraints` says a lock becomes *active* when the
        // constrained surface has pointer focus. Over the canvas that is the
        // engine's subsurface, not the toplevel -- so constraining the parent
        // leaves mutter with nothing to activate, and the lock never takes.
        // Reported as "his contribution to cursor lock broke my cursor lock" on
        // GNOME, where the KWin path below was being taken unconditionally.
        //
        // The KWin workaround it came from is real and stays: KWin acknowledges
        // a constraint made against a subsurface and, on affected versions,
        // still lets the physical cursor leave it (KDE bug 463088). Native game
        // windows such as Sober's SDL3 window constrain their xdg_toplevel and
        // do not hit that path.
        //
        // **Constraining the toplevel is only half of what KWin needs.** KWin
        // activates a lock on the toplevel only where the pointer is inside the
        // toplevel's *input region*, and Cordial cuts the canvas out of that
        // region so clicks reach the engine's subsurface. A lock requested over
        // the canvas was therefore granted and never activated, which is the
        // cursor leaving the window during a right drag. `open` now keeps the
        // canvas in the region on this path (`set_canvas_in_input_region`).
        // Measured by the PR author on Plasma; not reproducible on sway, which
        // takes the other branch.
        //
        // So the two halves of 3d67e59 are separated, because only one of them
        // was ever about the surface. Using **GDK's** pointer rather than
        // Cordial's own is the half that fixed the escape -- Cordial's separate
        // event pointer can be acknowledged as locked while the real cursor,
        // which GDK owns, stays free -- and it applies everywhere. Constraining
        // the **toplevel** is the half that is a KWin bug workaround, and it is
        // now gated to the compositors that need it -- KWin and Hyprland up to
        // 0.56 -- instead of imposed on every compositor.
        //
        // `CORDIAL_POINTER_LOCK_SURFACE=toplevel|canvas` overrules the guess,
        // because a compositor list in a binary goes stale and the person
        // hitting it should not need a rebuild.
        let on_toplevel = Self::constrain_toplevel();
        let target = if on_toplevel { self.parent_surface } else { self.surface };
        //
        // SAFETY: `pointer_constraints` and `parent_surface` are live proxies,
        // and `capture_pointer` is GDK's live borrowed pointer on this
        // connection. The argument list matches `lock_pointer`'s "noo?ou"
        // signature, with a null region meaning the whole surface.
        let lp = unsafe {
            (self.wl.marshal_flags)(
                self.pointer_constraints,
                POINTER_CONSTRAINTS_LOCK_POINTER,
                &LOCKED_POINTER_INTERFACE,
                1,
                0,
                std::ptr::null_mut::<c_void>(),
                target,
                self.capture_pointer,
                std::ptr::null_mut::<c_void>(),
                POINTER_CONSTRAINT_LIFETIME_PERSISTENT,
            )
        };
        if lp.is_null() {
            return;
        }
        // SAFETY: `lp` is the proxy just created, and the listener has one slot
        // per event `LOCKED_POINTER_INTERFACE` declares.
        unsafe {
            (self.wl.add_listener)(
                lp,
                &LOCKED_POINTER_LISTENER as *const LockedPointerListener as *const c_void,
                std::ptr::null_mut(),
            );
            (self.wl.flush)(self.display);
        }
        *slot = lp;
        *self.lock_requested_at.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
        if super::input::trace_mouse() {
            let (x, y) = self.pointer_position();
            tracing::trace!(target: "input::mouse", "pointer lock: requested at ({x}, {y})");
        }
    }

    /// Give the pointer back, and put the cursor where the engine's cursor was.
    ///
    /// `set_cursor_position_hint` is sent before the destroy and is only
    /// honoured then — the protocol says the hint applies when the lock is
    /// lifted, and a hint sent to a destroyed object is a hint sent to nothing.
    /// Without it the cursor reappears wherever it was when the lock was taken,
    /// which after a long camera drag is not where the person looking at the
    /// screen thinks it is.
    pub(super) fn release_pointer(&self) {
        POINTER_LOCK_REQUESTED.store(false, Ordering::Release);
        let mut slot = self.locked_pointer.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_null() {
            return;
        }
        let toplevel = Self::constrain_toplevel();
        let centre = ENGINE_OWNS_LOCK.swap(false, Ordering::AcqRel) && toplevel;
        if centre {
            let (cx, cy) = self.canvas_centre();
            self.set_pointer_position(cx, cy);
        }
        let offset = *self.placed_at.lock().unwrap_or_else(|e| e.into_inner());
        // `set_cursor_position_hint` is surface-local to the surface the lock
        // is on, which is GTK's toplevel (logical) or the canvas (also
        // surface-local). The stored pointer is in engine pixels.
        let scale = self.scale();
        let (px, py) = self.pointer_position();
        let (x, y) = release_hint(toplevel, (px / scale, py / scale), offset);
        // SAFETY: `*slot` is the live locked-pointer proxy; the two calls match
        // `set_cursor_position_hint`'s "ff" and `destroy`'s empty signature,
        // the latter sent with the destroy flag its `type="destructor"`
        // declaration requires.
        unsafe {
            (self.wl.marshal_flags)(
                *slot,
                LOCKED_POINTER_SET_CURSOR_POSITION_HINT,
                std::ptr::null(),
                1,
                0,
                f32_to_fixed(x),
                f32_to_fixed(y),
            );
            let gate_arming = self.stacking_gate.lock().unwrap_or_else(|e| e.into_inner()).is_arming();
            if release_commits_parent(centre, gate_arming) {
                (self.wl.marshal_flags)(self.parent_surface, WL_SURFACE_COMMIT, std::ptr::null(), 1, 0);
            }
            (self.wl.marshal_flags)(*slot, LOCKED_POINTER_DESTROY, std::ptr::null(), 1, WL_MARSHAL_FLAG_DESTROY);
            (self.wl.flush)(self.display);
        }
        *slot = std::ptr::null_mut();
        POINTER_LOCK_ACTIVE.store(false, Ordering::Release);
        *self.lock_requested_at.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // The cursor is about to be somewhere again, and where it went is not a
        // movement the user made with it. Nothing should be sitting in the
        // unlocked-cursor accumulator at this point -- relative motion while
        // locked goes to `dispatch_relative_motion`, not the accumulator -- but
        // clearing it here too costs nothing and keeps this call site the same
        // shape as the compositor-driven unlock in `locked_pointer_unlocked`.
        super::input::reset_mouse_delta();
        super::input::forget_pending_unlocked_delta();
        if super::input::trace_mouse() {
            let how = if centre { " (canvas centre, committed)" } else { "" };
            tracing::trace!(target: "input::mouse", "pointer lock: released, cursor hinted to ({x}, {y}){how}");
        }
    }
}

/// Every input to the pointer-lock decision, for the control socket.
///
/// **There was no readback at all before this, and three behavioural changes
/// shipped without one.** The Escape toggle, the right-drag latch and its
/// timeout were each argued from reading the code, because the only visible
/// signal was a `CORDIAL_TRACE_MOUSE` line written in the same commit as the
/// behaviour -- which tests that the `eprintln!` runs, not that the lock did
/// anything. `cordial_textbox` exists for the same reason on the text side and
/// the argument is identical: a screenshot cannot see a compositor's pointer
/// constraint any more than it can see a GTK widget.
///
/// `engine` is the engine's own answer, before the latch is applied, so a
/// caller can see the two disagree. That is the whole of what the latch does
/// and it is invisible from any other vantage point.
///
/// `requested` and `confirmed` are deliberately separate; see
/// [`POINTER_LOCK_REQUESTED`]. Cordial decides the first and the compositor
/// decides the second, and a caller testing Cordial wants the first.
pub(crate) fn pointer_lock_report() -> String {
    let engine = match super::input::engine_wants_pointer_lock() {
        Some(v) => {
            if v {
                "true"
            } else {
                "false"
            }
        }
        None => "unavailable",
    };
    format!(
        "ok requested={} confirmed={} focused={} engine={engine} \
         awaiting_drag_unlock={} shift_in_drag={} on_canvas={} buttons={} held_for_lock={} \
         frame_watch={}",
        POINTER_LOCK_REQUESTED.load(Ordering::Acquire),
        POINTER_LOCK_ACTIVE.load(Ordering::Acquire),
        match current().and_then(|w| w.host.0.focused()) {
            Some(true) => "true",
            Some(false) => "false",
            None => "unknown",
        },
        AWAIT_ENGINE_UNLOCK_AFTER_RIGHT_DRAG.load(Ordering::Acquire),
        SHIFT_DURING_RIGHT_DRAG.load(Ordering::Acquire),
        POINTER_ON_CANVAS.load(Ordering::Acquire),
        LAST_POINTER_BUTTONS.load(Ordering::Relaxed),
        {
            let h = drag_hold();
            h.held | h.deferred
        },
        FRAME_WATCH_ACTIVE.load(Ordering::Acquire),
    )
}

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
pub(super) static POINTER_LOCK_REQUESTED: AtomicBool = AtomicBool::new(false);

/// The buttons the Wayland handler last saw held, mirrored out of the window so
/// [`pointer_lock_report`] can quote them beside the lock state. A report that
/// said "not locked" without saying whether a button was even down would leave
/// the reader unable to tell a bug from a test that failed to press anything.
pub(super) static LAST_POINTER_BUTTONS: AtomicI32 = AtomicI32::new(0);

/// So a compositor that declines to lock says so once rather than every second.
static LOCK_REFUSAL_REPORTED: AtomicBool = AtomicBool::new(false);

fn report_lock_refused() {
    if !LOCK_REFUSAL_REPORTED.swap(true, Ordering::Relaxed) {
        tracing::warn!(
            target: "wayland",
            "asked the compositor to lock the pointer and it \
             never answered with `locked`. The lock is the compositor's decision \
             and it may decline; the cursor stays free and camera drags will run \
             off the edge of the window."
        );
    }
}

/// `wl_fixed_t` from a float — the inverse of [`fixed_to_f32`](super::pointer::fixed_to_f32), and the only
/// place this module sends one rather than receiving it.
fn f32_to_fixed(v: f32) -> i32 {
    (v * 256.0).round() as i32
}

#[cfg(test)]
mod tests {
    use super::super::pointer::fixed_to_f32;
    use super::*;

    /// A left button held under a right-button drag stays held on Hyprland
    /// because the drag does not take the lock that would release it.
    #[test]
    fn a_chord_takes_no_drag_lock_on_hyprland_and_nowhere_else() {
        use crate::android::input::{BUTTON_BACK, BUTTON_PRIMARY, BUTTON_SECONDARY, BUTTON_TERTIARY};
        assert!(chord_defeats_drag_lock(true, BUTTON_PRIMARY | BUTTON_SECONDARY));
        assert!(chord_defeats_drag_lock(true, BUTTON_BACK | BUTTON_TERTIARY));
        assert!(
            !chord_defeats_drag_lock(false, BUTTON_PRIMARY | BUTTON_SECONDARY),
            "other compositors keep their lock"
        );
        assert!(!chord_defeats_drag_lock(true, BUTTON_SECONDARY), "a lone right drag still locks");
        assert!(
            !chord_defeats_drag_lock(true, BUTTON_SECONDARY | BUTTON_TERTIARY),
            "two camera buttons are DragHold's to find"
        );
        assert!(!chord_defeats_drag_lock(true, 0));
    }

    /// The three ways a held camera button never asks for the lock, on any
    /// compositor, and the one way it may not on Hyprland.
    #[test]
    fn a_camera_drag_asks_for_the_lock_when_the_drag_lock_is_usable() {
        assert!(drag_takes_the_lock(false, true, true, true));
        assert!(!drag_takes_the_lock(false, false, true, true), "Hyprland with nothing watching for frames");
        assert!(!drag_takes_the_lock(true, true, true, true), "CORDIAL_NO_DRAG_LOCK");
        assert!(!drag_takes_the_lock(false, true, false, true), "no camera button down");
        assert!(!drag_takes_the_lock(false, true, true, false), "the pointer is not the engine's");
    }

    /// `CORDIAL_DRAG_LOCK=0` is the way back to 0.28.0 on Hyprland and nothing
    /// else; `1` no longer means anything because the lock at the press without
    /// the hold is the bug.
    #[test]
    fn the_drag_lock_variable_only_turns_it_off_and_only_on_hyprland() {
        assert!(drag_lock_allowed(true, None));
        assert!(drag_lock_allowed(true, Some("1")));
        assert!(!drag_lock_allowed(true, Some("0")));
        assert!(drag_lock_allowed(false, Some("0")), "other compositors never lost the drag lock");
    }

    /// The hint is in the coordinates of the surface that was locked. On the
    /// toplevel that is the canvas point plus the header bar, whoever owned the
    /// lock; the canvas lock has no offset to add.
    #[test]
    fn the_release_hint_is_in_the_locked_surfaces_coordinates() {
        assert_eq!(release_hint(true, (640.0, 360.5), (25, 71)), (665.0, 431.5));
        assert_eq!(release_hint(true, (500.0, 300.0), (0, 46)), (500.0, 346.0));
        assert_eq!(release_hint(false, (640.0, 360.5), (25, 71)), (640.0, 360.5));
    }

    /// The Hyprland switch decides the case above, so its detection is pinned
    /// by name without touching the process environment other tests read.
    #[test]
    fn hyprland_is_recognised_from_the_session_variables() {
        assert!(!hyprland_from("", "", false));
        assert!(!hyprland_from("KDE", "plasma", false));
        assert!(hyprland_from("Hyprland", "", false));
        assert!(hyprland_from("", "hyprland", false));
        assert!(hyprland_from("sway", "", true), "the instance signature alone is enough");
    }

    /// The recentring and the release hint are KWin's. Everything that is not
    /// the toplevel-lock path must come out false whatever else is true, which
    /// is the whole of "other compositors keep today's behaviour".
    #[test]
    fn the_engine_owns_the_lock_only_on_the_toplevel_path() {
        for engine_wants in [false, true] {
            for dragging in [false, true] {
                for before in [false, true] {
                    for shift in [false, true] {
                        assert!(
                            !engine_owns_lock(false, engine_wants, dragging, before, shift),
                            "off KWin: engine_wants={engine_wants} dragging={dragging} \
                             before={before} shift={shift}"
                        );
                    }
                }
            }
        }
        assert!(engine_owns_lock(true, true, false, false, false));
        assert!(!engine_owns_lock(true, false, false, false, false));
    }

    #[test]
    fn a_cordial_started_drag_is_not_the_engines_lock() {
        assert!(!engine_owns_lock(true, true, true, false, false));
        assert!(engine_owns_lock(true, true, true, true, false));
        assert!(engine_owns_lock(true, true, true, false, true));
    }

    #[test]
    fn the_release_commit_waits_for_the_stacking_gate() {
        assert!(release_commits_parent(true, false));
        assert!(!release_commits_parent(true, true));
        assert!(!release_commits_parent(false, false));
        assert!(!release_commits_parent(false, true));
    }

    /// `wl_fixed_t` round-trips, because the cursor position hint is the one
    /// place this module *sends* one and a wrong scale would put the cursor 256
    /// times too far out on release — off the monitor, on a locked pointer,
    /// which is the failure mode with the worst possible manners.
    #[test]
    fn a_cursor_position_hint_survives_the_fixed_point_conversion() {
        assert_eq!(f32_to_fixed(1.0), 256);
        assert_eq!(f32_to_fixed(0.0), 0);
        assert_eq!(fixed_to_f32(f32_to_fixed(640.5)), 640.5);
        assert_eq!(fixed_to_f32(f32_to_fixed(-3.25)), -3.25);
    }
}
