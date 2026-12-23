//! When the pointer is locked, and taking and giving back the constraint.
//!
//! `zwp_pointer_constraints_v1` stops the cursor moving and `zwp_relative_pointer_v1`
//! keeps reporting how far it tried to. What decides, and why, is in
//! [ADR-080](../../../../../docs/adr/ADR-080-the-engine-asks-for-the-pointer-lock-and-the-compositor-grants-it.md).
//!
//! **Be careful with the ways out.** A lock that is not given back leaves the player
//! with a cursor they cannot move, on their own desktop. They are independent on
//! purpose: the button coming up, the engine no longer asking, the window losing focus,
//! and the process ending, which releases the constraint even after a kill.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use super::drag_hold::CAMERA_BUTTONS;
use super::lock_state::LOCK;
use super::pointer::cordial_ui_in_front;
use super::protocol::{
    LockedPointerListener, RelativePointerListener, LOCKED_POINTER_DESTROY, LOCKED_POINTER_INTERFACE,
    LOCKED_POINTER_SET_CURSOR_POSITION_HINT, POINTER_CONSTRAINTS_LOCK_POINTER, POINTER_CONSTRAINT_LIFETIME_PERSISTENT,
    RELATIVE_POINTER_DESTROY, RELATIVE_POINTER_INTERFACE, RELATIVE_POINTER_MANAGER_GET_RELATIVE_POINTER,
    WL_MARSHAL_FLAG_DESTROY, WL_SURFACE_COMMIT,
};
use super::relative::{LOCKED_POINTER_LISTENER, RELATIVE_POINTER_LISTENER};
use super::{current, WaylandWindow};

/// Whether this tick's lock is the engine's to recentre. `toplevel_lock` is
/// [`constrain_toplevel`](WaylandWindow::constrain_toplevel).
///
/// A right-button drag Cordial started itself is not the engine's: recentring under it
/// would snap the camera to the middle of the canvas every tick. If the engine had the
/// lock before the drag, or shift went down during it, the engine does own it.
fn engine_owns_lock(
    toplevel_lock: bool,
    engine_wants: bool,
    dragging: bool,
    wanted_before_drag: bool,
    shift_during_drag: bool,
) -> bool {
    toplevel_lock && engine_wants && (!dragging || wanted_before_drag || shift_during_drag)
}

/// Where to tell the compositor the cursor should reappear when a lock is given back,
/// in the coordinates of the surface the lock was on.
///
/// The engine's pointer is in canvas coordinates, and the canvas sits below the header
/// bar. A toplevel lock's hint without that offset makes the cursor jump up by the
/// bar's height after every drag (ADR-060).
///
/// `canvas_pointer` is the engine's pointer, already recentred by the caller when the
/// engine owned the lock.
fn release_hint(toplevel: bool, canvas_pointer: (f32, f32), offset: (i32, i32)) -> (f32, f32) {
    if toplevel {
        (canvas_pointer.0 + offset.0 as f32, canvas_pointer.1 + offset.1 as f32)
    } else {
        canvas_pointer
    }
}

/// Whether releasing the lock sends an extra `wl_surface.commit` on the parent to
/// deliver the cursor hint now.
///
/// Never while the stacking gate is waiting for GTK's frame
/// ([ADR-047](../../../../../docs/adr/ADR-047-the-canvas-is-lowered-only-under-a-presented-frame.md)):
/// the gate would take our commit for GTK's. Focusing the chat box in shift lock does
/// both in one tick. The hint then rides on GTK's own next commit; `INFERRED`, not
/// observed.
fn release_commits_parent(owned: bool, gate_arming: bool) -> bool {
    owned && !gate_arming
}

/// `CORDIAL_NO_POINTER_LOCK=1`: never capture the pointer, whatever the engine or the
/// mouse buttons say. The control for every claim about this path.
pub(super) fn no_pointer_lock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_NO_POINTER_LOCK").is_some())
}

/// Whether a held camera button asks for the pointer lock. Pure, so the Hyprland case
/// can be tested without a compositor.
fn drag_takes_the_lock(
    no_drag_lock: bool,
    drag_lock_usable: bool,
    camera_button_held: bool,
    owns_pointer: bool,
) -> bool {
    !no_drag_lock && drag_lock_usable && camera_button_held && owns_pointer
}

/// Whether another button is held under a camera button, on a compositor that takes
/// every held button away when a lock moves pointer focus.
///
/// [`DragHold`](super::drag_hold::DragHold) finds the real release of a camera button
/// only, so on Hyprland a left button held under a right drag would be reported as
/// released the moment the lock activated. A chord therefore takes no drag lock there
/// (ADR-060); the camera turns on a free cursor and the held button stays held.
///
/// Only taking the lock is refused. Dropping one mid-drag would be the same focus
/// change.
fn chord_defeats_drag_lock(lock_moves_focus: bool, held: i32) -> bool {
    lock_moves_focus && held & !CAMERA_BUTTONS != 0
}

/// Whether a held camera button may ask for the pointer lock on this compositor.
///
/// Always, except on Hyprland without a version-5 pointer: Hyprland never reports the
/// button coming up once the lock is active, and only a frame can show it (see
/// [`DragHold`](super::drag_hold::DragHold)), so the drag would last until the next
/// click. `CORDIAL_DRAG_LOCK=0` turns the drag lock off on Hyprland.
fn drag_lock_usable() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    let allowed =
        *ON.get_or_init(|| drag_lock_allowed(on_hyprland(), std::env::var("CORDIAL_DRAG_LOCK").ok().as_deref()));
    allowed && (!on_hyprland() || LOCK.frame_watch())
}

/// The environment half of [`drag_lock_usable`], pure so it can be tested.
pub(super) fn drag_lock_allowed(hyprland: bool, var: Option<&str>) -> bool {
    !(hyprland && var == Some("0"))
}

/// Whether the compositor is Hyprland, by the two variables `constrain_toplevel` reads
/// and the instance signature Hyprland exports to every client it starts.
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

/// `CORDIAL_NO_DRAG_LOCK=1`: leave the engine's own request as the only thing that
/// captures the pointer. The drag lock is Cordial's policy, and this tells the two
/// apart in a trace.
pub(super) fn no_drag_lock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_NO_DRAG_LOCK").is_some())
}

/// `CORDIAL_FORCE_POINTER_LOCK=1`: ask for the lock with no button held and whatever
/// the engine says, so that the requests go on the wire without a human holding a
/// button.
///
/// **Do not set this on a session you are using.** It takes the cursor as soon as the
/// pointer is over the canvas, and the only ways back are moving focus away or ending
/// the process. It is meant for a nested headless compositor.
fn force_pointer_lock() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var_os("CORDIAL_FORCE_POINTER_LOCK").is_some();
        if on {
            tracing::info!(
                target: "wayland",
                "CORDIAL_FORCE_POINTER_LOCK=1 — the pointer will be \
                 captured as soon as it is over the canvas, with no button held. It is \
                 released by moving focus away or ending the process."
            );
        }
        on
    })
}

impl WaylandWindow {
    /// One relative movement while the pointer is captured. The absolute position stays
    /// where the lock caught it, because a locked cursor is not moving.
    ///
    /// `INFERRED`, and the whole path rests on it: that `nativePassMouseMove`'s last
    /// two floats are the delta and that the camera turns on them. If a captured camera
    /// does not turn, doubt this first; `CORDIAL_LOG=input::mouse=trace` prints every
    /// argument.
    pub(super) fn dispatch_relative_motion(&self, dx: f32, dy: f32) {
        let (x, y) = self.pointer_position();
        // Not also `deliver_mouse`: AGDK's touch path carries only an absolute
        // position, so every event would say the pointer had not moved.
        super::input::pass_mouse_move_delta(x, y, dx, dy);
    }

    /// Whether a lock Cordial holds has been deactivated long enough to treat as gone
    /// rather than paused.
    ///
    /// Only while the pointer is over the canvas: a deactivation with it elsewhere is
    /// the compositor doing its job, and asking again would destroy and create a lock
    /// every second.
    ///
    /// `INFERRED`, from the protocol: a `persistent` lock may be deactivated and
    /// nothing obliges the compositor to reactivate it. Not observed.
    fn lock_went_dead(&self) -> bool {
        if LOCK.active() || !LOCK.on_canvas() {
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
            && !LOCK.surface_proven()
            && LOCK.on_canvas()
            && self
                .lock_requested_at
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some_and(|at| at.elapsed() > std::time::Duration::from_millis(200))
    }

    /// Take or release the pointer to match what the engine and the mouse are
    /// currently asking for. Called once per pump.
    pub(super) fn sync_pointer_lock(&self) {
        self.bind_relative_pointer();
        self.sync_pointer_lock_inner(false);
    }

    pub(super) fn sync_pointer_lock_inner(&self, force: bool) {
        // Two independent reasons to capture: the engine's own request, which covers
        // first person, and a camera button held down, which is Cordial's policy.
        //
        // The engine is asked before the `no_pointer_lock` gate, so a control run still
        // traces what would have happened. Its answer is reused for one frame, because
        // pump ticks come at the mouse's full rate, unless a button edge or the
        // right-drag latch needs a fresh one.
        const LOCK_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(16);
        let bypass_cache = force
            || super::input::FAKE_ENGINE_LOCK.load(Ordering::Relaxed) != 0
            || LOCK.drag_latch_standing()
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
                let says = super::input::engine_wants_pointer_lock();
                *self.engine_lock_poll.lock().unwrap_or_else(|e| e.into_inner()) =
                    Some((std::time::Instant::now(), says));
                says
            }
        };
        let engine_says = engine_says == Some(true);
        // A `true` left over from a right-button drag is not a request.
        if !engine_says {
            LOCK.engine_let_go();
        }
        let ignoring = LOCK.ignores_engine(|| self.now_ms());
        let engine_wants = engine_says && !ignoring;
        if self.pointer_constraints.is_null()
            || self.relative_pointer.load(Ordering::Relaxed).is_null()
            || no_pointer_lock()
        {
            return;
        }

        // While the window is not focused, decide nothing. The lock is `persistent`, so
        // the compositor pauses it on focus loss and restores it afterwards. Alt-tab
        // also makes the engine stop asking, and releasing here would destroy the
        // object the compositor is about to restore.
        //
        // `Some(false)` only: `None` is a backend that does not track focus.
        if self.host.0.focused() == Some(false) {
            return;
        }

        // The right and middle buttons, and not the left one: a left drag is a slider
        // or a scrollbar in Roblox's own interface, and capturing it would freeze the
        // cursor mid-drag.
        let dragging = drag_takes_the_lock(
            no_drag_lock(),
            drag_lock_usable(),
            self.pointer_buttons.load(Ordering::Relaxed) & CAMERA_BUTTONS != 0,
            // A drag the compositor released for us is still the engine's between the
            // canvas's `leave` and the lock's `locked`, when nothing else says so.
            LOCK.owns_pointer() || LOCK.hold().holding(),
        );
        let asked = engine_wants || dragging || force_pointer_lock();

        // Something of Cordial's in front of the canvas takes the cursor back, whatever
        // the engine wants. The engine cannot see a dialog and goes on asking, and a
        // locked cursor cannot reach one. `INFERRED` that this is all of the reported
        // "cursor stays in the game" bug: it has not been run against a live
        // verification dialog.
        let asked = asked && !cordial_ui_in_front(self);

        // No second opinion about the engine's answer while the window has focus, and
        // in particular no way out on Escape: that is Roblox's menu key, and opening
        // the menu already drops the request.
        let want = asked;
        if want {
            let owned = engine_owns_lock(
                Self::constrain_toplevel(),
                engine_wants,
                dragging,
                LOCK.wanted_before_drag(),
                LOCK.shift_in_drag(),
            );
            LOCK.set_engine_owns(owned);
            if owned && LOCK.active() {
                let (cx, cy) = self.canvas_centre();
                self.set_pointer_position(cx, cy);
            }
        }

        let held = !self.locked_pointer.lock().unwrap_or_else(|e| e.into_inner()).is_null();
        // On Hyprland always over the canvas, so that an unanswered request means the
        // wrong surface and not a pointer that was elsewhere.
        let lockable_here = !(Self::constrain_toplevel() || on_hyprland()) || LOCK.on_canvas();
        // See `chord_defeats_drag_lock`. The engine's own request and the forced one
        // are not camera drags, and refusing them would strand first person.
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
            // A lock the compositor switched off and never switched back on. `held` and
            // `want` both stay true, so neither arm above fires and the camera would
            // stay dead. Dropping the object makes the next tick ask for a fresh one.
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
            LOCK.switch_surface();
            self.host.0.set_canvas_in_input_region(toplevel);
            if super::input::trace_mouse() {
                tracing::trace!(target: "input::mouse",
                    "pointer lock: no answer, trying the {}",
                    if toplevel { "toplevel" } else { "canvas" }
                );
            }
            // Back where it started: neither surface was answered.
            if !LOCK.surface_switched() {
                report_lock_refused();
            }
        }

        // A compositor may decline, and the only sign is that `locked` never comes. Say
        // so once.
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
    /// A lock activates only on a surface the compositor thinks has the pointer, and
    /// compositors disagree about which that is. KWin activates one on a subsurface and
    /// still lets the cursor leave it (KDE bug 463088). sway activates one only on the
    /// surface with keyboard focus, which is the toplevel (#413). Hyprland up to 0.56 answers
    /// only on the toplevel, and from 0.57 only on the canvas; the version cannot be
    /// read from inside a Flatpak, so it starts on the canvas and
    /// [`lock_wants_the_other_surface`](WaylandWindow::lock_wants_the_other_surface)
    /// moves it. Everywhere else the subsurface has the pointer, and a lock on the
    /// toplevel is granted and never activates.
    ///
    /// This also gates what a toplevel lock needs besides the constraint: the canvas in
    /// the toplevel's input region, recentring the engine's pointer, and the commit on
    /// release.
    pub(super) fn constrain_toplevel() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| {
            let var = |name: &str| std::env::var(name).unwrap_or_default();
            let mut desktop = var("XDG_CURRENT_DESKTOP");
            // sway does not set it. Started from a console, its socket is the only sign.
            if desktop.is_empty() && std::env::var_os("SWAYSOCK").is_some() {
                desktop = "sway".into();
            }
            // The decision is shared with Rosemary's host, so the two cannot drift.
            cordial_window_policy::lock_on_toplevel(
                &var("CORDIAL_POINTER_LOCK_SURFACE"),
                &desktop,
                &var("XDG_SESSION_DESKTOP"),
            )
        }) ^ LOCK.surface_switched()
    }

    /// Listen to relative motion from GDK's `wl_pointer`, once GDK has one. Until
    /// then nothing is captured: a lock with no relative motion is a camera that
    /// does not turn.
    ///
    /// Tried on every pump and not from `open::seat_capabilities`, because GDK
    /// hears of a new mouse through its own `wl_seat`, and nothing says which of
    /// the two is told first.
    pub(super) fn bind_relative_pointer(&self) {
        if self.relative_pointer_manager.is_null()
            || self.pointer.load(Ordering::Relaxed).is_null()
            || !self.relative_pointer.load(Ordering::Relaxed).is_null()
        {
            return;
        }
        let Some(gdk_pointer) = self.host.0.wl_pointer() else { return };
        // SAFETY: the manager is a live proxy and `gdk_pointer` is GDK's live,
        // borrowed pointer on this same connection. The argument list matches
        // `get_relative_pointer`'s "no" signature, and the listener has one slot
        // per event `RELATIVE_POINTER_INTERFACE` declares.
        unsafe {
            let rp = (self.wl.marshal_flags)(
                self.relative_pointer_manager,
                RELATIVE_POINTER_MANAGER_GET_RELATIVE_POINTER,
                &RELATIVE_POINTER_INTERFACE,
                1,
                0,
                std::ptr::null_mut::<c_void>(),
                gdk_pointer,
            );
            if rp.is_null() {
                return;
            }
            (self.wl.add_listener)(
                rp,
                &RELATIVE_POINTER_LISTENER as *const RelativePointerListener as *const c_void,
                std::ptr::null_mut(),
            );
            (self.wl.flush)(self.display);
            self.relative_pointer.store(rp, Ordering::Relaxed);
        }
    }

    /// GDK's pointer is going, and its relative motion with it.
    pub(super) fn drop_relative_pointer(&self) {
        let rp = self.relative_pointer.swap(std::ptr::null_mut(), Ordering::Relaxed);
        if !rp.is_null() {
            // SAFETY: the live proxy made above, sent `destroy` with the flag its
            // `type="destructor"` declaration requires.
            unsafe {
                (self.wl.marshal_flags)(rp, RELATIVE_POINTER_DESTROY, std::ptr::null(), 1, WL_MARSHAL_FLAG_DESTROY)
            };
        }
    }

    fn lock_pointer(&self) {
        let Some(gdk_pointer) = self.host.0.wl_pointer() else { return };
        LOCK.set_requested(true);
        let mut slot = self.locked_pointer.lock().unwrap_or_else(|e| e.into_inner());
        if !slot.is_null() {
            return;
        }
        // GDK's pointer, not Cordial's own: a lock taken with Cordial's can be
        // acknowledged while the real cursor, which GDK owns, stays free. Asked for
        // each time, because GDK destroys it when the mouse goes. The surface
        // is `constrain_toplevel`'s choice, and a wrong one silently does nothing;
        // `CORDIAL_POINTER_LOCK_SURFACE=toplevel|canvas` overrules it. KWin also
        // activates a toplevel lock only inside the toplevel's input region, so `open`
        // keeps the canvas in it there.
        let on_toplevel = Self::constrain_toplevel();
        let target = if on_toplevel { self.parent_surface } else { self.surface };
        // SAFETY: `pointer_constraints` and `parent_surface` are live proxies,
        // and `gdk_pointer` is GDK's live borrowed pointer on this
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
                gdk_pointer,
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
    /// The hint is sent before the destroy, because it applies when the lock is lifted.
    /// Without it the cursor reappears where the lock was taken.
    pub(super) fn release_pointer(&self) {
        LOCK.set_requested(false);
        let mut slot = self.locked_pointer.lock().unwrap_or_else(|e| e.into_inner());
        if slot.is_null() {
            return;
        }
        let toplevel = Self::constrain_toplevel();
        let centre = LOCK.take_engine_owns() && toplevel;
        if centre {
            let (cx, cy) = self.canvas_centre();
            self.set_pointer_position(cx, cy);
        }
        let offset = *self.placed_at.lock().unwrap_or_else(|e| e.into_inner());
        // The hint is in logical units on the locked surface; the stored pointer is in
        // engine pixels.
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
        LOCK.deactivated();
        *self.lock_requested_at.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // Where the cursor went is not a movement the user made with it.
        super::input::MOUSE_MOTION.reset();
        if super::input::trace_mouse() {
            let how = if centre { " (canvas centre, committed)" } else { "" };
            tracing::trace!(target: "input::mouse", "pointer lock: released, cursor hinted to ({x}, {y}){how}");
        }
    }
}

/// Every input to the pointer-lock decision, for the control socket. A screenshot
/// cannot see a compositor's pointer constraint, so this is the only readback there is.
///
/// `engine` is the engine's own answer before the right-drag latch is applied, so a
/// caller can see the two disagree. `requested` is Cordial's decision and `confirmed`
/// is the compositor's.
pub(crate) fn pointer_lock_report() -> String {
    // This runs on the control socket's thread, so both answers are the pump's.
    let engine = match current().and_then(|w| (*w.engine_lock_poll.lock().unwrap_or_else(|e| e.into_inner()))?.1) {
        Some(true) => "true",
        Some(false) => "false",
        None => "unavailable",
    };
    format!(
        "ok requested={} confirmed={} focused={} engine={engine} \
         awaiting_drag_unlock={} shift_in_drag={} on_canvas={} buttons={} held_for_lock={} \
         frame_watch={}",
        LOCK.requested(),
        LOCK.active(),
        match current().and_then(|w| *w.focused_seen.lock().unwrap_or_else(|e| e.into_inner())) {
            Some(true) => "true",
            Some(false) => "false",
            None => "unknown",
        },
        LOCK.awaiting_engine_unlock(),
        LOCK.shift_in_drag(),
        LOCK.on_canvas(),
        LOCK.buttons(),
        {
            let h = LOCK.hold();
            h.held | h.deferred
        },
        LOCK.frame_watch(),
    )
}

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

/// `wl_fixed_t` from a float, the inverse of
/// [`fixed_to_f32`](super::pointer::fixed_to_f32).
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

    /// `CORDIAL_DRAG_LOCK=1` used to mean something and no longer does.
    #[test]
    fn the_drag_lock_variable_only_turns_it_off_and_only_on_hyprland() {
        assert!(drag_lock_allowed(true, None));
        assert!(drag_lock_allowed(true, Some("1")));
        assert!(!drag_lock_allowed(true, Some("0")));
        assert!(drag_lock_allowed(false, Some("0")), "other compositors never lost the drag lock");
    }

    /// On the toplevel that is the canvas point plus the header bar, whoever owned the
    /// lock.
    #[test]
    fn the_release_hint_is_in_the_locked_surfaces_coordinates() {
        assert_eq!(release_hint(true, (640.0, 360.5), (25, 71)), (665.0, 431.5));
        assert_eq!(release_hint(true, (500.0, 300.0), (0, 46)), (500.0, 346.0));
        assert_eq!(release_hint(false, (640.0, 360.5), (25, 71)), (640.0, 360.5));
    }

    /// Its detection is pinned without touching the process environment other tests
    /// read.
    #[test]
    fn hyprland_is_recognised_from_the_session_variables() {
        assert!(!hyprland_from("", "", false));
        assert!(!hyprland_from("KDE", "plasma", false));
        assert!(hyprland_from("Hyprland", "", false));
        assert!(hyprland_from("", "hyprland", false));
        assert!(hyprland_from("sway", "", true), "the instance signature alone is enough");
    }

    /// Whatever else is true, everything that is not the toplevel-lock path must come
    /// out false.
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

    /// A wrong scale would put the cursor 256 times too far out on release.
    #[test]
    fn a_cursor_position_hint_survives_the_fixed_point_conversion() {
        assert_eq!(f32_to_fixed(1.0), 256);
        assert_eq!(f32_to_fixed(0.0), 0);
        assert_eq!(fixed_to_f32(f32_to_fixed(640.5)), 640.5);
        assert_eq!(fixed_to_f32(f32_to_fixed(-3.25)), -3.25);
    }
}
