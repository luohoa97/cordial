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
use std::time::{Duration, Instant};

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

/// Whether this tick's lock is the engine's to recentre. A right-button drag
/// Cordial started is not, or the camera would snap to the middle every tick,
/// unless the engine held the lock before it or shift went down during it.
fn engine_owns_lock(
    toplevel_lock: bool,
    engine_wants: bool,
    dragging: bool,
    wanted_before_drag: bool,
    shift_during_drag: bool,
) -> bool {
    toplevel_lock && engine_wants && (!dragging || wanted_before_drag || shift_during_drag)
}

/// Where the cursor should reappear when a lock is given back, in the locked
/// surface's coordinates. A toplevel lock needs the header bar's `offset` added,
/// or the cursor jumps up after every drag (ADR-060). `canvas_pointer` is already
/// recentred if the engine owned the lock.
fn release_hint(toplevel: bool, canvas_pointer: (f32, f32), offset: (i32, i32)) -> (f32, f32) {
    if toplevel {
        (canvas_pointer.0 + offset.0 as f32, canvas_pointer.1 + offset.1 as f32)
    } else {
        canvas_pointer
    }
}

/// Whether releasing the lock commits the parent to deliver the cursor hint now.
/// Never while the stacking gate waits for GTK's frame
/// ([ADR-047](../../../../../docs/adr/ADR-047-the-canvas-is-lowered-only-under-a-presented-frame.md)),
/// which would take our commit for GTK's (chat focus in shift lock does both in
/// one tick). `INFERRED` that the hint then rides GTK's commit.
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

/// Whether another button is held under a camera button where a lock moving
/// focus releases every held button (Hyprland). [`DragHold`](super::drag_hold::DragHold)
/// recovers only the camera button, so a chord takes no drag lock (ADR-060). Only
/// taking the lock is refused; dropping one mid-drag moves focus too.
fn chord_defeats_drag_lock(lock_moves_focus: bool, held: i32) -> bool {
    lock_moves_focus && held & !CAMERA_BUTTONS != 0
}

/// Whether a held camera button may ask for the lock. Not on Hyprland without a
/// version-5 pointer, where the button coming up is never reported and the drag
/// would last until the next click. `CORDIAL_DRAG_LOCK=0` turns it off there.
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

/// `CORDIAL_FORCE_POINTER_LOCK=1`: ask for the lock with no button held, to get
/// the requests on the wire. **Only in a nested headless compositor**: it takes
/// the cursor, and only moving focus or ending the process gets it back.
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

/// A lock asked for and not answered yet.
#[derive(Clone, Copy)]
pub(super) struct LockRequest {
    at: Instant,
    /// How long it has gone unanswered with the window focused and the pointer over
    /// the canvas. A compositor only has to lock then, so no other time counts.
    waited: Duration,
    checked: Instant,
    warned: bool,
    /// What was asked for, for the warning.
    on_toplevel: bool,
    asked_by: &'static str,
    focused: Option<bool>,
    over_canvas: bool,
}

impl LockRequest {
    /// How long an answer may take.
    const LIMIT: Duration = Duration::from_secs(1);
    /// The most one tick adds. The pump reads the answer, so time it spent stalled or
    /// returned early is not time the compositor was silent.
    const TICK: Duration = Duration::from_millis(100);

    fn new(
        now: Instant,
        on_toplevel: bool,
        asked_by: &'static str,
        focused: Option<bool>,
        over_canvas: bool,
    ) -> LockRequest {
        LockRequest {
            at: now,
            waited: Duration::ZERO,
            checked: now,
            warned: false,
            on_toplevel,
            asked_by,
            focused,
            over_canvas,
        }
    }

    /// Count the time since the last tick. True once, when the limit has passed.
    fn overdue(&mut self, now: Instant, focused: Option<bool>, over_canvas: bool) -> bool {
        let since = now.saturating_duration_since(self.checked).min(Self::TICK);
        self.checked = now;
        // `None` is a backend that does not track focus.
        if focused != Some(false) && over_canvas {
            self.waited += since;
        }
        self.waited > Self::LIMIT && !std::mem::replace(&mut self.warned, true)
    }

    /// The warning for it.
    fn unanswered(&self, now: Instant, focused: Option<bool>, over_canvas: bool) -> String {
        let place = |focused, over_canvas| {
            let focus = match focused {
                Some(true) => "window focused",
                Some(false) => "window not focused",
                None => "focus unknown",
            };
            format!("{focus}, pointer {}", if over_canvas { "over the game" } else { "not over the game" })
        };
        format!(
            "asked the compositor to lock the pointer and it has not answered with `locked` in {:.1} s of the \
             window being focused with the pointer over the game. Until it does, a camera drag can run off the \
             edge of the window. Asked for by {}, on the {}, {:.1} s ago ({}). Now: {}.",
            self.waited.as_secs_f32(),
            self.asked_by,
            if self.on_toplevel { "toplevel" } else { "canvas" },
            now.saturating_duration_since(self.at).as_secs_f32(),
            place(self.focused, self.over_canvas),
            place(focused, over_canvas),
        )
    }
}

impl WaylandWindow {
    /// One relative movement while captured; the absolute position stays put.
    ///
    /// `INFERRED`: that `nativePassMouseMove`'s last two floats are the delta. If
    /// a captured camera does not turn, doubt this first
    /// (`CORDIAL_LOG=input::mouse=trace`).
    pub(super) fn dispatch_relative_motion(&self, dx: f32, dy: f32) {
        let (x, y) = self.pointer_position();
        // Not also `deliver_mouse`: AGDK's touch path carries only an absolute
        // position, so every event would say the pointer had not moved.
        super::input::pass_mouse_move_delta(x, y, dx, dy);
    }

    /// Whether a lock Cordial holds has been deactivated long enough to count as
    /// gone. Only over the canvas, else a lock would be remade every second.
    /// `INFERRED`: nothing obliges a compositor to reactivate a `persistent`
    /// lock.
    fn lock_went_dead(&self) -> bool {
        if LOCK.active() || !LOCK.on_canvas() {
            return false;
        }
        self.lock_inactive_since
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some_and(|at| at.elapsed() > std::time::Duration::from_secs(1))
    }

    /// Whether this request is on the surface this Hyprland ignores. 0.56 answers
    /// only on the toplevel and 0.57 only on the canvas, at once, so 200 ms of
    /// silence is the answer. Stops at the first `locked`; a surface the user
    /// named is kept.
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
                .lock_request
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some_and(|request| request.waited > Duration::from_millis(200))
    }

    /// Take or release the pointer to match what the engine and the mouse are
    /// currently asking for. Called once per pump.
    pub(super) fn sync_pointer_lock(&self) {
        self.bind_relative_pointer();
        self.sync_pointer_lock_inner(false);
    }

    pub(super) fn sync_pointer_lock_inner(&self, force: bool) {
        // Capture for the engine's request (first person) or a held camera button
        // (Cordial's policy). The engine is asked before the `no_pointer_lock`
        // gate, so a control run still traces it, and the answer is reused for a
        // frame as pump ticks come at the mouse's rate.
        const LOCK_POLL_INTERVAL: std::time::Duration = std::time::Duration::from_millis(16);
        let bypass_cache = force
            || super::input::FAKE_ENGINE_LOCK.load(Ordering::Relaxed) != 0
            || LOCK.drag_latch_standing()
            || self.lock_request.lock().unwrap_or_else(|e| e.into_inner()).is_some_and(|request| !request.warned);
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

        // Unfocused, decide nothing: the compositor pauses a `persistent` lock and
        // restores it, and releasing would destroy what it is about to restore.
        // `Some(false)` only, `None` being a backend that does not track focus.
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

        // Cordial's own UI in front takes the cursor back: the engine cannot see a
        // dialog, and a locked cursor cannot reach one. `INFERRED` as the whole of
        // "cursor stays in the game".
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
                self.lock_pointer(if engine_wants {
                    "the engine"
                } else if dragging {
                    "a camera drag"
                } else {
                    "CORDIAL_FORCE_POINTER_LOCK"
                });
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
        } else if want && held && self.lock_wants_the_other_surface() {
            let request = *self.lock_request.lock().unwrap_or_else(|e| e.into_inner());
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
            if !LOCK.surface_switched()
                && let Some(request) = request
            {
                report_lock_unanswered(&request, self.host.0.focused());
            }
        }

        // A compositor may decline, and the only sign is that `locked` never comes. Say
        // so once. The request stands, so `locked` can still come after that.
        let focused = self.host.0.focused();
        let mut request = self.lock_request.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(request) = request.as_mut()
            && request.overdue(Instant::now(), focused, LOCK.on_canvas())
        {
            report_lock_unanswered(request, focused);
        }
    }

    /// Whether to constrain the GTK toplevel rather than the engine's subsurface.
    ///
    /// Compositors disagree on which surface has the pointer. KWin activates a
    /// lock on a subsurface and still lets the cursor leave (KDE bug 463088).
    /// sway activates only on the keyboard-focused toplevel (#413). Hyprland up
    /// to 0.56 answers only on the toplevel and from 0.57 only on the canvas, and
    /// Flatpak hides the version, so it starts on the canvas and
    /// [`lock_wants_the_other_surface`](WaylandWindow::lock_wants_the_other_surface)
    /// moves it. Elsewhere a toplevel lock is granted and never activates.
    ///
    /// A toplevel lock also needs the canvas in the toplevel's input region, a
    /// recentred engine pointer and a commit on release.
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

    /// Listen to relative motion from GDK's `wl_pointer`, once GDK has one; a
    /// lock without it is a camera that does not turn. Tried on every pump,
    /// because GDK hears of a new mouse on its own `wl_seat`, in no known order.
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

    fn lock_pointer(&self, asked_by: &'static str) {
        let Some(gdk_pointer) = self.host.0.wl_pointer() else { return };
        LOCK.set_requested(true);
        let mut slot = self.locked_pointer.lock().unwrap_or_else(|e| e.into_inner());
        if !slot.is_null() {
            return;
        }
        // GDK's pointer, not ours: a lock on ours can be acknowledged while the
        // real cursor stays free. Looked up each time, as GDK destroys it with the
        // mouse. A wrong surface silently does nothing;
        // `CORDIAL_POINTER_LOCK_SURFACE=toplevel|canvas` overrules. KWin activates
        // a toplevel lock only inside the toplevel's input region, which `open`
        // arranges.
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
        *self.lock_request.lock().unwrap_or_else(|e| e.into_inner()) =
            Some(LockRequest::new(Instant::now(), on_toplevel, asked_by, self.host.0.focused(), LOCK.on_canvas()));
        if super::input::trace_mouse() {
            let (x, y) = self.pointer_position();
            tracing::trace!(target: "input::mouse", "pointer lock: requested at ({x}, {y})");
        }
    }

    /// Give the pointer back with the cursor where the engine's was. The hint goes
    /// before the destroy, since it applies when the lock lifts.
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
        *self.lock_request.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // Or the next lock would pass for dead before the compositor has answered.
        *self.lock_inactive_since.lock().unwrap_or_else(|e| e.into_inner()) = None;
        // Where the cursor went is not a movement the user made with it.
        super::input::MOUSE_MOTION.reset();
        if super::input::trace_mouse() {
            let how = if centre { " (canvas centre, committed)" } else { "" };
            tracing::trace!(target: "input::mouse", "pointer lock: released, cursor hinted to ({x}, {y}){how}");
        }
    }
}

/// Every input to the pointer-lock decision, for the control socket, since a
/// screenshot cannot show a pointer constraint. `engine` is the answer before the
/// right-drag latch; `requested` is Cordial's decision, `confirmed` the
/// compositor's.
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

fn report_lock_unanswered(request: &LockRequest, focused: Option<bool>) {
    if !LOCK_REFUSAL_REPORTED.swap(true, Ordering::Relaxed) {
        tracing::warn!(target: "wayland", "{}", request.unanswered(Instant::now(), focused, LOCK.on_canvas()));
    }
}

/// `locked` arrived, for `request` if one was waiting. Said once after the warning
/// above, which otherwise reads as if the pointer was never locked.
pub(super) fn report_late_lock(request: Option<LockRequest>) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if !LOCK_REFUSAL_REPORTED.load(Ordering::Relaxed) || SAID.swap(true, Ordering::Relaxed) {
        return;
    }
    match request.filter(|request| request.warned) {
        Some(request) => tracing::info!(
            target: "wayland",
            "the compositor locked the pointer after all, {:.1} s after it was asked",
            request.at.elapsed().as_secs_f32()
        ),
        None => tracing::info!(target: "wayland", "the compositor has locked the pointer, at a later request"),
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

    /// Only time with the window focused and the pointer over the game counts, and
    /// the limit is reported once.
    #[test]
    fn an_unanswered_lock_is_overdue_only_after_a_second_in_place() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut request = LockRequest::new(start, false, "the engine", Some(true), false);
        for tick in 1..=100 {
            assert!(!request.overdue(at(tick * 50), Some(true), false), "the pointer is elsewhere");
        }
        for tick in 101..=200 {
            assert!(!request.overdue(at(tick * 50), Some(false), true), "the window is not focused");
        }
        for tick in 201..=220 {
            assert!(!request.overdue(at(tick * 50), Some(true), true), "not a second yet");
        }
        assert!(request.overdue(at(221 * 50), Some(true), true));
        assert!(!request.overdue(at(222 * 50), Some(true), true), "once");
    }

    /// The pump was not there to read an answer while it was stalled.
    #[test]
    fn a_stall_is_not_a_second_without_an_answer() {
        let start = Instant::now();
        let mut request = LockRequest::new(start, true, "a camera drag", None, true);
        assert!(!request.overdue(start + Duration::from_secs(5), None, true));
        assert_eq!(request.waited, LockRequest::TICK);
    }

    #[test]
    fn the_warning_says_what_was_asked_and_where_the_pointer_was() {
        let start = Instant::now();
        let mut request = LockRequest::new(start, true, "a camera drag", Some(true), false);
        request.waited = Duration::from_millis(1_100);
        let said = request.unanswered(start + Duration::from_millis(3_500), None, true);
        for part in [
            "in 1.1 s of",
            "by a camera drag, on the toplevel, 3.5 s ago (window focused, pointer not over the game)",
            "Now: focus unknown, pointer over the game.",
        ] {
            assert!(said.contains(part), "{part:?} is not in {said:?}");
        }
    }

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
