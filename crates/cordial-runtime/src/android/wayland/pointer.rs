//! The `wl_pointer` listeners and what they send the engine.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, Ordering};

use super::drag_hold::{count_pointer_event, drag_hold, EVENTS_SINCE_FRAME, FRAME_WATCH_ACTIVE, LAST_COUNTED_EVENT_MS};
use super::pointer_lock::{
    AWAIT_ENGINE_UNLOCK_AFTER_RIGHT_DRAG, LAST_POINTER_BUTTONS, LOCK_WANTED_BEFORE_RIGHT_DRAG, POINTER_LOCK_ACTIVE,
    RIGHT_DRAG_LATCH_SINCE, SHIFT_DURING_RIGHT_DRAG,
};
use super::protocol::{PointerListener, WL_POINTER_SET_CURSOR};
use super::{current, WaylandWindow};

// ------------------------------------------------------------------ pointer
//
// `wl_fixed_t` is a 24.8 fixed-point number; `/256.0` is the exact inverse of
// how the compositor encoded it, per `wayland-util.h`'s own
// `wl_fixed_to_double`.
pub(super) fn fixed_to_f32(v: i32) -> f32 {
    v as f32 / 256.0
}

/// The scale the canvas is drawn at: `CORDIAL_RENDER_SCALE`, or the output's.
///
/// 1 without a viewport, because then nothing can tell the compositor that the
/// buffer is not the surface's size. Asks GTK, so main thread only.
pub(super) fn canvas_scale(host: &cordial_window::host_window::HostWindow, viewport: *mut c_void) -> f32 {
    static OVERRIDE: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
    if viewport.is_null() {
        return 1.0;
    }
    OVERRIDE.get_or_init(|| super::scale_override("CORDIAL_RENDER_SCALE")).unwrap_or_else(|| host.scale() as f32)
}

/// A logical length in physical pixels, rounded the way
/// `wp_fractional_scale_v1` asks for so the compositor need not resample.
pub(super) fn to_pixels(logical: i32, scale: f32) -> i32 {
    ((logical as f64 * scale as f64).round() as i32).max(1)
}

pub(super) fn pack_pointer_position(x: f32, y: f32) -> u64 {
    ((x.to_bits() as u64) << 32) | y.to_bits() as u64
}

fn unpack_pointer_position(position: u64) -> (f32, f32) {
    (f32::from_bits((position >> 32) as u32), f32::from_bits(position as u32))
}

/// Linux `input-event-codes.h` `BTN_*` values, which is what
/// `wl_pointer.button` reports — X11 numbers buttons 1/2/3 in click order,
/// Wayland reports the evdev code directly. `window.rs`'s equivalent table
/// has the fuller explanation of the primary/secondary/tertiary mismatch this
/// mirrors.
fn linux_button_to_android(button: u32) -> Option<i32> {
    const BTN_LEFT: u32 = 0x110;
    const BTN_RIGHT: u32 = 0x111;
    const BTN_MIDDLE: u32 = 0x112;
    const BTN_SIDE: u32 = 0x113;
    const BTN_EXTRA: u32 = 0x114;
    match button {
        BTN_LEFT => Some(super::input::BUTTON_PRIMARY),
        BTN_RIGHT => Some(super::input::BUTTON_SECONDARY),
        BTN_MIDDLE => Some(super::input::BUTTON_TERTIARY),
        BTN_SIDE => Some(super::input::BUTTON_BACK),
        BTN_EXTRA => Some(super::input::BUTTON_FORWARD),
        _ => None,
    }
}

impl WaylandWindow {
    pub(super) fn now_ms(&self) -> i64 {
        self.clock.elapsed().as_millis() as i64
    }

    pub(super) fn set_pointer_position(&self, x: f32, y: f32) {
        self.pointer_pos.store(pack_pointer_position(x, y), Ordering::Release);
    }

    pub(super) fn pointer_position(&self) -> (f32, f32) {
        unpack_pointer_position(self.pointer_pos.load(Ordering::Acquire))
    }

    pub(super) fn canvas_centre(&self) -> (f32, f32) {
        let (w, h, _) = self.geometry();
        (w as f32 / 2.0, h as f32 / 2.0)
    }

    fn dispatch_pointer_motion(&self, x: f32, y: f32) {
        self.set_pointer_position(x, y);
        let handle = self.active_handle.load(Ordering::Relaxed);
        let buttons = self.pointer_buttons.load(Ordering::Relaxed);
        let down_time = self.down_time_ms.load(Ordering::Relaxed);
        let now = self.now_ms();
        let action = if buttons != 0 { super::input::ACTION_MOVE } else { super::input::ACTION_HOVER_MOVE };
        if handle != 0 {
            super::input::deliver_mouse(handle, action, x, y, buttons, 0, now, down_time);
        }
        super::input::pass_mouse_move(x, y);
    }

    /// Release stranded buttons after dispatching the pending Wayland events.
    /// A canvas leave can be followed by a toplevel lock in the same batch;
    /// releasing inside that callback cuts off a held fire or aim button.
    pub(super) fn reconcile_pointer_buttons(&self) {
        // A release set aside with no `leave` behind it was the player's, and a
        // hold whose lock never arrived has waited long enough.
        let due = drag_hold().batch_end(
            self.now_ms(),
            POINTER_LOCK_ACTIVE.load(Ordering::Acquire),
            LAST_COUNTED_EVENT_MS.load(Ordering::Relaxed),
        );
        if due != 0 {
            self.release_buttons(due);
        }
        let owns_pointer = pointer_event_is_the_engines(
            POINTER_ON_CANVAS.load(Ordering::Acquire),
            POINTER_LOCK_ACTIVE.load(Ordering::Acquire),
        ) || drag_hold().holding();
        if !owns_pointer || dialog_in_front(self) || self.host.0.focused() == Some(false) {
            self.release_held_buttons();
        }
    }

    /// Tell the engine about each release before forgetting the held mask.
    /// Clearing only our copy leaves the engine firing or dragging after focus
    /// loss, with no real release left to correct it.
    fn release_held_buttons(&self) {
        let held = self.pointer_buttons.load(Ordering::Relaxed);
        self.release_buttons(held);
    }

    /// Release each of the buttons in `mask` that is believed down.
    pub(super) fn release_buttons(&self, mask: i32) {
        let held = self.pointer_buttons.load(Ordering::Relaxed) & mask;
        if held == 0 {
            return;
        }
        for button in [
            super::input::BUTTON_PRIMARY,
            super::input::BUTTON_SECONDARY,
            super::input::BUTTON_TERTIARY,
            super::input::BUTTON_BACK,
            super::input::BUTTON_FORWARD,
        ] {
            if held & button != 0 {
                if super::input::trace_mouse() {
                    tracing::trace!(target: "input::mouse", "pointer ownership lost holding {button}; releasing it");
                }
                self.dispatch_pointer_button(button, false);
            }
        }
    }

    fn dispatch_pointer_button(&self, android_button: i32, press: bool) {
        let (x, y) = self.pointer_position();
        let handle = self.active_handle.load(Ordering::Relaxed);
        let now = self.now_ms();

        if press {
            let before = self.pointer_buttons.fetch_or(android_button, Ordering::Relaxed);
            LAST_POINTER_BUTTONS.store(before | android_button, Ordering::Relaxed);
            if before == 0 {
                self.down_time_ms.store(now, Ordering::Relaxed);
            }
            let down_time = self.down_time_ms.load(Ordering::Relaxed);
            if handle != 0 {
                super::input::deliver_mouse_button(handle, true, before, android_button, x, y, now, down_time);
            }
        } else {
            drag_hold().forget(android_button);
            let before = self.pointer_buttons.fetch_and(!android_button, Ordering::Relaxed);
            LAST_POINTER_BUTTONS.store(before & !android_button, Ordering::Relaxed);
            let down_time = self.down_time_ms.load(Ordering::Relaxed);
            if handle != 0 {
                super::input::deliver_mouse_button(handle, false, before, android_button, x, y, now, down_time);
            }
        }

        // Every button, not only the primary one. The gate that used to stand
        // here dropped right and middle before they reached Roblox's own input
        // path, and a right-button drag is how a mouse turns the camera.
        //
        // **This is also why a right press outside a focused TextBox does not
        // blur it, and that is left alone.** Measured live, signed in, on
        // 2026-09-28: a left click outside a focused chat box blurs it
        // (`cordial_textbox` reports `focus=none` immediately); a right
        // press-drag-release at the same point leaves the box focused
        // (`focus` unchanged, same generation). The line above shows there is
        // no Cordial-side asymmetry to fix -- both buttons reach
        // `nativePassMouseButton` the same way, at the same coordinate, and
        // whether a click blurs a box is entirely the engine's own
        // `hideKeyboard`/focus-loss decision (see the comment on the key path
        // in `keyboard`, below the `pass_key_event` wrapper). `tools/sober-corpus`
        // has nothing on point either way -- issues #723, #970, #1176 and
        // #2106 are about unrelated focus and camera bugs -- so there is no
        // evidence Roblox's own client blurs a TextBox on a secondary click,
        // and forcing one here would be Cordial second-guessing the engine
        // for a convention (primary button dismisses a text field, secondary
        // does not) that holds on every desktop toolkit this side of the
        // platform boundary. Not changed.
        super::input::pass_mouse_button(x, y, press, android_button);

        // Do not wait for the next pump to capture a camera drag. Pointer
        // events are dispatched near the end of `pump`, while the periodic
        // lock synchronisation runs near its beginning; that left up to 50ms
        // in which a fast pointer could cross the canvas edge. The resulting
        // `leave` cleared `POINTER_ON_CANVAS`, so the following pump concluded
        // no drag wanted a lock and the real desktop cursor escaped while the
        // engine's drawn cursor remained centred. At this point the button
        // event still proves pointer focus on the canvas, which is exactly
        // when the compositor can honour `lock_pointer`.
        if android_button == super::input::BUTTON_SECONDARY {
            // See `lock_wanted_before_right_drag`. Recorded on the press,
            // because by the time the button comes up the engine's answer has
            // been contaminated by the drag itself and there is nothing left
            // to distinguish "was in first person" from "held right for a
            // second".
            if press {
                let already = super::input::engine_wants_pointer_lock() == Some(true)
                    && !AWAIT_ENGINE_UNLOCK_AFTER_RIGHT_DRAG.load(Ordering::Acquire);
                LOCK_WANTED_BEFORE_RIGHT_DRAG.store(already, Ordering::Release);
                SHIFT_DURING_RIGHT_DRAG.store(false, Ordering::Release);
            } else {
                // Shift pressed mid-drag engages shift lock, which is a real
                // lock and outlives the drag; without this the release would
                // discard it and the camera would come unstuck a moment after
                // the player asked for it to stick.
                let shift_locked = SHIFT_DURING_RIGHT_DRAG.load(Ordering::Acquire)
                    && super::input::engine_wants_pointer_lock() == Some(true);
                let survives = LOCK_WANTED_BEFORE_RIGHT_DRAG.load(Ordering::Acquire) || shift_locked;
                AWAIT_ENGINE_UNLOCK_AFTER_RIGHT_DRAG.store(!survives, Ordering::Release);
                RIGHT_DRAG_LATCH_SINCE.store(if survives { 0 } else { self.now_ms() }, Ordering::Relaxed);
                if !survives && super::input::trace_mouse() {
                    tracing::trace!(target: "input::mouse",
                        "pointer lock: right drag ended without a lock behind it; \
                         disregarding the engine's request until it reads false once"
                    );
                }
                LOCK_WANTED_BEFORE_RIGHT_DRAG.store(false, Ordering::Release);
                SHIFT_DURING_RIGHT_DRAG.store(false, Ordering::Release);
            }
            self.sync_pointer_lock_inner(true);
        } else if android_button == super::input::BUTTON_TERTIARY {
            self.sync_pointer_lock_inner(true);
        }
    }

    /// One `wl_pointer.axis` event, converted to detents and handed to the
    /// shared wheel path.
    fn dispatch_pointer_axis(&self, axis: u32, value: f32) {
        let Some((hscroll, vscroll)) = axis_to_notches(axis, value) else {
            return;
        };
        let (x, y) = self.pointer_position();
        let handle = self.active_handle.load(Ordering::Relaxed);
        super::input::wheel(handle, x, y, hscroll, vscroll, self.now_ms());
    }
}

/// `wl_pointer.axis`'s (axis, distance) as `(hscroll, vscroll)` in detents with
/// Android's signs, or `None` for an axis this does not know.
///
/// Wayland's positive is down and to the right; Android's two scroll axes are
/// positive *up* and to the right, so the vertical one is negated and the
/// horizontal one is not. Getting that backwards is the "scrolling goes the
/// wrong way" report, which is why the sign lives in its own tested function
/// rather than inline in an event handler no test can reach.
fn axis_to_notches(axis: u32, value: f32) -> Option<(f32, f32)> {
    const AXIS_VERTICAL_SCROLL: u32 = 0;
    const AXIS_HORIZONTAL_SCROLL: u32 = 1;
    let notches = value / WHEEL_AXIS_STEP;
    match axis {
        AXIS_VERTICAL_SCROLL => Some((0.0, -notches)),
        AXIS_HORIZONTAL_SCROLL => Some((notches, 0.0)),
        _ => None,
    }
}

/// How much `wl_pointer.axis` reports for one detent of a mouse wheel.
///
/// `INFERRED`, and the one number on the Wayland scroll path that is not read
/// off the wire. `wl_pointer.axis` carries a distance in surface coordinates;
/// the events that carry a *count* — `axis_discrete` (version 5) and
/// `axis_value120` (version 8) — never arrive here, because `wl_seat` is bound
/// at version 1 (see the `bind` call) and a child object's version is its
/// parent's. Raising that would make this exact, and would also change what
/// `wl_keyboard` sends, which is a separate change with its own testing.
///
/// 10.0 is what mutter and Weston both use as their axis step for a discrete
/// wheel click. A compositor that disagrees makes every notch scroll by the
/// wrong amount but still in the right direction, and `CORDIAL_WHEEL_SCALE`
/// corrects it without a rebuild.
const WHEEL_AXIS_STEP: f32 = 10.0;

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
pub(super) static POINTER_ON_CANVAS: AtomicBool = AtomicBool::new(false);

/// Whether a pointer event delivered on Cordial's own `wl_pointer` is the
/// engine's to receive.
///
/// The canvas subsurface holds pointer focus while the pointer is over it, and
/// [`POINTER_ON_CANVAS`] records that. But a confirmed lock that constrains the
/// *toplevel* — KWin and Hyprland up to 0.56, see [`constrain_toplevel`] —
/// moves pointer focus onto the parent window, so `POINTER_ON_CANVAS` reads
/// false for as long as shift lock or first person holds the cursor. Gating a handler on the
/// canvas alone therefore drops events that are plainly the engine's.
///
/// **That has now cost three separate features, one per commit.** It dropped
/// every relative sample, leaving the camera frozen under a lock that had
/// confirmed (issue #56, fixed in `relative::relative_pointer_motion`). The same gate
/// in [`pointer_button`] then dropped every click — the report was shift lock
/// "and I can't click" — and in [`pointer_axis`] every scroll notch. A
/// confirmed lock is the stronger proof of ownership: the cursor has nowhere
/// else to be, so the event cannot belong to the header bar it cannot reach.
///
/// **The click half is measured; the scroll half is `INFERRED`.** Confirmed on
/// Hyprland 0.56.2 on 2026-10-07: with shift lock engaged, a click that this
/// gate had been swallowing now reaches the engine and the game acts on it.
/// Scroll rides the identical gate and is reasoned from that alone, not
/// separately observed. The readback for a repeat is the `nativePassMouseButton`
/// line under `CORDIAL_LOG=input::mouse=trace`; the control is
/// `CORDIAL_POINTER_LOCK_SURFACE=canvas`, where the lock never confirms on
/// Hyprland and the pre-fix behaviour is what runs.
pub(super) fn pointer_event_is_the_engines(on_canvas: bool, lock_active: bool) -> bool {
    on_canvas || lock_active
}

fn route_pointer_button(owns_pointer: bool, held: i32, button: i32, press: bool) -> bool {
    let was_down = held & button != 0;
    if press {
        owns_pointer && !was_down
    } else {
        was_down
    }
}

/// Whether a web-view dialog of Cordial's own is in front of the engine.
///
/// **Stacking and input focus are decided separately, and only stacking was
/// being handled.** `webview_dialog_opened` lowers the canvas below the parent
/// surface so a dialog is visible at all -- that half works, which is why the
/// verification window can be seen. But Cordial runs its own `wl_pointer`
/// alongside GDK's and forwards to the engine on `POINTER_ON_CANVAS`, a flag
/// set from `pointer_enter`/`pointer_leave`. A dialog that opens while the
/// pointer is already over the canvas changes what is on top without the
/// pointer having moved, so the flag stays true and every motion and click goes
/// on reaching Roblox underneath.
///
/// Reported twice on 2026-08-28, the second time precisely enough to refute the
/// first explanation: "my cursor never hovers over the webview, its stuck
/// underneath the webview clicking on roblox stuff". A cursor that moves and
/// clicks is not a locked pointer -- a locked pointer has no position to move
/// -- so the pointer-lock gate added earlier that day is not this bug, and this
/// comment exists partly to stop somebody concluding it was.
///
/// **The text overlay is deliberately not included.** `text_overlay_visible` is
/// a small editor widget on one TextBox, not a modal covering the window, and
/// treating it the same way would stop every click anywhere else in the game
/// while somebody is typing. `sync_pointer_lock` does consult both, because
/// giving the cursor back to type is right in a way that swallowing all input
/// is not.
///
/// `INFERRED`: reasoned from this module and the pointer protocol, not observed
/// against a live verification dialog. If clicks still land on the game
/// underneath one, this is the first thing to doubt, and
/// `CORDIAL_LOG=input::mouse=trace` prints when it engages.
pub(super) fn dialog_in_front(w: &WaylandWindow) -> bool {
    w.open_web_view_dialogs.load(Ordering::SeqCst) > 0
}

/// Whether *anything* of Cordial's own is drawn over the engine — a web-view
/// dialog or the text editor.
///
/// Broader than [`dialog_in_front`] and deliberately a separate question. That
/// one governs whether pointer *input* reaches the engine, and the editor is
/// excluded from it on purpose: it is a widget on one TextBox, not a modal, and
/// swallowing every click in the game while somebody types would be worse than
/// the bug it fixed. This one governs whether the *cursor is drawn*, where the
/// answer for both is the same — if the thing under the pointer is a GTK
/// widget, the user needs to see where they are pointing.
///
/// `sync_pointer_lock` computed this inline and `pointer_enter` did not consult
/// it at all, which is how the cursor came to be hidden over a dialog.
pub(super) fn cordial_ui_in_front(w: &WaylandWindow) -> bool {
    dialog_in_front(w) || w.text_overlay_visible.load(Ordering::SeqCst)
}

unsafe extern "C" fn pointer_enter(
    _data: *mut c_void,
    pointer: *mut c_void,
    serial: u32,
    surface: *mut c_void,
    x: i32,
    y: i32,
) {
    let Some(w) = current() else { return };
    let ours = std::ptr::eq(surface, w.surface);
    POINTER_ON_CANVAS.store(ours, Ordering::Release);
    if !ours {
        return;
    }
    // Arriving somewhere is not moving there. `pass_mouse_move` reports how far
    // the pointer travelled, and the distance from wherever it was when it last
    // left the canvas is not a movement the user made.
    super::input::reset_mouse_delta();
    super::input::forget_pending_unlocked_delta();
    // **Hide it, and unconditionally.** Roblox draws its own cursor into the
    // canvas, so the host one is a second cursor half a frame behind it.
    //
    // **This is the only place that can hide it, and a detour through GTK
    // established why.** Setting `none` on the canvas *widget* was tried and
    // does nothing: `host_window::refresh_input_region` punches the canvas out
    // of the parent's input region, so over the canvas the compositor gives
    // pointer focus to this subsurface -- which GDK did not create and knows
    // nothing about. GTK's hit testing never runs there, so its widget cursor
    // is never consulted. Removing this line on that reasoning deleted the
    // only thing that worked, and the report came straight back: "I still see
    // the system cursor".
    //
    // No `cordial_ui_in_front` check, and that is deliberate rather than a
    // simplification. While a web-view dialog is up the parent claims the whole
    // surface (see `webview_dialog_opened`), so pointer focus never reaches
    // this subsurface and this never fires -- the dialog gets an ordinary
    // cursor from GTK because GTK genuinely owns the pointer there. Gating
    // this as well would be a second answer to a question already answered one
    // layer down, and the two could disagree.
    //
    // The text editor is the other case GTK really does own: its rectangle is
    // unioned *back into* the parent's input region, so GDK has focus over it
    // and its widget cursor applies. That is why hovering a focused box used
    // to spawn a pointer, and why the fix for that one is on the widget rather
    // than here.
    w.hide_pointer(pointer, serial);
    // Subsurface coordinates are relative to the subsurface, so these are
    // already canvas-local — no offset for the header bar has to be
    // subtracted anywhere, which is the main practical reason to let the
    // compositor do this rather than translating window coordinates by hand.
    //
    // Canvas-local is *logical*; the engine's surface is physical. Everything
    // that reaches `super::input` goes through this multiplication for that
    // reason — see [`WaylandWindow::scale`].
    let scale = w.scale();
    w.dispatch_pointer_motion(fixed_to_f32(x) * scale, fixed_to_f32(y) * scale);
}
unsafe extern "C" fn pointer_leave(_data: *mut c_void, _pointer: *mut c_void, _serial: u32, _surface: *mut c_void) {
    // A leave is not necessarily a lost gesture: the toplevel may be taking
    // focus for a lock. Reconcile held buttons after the event batch, once its
    // enter/locked/unlocked callbacks have supplied the new ownership state.
    // INFERRED as the cause of intermittent shooting loss on Hyprland; the
    // button routing is unit-tested, but this needs an in-experience repeat.
    POINTER_ON_CANVAS.store(false, Ordering::Release);
    super::input::reset_mouse_delta();
    super::input::forget_pending_unlocked_delta();
    if let Some(w) = current() {
        let promoted = drag_hold().left_canvas(w.now_ms());
        if promoted != 0 && super::input::trace_mouse() {
            tracing::trace!(target: "input::mouse",
                "pointer lock: the canvas lost focus with the release ({promoted}); \
                 that was the compositor's, so the drag is still held"
            );
        }
    }
}
unsafe extern "C" fn pointer_motion(_data: *mut c_void, _pointer: *mut c_void, _time: u32, x: i32, y: i32) {
    // Before any early return: the stale-delta flush asks whether a relative
    // sample belongs to a motion, and that does not depend on where it landed.
    super::input::note_pointer_motion();
    if !POINTER_ON_CANVAS.load(Ordering::Acquire) {
        return;
    }
    if let Some(w) = current() {
        if dialog_in_front(w) {
            return;
        }
        let scale = w.scale();
        w.dispatch_pointer_motion(fixed_to_f32(x) * scale, fixed_to_f32(y) * scale);
    }
}
unsafe extern "C" fn pointer_button(
    _data: *mut c_void,
    _pointer: *mut c_void,
    _serial: u32,
    _time: u32,
    button: u32,
    state: u32,
) {
    let Some(w) = current() else { return };
    let Some(android_button) = linux_button_to_android(button) else { return };
    let owns_pointer = pointer_event_is_the_engines(
        POINTER_ON_CANVAS.load(Ordering::Acquire),
        POINTER_LOCK_ACTIVE.load(Ordering::Acquire),
    ) && !dialog_in_front(w);
    // A press of a camera button already believed down means its release went
    // by unseen -- the compositor took it, and the frame that would have said so
    // did not arrive. Tell the engine now, or the press below is refused as a
    // duplicate and the drag it starts never begins.
    if state == 1 {
        let stale = drag_hold().press(android_button);
        if stale != 0 {
            tracing::debug!(
                target: "wayland",
                "a camera button was pressed that was still believed held \
                 after the compositor released it for the lock; ending that drag first"
            );
            w.dispatch_pointer_button(stale, false);
        }
    }
    // A release belongs to whoever received its press, even if the lock or
    // focus changed meanwhile. Conversely, a release for GTK's press is not
    // an engine event, and a duplicate press must not restart a held gesture.
    if !route_pointer_button(owns_pointer, w.pointer_buttons.load(Ordering::Relaxed), android_button, state == 1) {
        if state == 1 && dialog_in_front(w) && super::input::trace_mouse() {
            tracing::trace!(target: "input::mouse", "click withheld from the engine: a web-view dialog is in front");
        }
        return;
    }
    // Hyprland's release for a button held under a lock it is just activating:
    // set aside until the `leave` that follows it says whose it was. See
    // [`DragHold`].
    if state == 0 {
        let pending = !w.locked_pointer.lock().unwrap_or_else(|e| e.into_inner()).is_null()
            && !POINTER_LOCK_ACTIVE.load(Ordering::Acquire);
        if drag_hold().release(android_button, pending, FRAME_WATCH_ACTIVE.load(Ordering::Acquire)) {
            if super::input::trace_mouse() {
                tracing::trace!(target: "input::mouse",
                    "pointer lock: camera button released while the lock is pending; \
                     waiting to see whether the canvas loses focus with it"
                );
            }
            return;
        }
    }
    w.dispatch_pointer_button(android_button, state == 1);
}
/// The scroll wheel. Filtered by surface like every other pointer event: the
/// header bar is GTK's, and a scroll over it is not the engine's to see.
unsafe extern "C" fn pointer_axis(_data: *mut c_void, _pointer: *mut c_void, _time: u32, axis: u32, value: i32) {
    // Same toplevel-lock gap as `pointer_button`: scroll while shift lock or
    // first person holds the cursor was dropped because the canvas no longer
    // has pointer focus. See `pointer_event_is_the_engines`.
    if !pointer_event_is_the_engines(
        POINTER_ON_CANVAS.load(Ordering::Acquire),
        POINTER_LOCK_ACTIVE.load(Ordering::Acquire),
    ) {
        return;
    }
    if let Some(w) = current() {
        if dialog_in_front(w) {
            return;
        }
        w.dispatch_pointer_axis(axis, fixed_to_f32(value));
    }
}
// `frame`/`axis_source`/`axis_stop`/`axis_discrete`/`axis_value120`/
// `axis_relative_direction` — see `PointerListener`'s own comment for why
// these slots must exist. They stay empty even now that scroll works: none of
// them is delivered to a version 1 `wl_pointer`, so an implementation here
// could never be tested and would be a claim rather than a result.
unsafe extern "C" fn pointer_frame(_data: *mut c_void, _pointer: *mut c_void) {}
unsafe extern "C" fn pointer_axis_source(_data: *mut c_void, _pointer: *mut c_void, _axis_source: u32) {}
unsafe extern "C" fn pointer_axis_stop(_data: *mut c_void, _pointer: *mut c_void, _time: u32, _axis: u32) {}
unsafe extern "C" fn pointer_axis_discrete(_data: *mut c_void, _pointer: *mut c_void, _axis: u32, _discrete: i32) {}
unsafe extern "C" fn pointer_axis_value120(_data: *mut c_void, _pointer: *mut c_void, _axis: u32, _value120: i32) {}
unsafe extern "C" fn pointer_axis_relative_direction(
    _data: *mut c_void,
    _pointer: *mut c_void,
    _axis: u32,
    _direction: u32,
) {
}

pub(super) static POINTER_LISTENER: PointerListener = PointerListener {
    enter: pointer_enter,
    leave: pointer_leave,
    motion: pointer_motion,
    button: pointer_button,
    axis: pointer_axis,
    frame: pointer_frame,
    axis_source: pointer_axis_source,
    axis_stop: pointer_axis_stop,
    axis_discrete: pointer_axis_discrete,
    axis_value120: pointer_axis_value120,
    axis_relative_direction: pointer_axis_relative_direction,
};

// -------------------------------------------------- the frame-watching pointer
//
// A second `wl_seat` bound at version 5, and a pointer taken from it, whose only
// job is to receive `wl_pointer.frame`. Cordial's own pointer is version 1
// because the seat it was taken from is, and a child object cannot be newer than
// its parent; raising that seat would also change what the keyboard and touch
// objects deliver, which is a separate change with its own testing. Binding a
// global twice gives independent objects, so this one costs the others nothing.
//
// It exists for one fact: on Hyprland the physical release of a camera button
// is never reported once the lock has activated, and a frame with nothing in
// it is the only trace it leaves. See [`DragHold`].

/// Every event other than `frame` counts as "something happened", because the
/// question asked of a frame is only whether it closed an empty batch.
unsafe extern "C" fn watch_enter(_: *mut c_void, _: *mut c_void, _: u32, _: *mut c_void, _: i32, _: i32) {
    count_pointer_event();
}
unsafe extern "C" fn watch_leave(_: *mut c_void, _: *mut c_void, _: u32, _: *mut c_void) {
    count_pointer_event();
}
unsafe extern "C" fn watch_motion(_: *mut c_void, _: *mut c_void, _: u32, _: i32, _: i32) {
    count_pointer_event();
}
unsafe extern "C" fn watch_button(_: *mut c_void, _: *mut c_void, _: u32, _: u32, _: u32, _: u32) {
    count_pointer_event();
}
unsafe extern "C" fn watch_axis(_: *mut c_void, _: *mut c_void, _: u32, _: u32, _: i32) {
    count_pointer_event();
}
unsafe extern "C" fn watch_axis_source(_: *mut c_void, _: *mut c_void, _: u32) {
    count_pointer_event();
}
unsafe extern "C" fn watch_axis_stop(_: *mut c_void, _: *mut c_void, _: u32, _: u32) {
    count_pointer_event();
}
unsafe extern "C" fn watch_axis_discrete(_: *mut c_void, _: *mut c_void, _: u32, _: i32) {
    count_pointer_event();
}
unsafe extern "C" fn watch_axis_value120(_: *mut c_void, _: *mut c_void, _: u32, _: i32) {
    count_pointer_event();
}
unsafe extern "C" fn watch_axis_relative_direction(_: *mut c_void, _: *mut c_void, _: u32, _: u32) {
    count_pointer_event();
}
unsafe extern "C" fn watch_frame(_: *mut c_void, _: *mut c_void) {
    let events = EVENTS_SINCE_FRAME.swap(0, Ordering::AcqRel);
    let Some(w) = current() else { return };
    let released = drag_hold().frame(events, POINTER_LOCK_ACTIVE.load(Ordering::Acquire));
    if released != 0 {
        if super::input::trace_mouse() {
            tracing::trace!(target: "input::mouse",
                "pointer lock: a frame with no event in it while a camera button is \
                 held for the lock ({released}); that is the physical release, ending the drag"
            );
        }
        w.release_buttons(released);
    }
}

pub(super) static WATCH_POINTER_LISTENER: PointerListener = PointerListener {
    enter: watch_enter,
    leave: watch_leave,
    motion: watch_motion,
    button: watch_button,
    axis: watch_axis,
    frame: watch_frame,
    axis_source: watch_axis_source,
    axis_stop: watch_axis_stop,
    axis_discrete: watch_axis_discrete,
    axis_value120: watch_axis_value120,
    axis_relative_direction: watch_axis_relative_direction,
};

impl WaylandWindow {
    /// Hide the host cursor for as long as the pointer is on the canvas.
    ///
    /// `wl_pointer.set_cursor` with a null surface is the protocol's "draw no
    /// cursor", and it is scoped to the enter serial it is sent with -- which
    /// is why this lives in `pointer_enter` and not somewhere it could be
    /// called at leisure.
    ///
    /// `CORDIAL_SHOW_CURSOR=1` restores it, for debugging input.
    fn hide_pointer(&self, pointer: *mut c_void, serial: u32) {
        if pointer.is_null() || std::env::var_os("CORDIAL_SHOW_CURSOR").is_some() {
            return;
        }
        // SAFETY: `pointer` is the live `wl_pointer` this event arrived on, and
        // the argument list matches `set_cursor`'s `uoii` signature.
        unsafe {
            (self.wl.marshal_flags)(
                pointer,
                WL_POINTER_SET_CURSOR,
                std::ptr::null(),
                1,
                0,
                serial,
                std::ptr::null_mut::<c_void>(),
                0i32,
                0i32,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_confirmed_lock_makes_a_pointer_event_the_engines() {
        // On the canvas is the engine's whether or not a lock is held.
        assert!(pointer_event_is_the_engines(true, false));
        assert!(pointer_event_is_the_engines(true, true));
        // Off the canvas with a lock confirmed is the toplevel-lock case: the
        // focus moved to the parent window but the cursor is captured, so the
        // event is still the engine's. This is the one that used to return
        // false and drop the click.
        assert!(pointer_event_is_the_engines(false, true));
        // Off the canvas with no lock is the header bar's click, which is what
        // the flag was added to keep the engine from seeing.
        assert!(!pointer_event_is_the_engines(false, false));
    }

    #[test]
    fn a_release_follows_its_press_across_pointer_ownership_changes() {
        use super::super::input::{BUTTON_PRIMARY, BUTTON_SECONDARY};
        let mut held = 0;
        let mut event = |owns, button, press| {
            let routed = route_pointer_button(owns, held, button, press);
            if routed {
                if press {
                    held |= button;
                } else {
                    held &= !button;
                }
            }
            routed
        };
        assert!(event(true, BUTTON_PRIMARY, true));
        assert!(event(true, BUTTON_SECONDARY, true));
        // Losing focus between aim/fire and release must finish both presses.
        assert!(event(false, BUTTON_SECONDARY, false));
        assert!(event(false, BUTTON_PRIMARY, false));
        assert!(!event(false, BUTTON_PRIMARY, false));
        // A titlebar press and its release must both stay with GTK, even if
        // the pointer reaches the canvas between the two.
        assert!(!event(false, BUTTON_PRIMARY, true));
        assert!(!event(true, BUTTON_PRIMARY, false));
        // A later gesture must still start, once, and end normally.
        assert!(event(true, BUTTON_PRIMARY, true));
        assert!(!event(true, BUTTON_PRIMARY, true));
        assert!(event(true, BUTTON_PRIMARY, false));
        assert_eq!(held, 0);
    }

    #[test]
    fn a_fractional_scale_gives_the_panels_own_pixels() {
        // 2560x1440 at 125%, which GTK's integer scale rendered at 4096x2304.
        assert_eq!((to_pixels(2048, 1.25), to_pixels(1152, 1.25)), (2560, 1440));
        assert_eq!(to_pixels(1023, 1.5), 1535);
        assert_eq!(to_pixels(1, 0.25), 1);
    }

    #[test]
    fn pointer_positions_and_side_buttons_keep_their_meaning() {
        let position = pack_pointer_position(123.5, -45.25);
        assert_eq!(unpack_pointer_position(position), (123.5, -45.25));

        assert_eq!(linux_button_to_android(0x110), Some(super::super::input::BUTTON_PRIMARY));
        assert_eq!(linux_button_to_android(0x111), Some(super::super::input::BUTTON_SECONDARY));
        assert_eq!(linux_button_to_android(0x112), Some(super::super::input::BUTTON_TERTIARY));
        assert_eq!(linux_button_to_android(0x113), Some(super::super::input::BUTTON_BACK));
        assert_eq!(linux_button_to_android(0x114), Some(super::super::input::BUTTON_FORWARD));
    }

    #[test]
    fn scrolling_down_reports_a_negative_vertical_notch() {
        // Wayland's positive is down; Android's AXIS_VSCROLL positive is away
        // from the user. A sign error here is not subtle to a person — the page
        // goes the wrong way — but it is invisible to a build, so it is pinned.
        let (h, v) = axis_to_notches(0, WHEEL_AXIS_STEP).expect("vertical axis is known");
        assert_eq!((h, v), (0.0, -1.0));
        let (h, v) = axis_to_notches(0, -WHEEL_AXIS_STEP).expect("vertical axis is known");
        assert_eq!((h, v), (0.0, 1.0));
        // Horizontal keeps Wayland's sign, because both call right positive.
        let (h, v) = axis_to_notches(1, WHEEL_AXIS_STEP).expect("horizontal axis is known");
        assert_eq!((h, v), (1.0, 0.0));
        // A third axis is not a thing `wl_pointer` has; inventing a meaning for
        // one would scroll on an event that said nothing about scrolling.
        assert!(axis_to_notches(2, WHEEL_AXIS_STEP).is_none());
    }
}
