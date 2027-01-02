//! The `wl_pointer` listeners and what they send the engine.

use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::Mutex;

use super::lock_state::LOCK;
use super::protocol::{PointerListener, WL_POINTER_SET_CURSOR, WL_SEAT_GET_POINTER};
use super::{current, WaylandWindow};
use crate::android::input::{pack_mouse_position, unpack_mouse_position};

// ------------------------------------------------------------------ pointer
//
// `wl_fixed_t` is 24.8 fixed point.
pub(super) fn fixed_to_f32(v: i32) -> f32 {
    v as f32 / 256.0
}

/// What `CORDIAL_RENDER_SCALE` asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
enum RenderScale {
    /// `1.5`: pixels per logical pixel, whatever the output's scale.
    Fixed(f32),
    /// `75%`, which is what Settings sends: a share of the output's own scale.
    OfOutput(f32),
}

fn parse_render_scale(value: &str) -> Option<RenderScale> {
    match value.trim().strip_suffix('%') {
        Some(percent) => {
            let share = percent.trim().parse::<f32>().ok()? / 100.0;
            (share > 0.0 && share <= 8.0).then_some(RenderScale::OfOutput(share))
        }
        None => super::parse_scale(value).map(RenderScale::Fixed),
    }
}

/// `share` of the output's scale, held to what a canvas covering `monitor`
/// (logical) can be drawn at. By the monitor, because the density is settled once
/// and must not move with a resize. 8192 px is 200% of a 4K screen, as the
/// driver's limit is not known until the engine loads one.
fn share_of_output(share: f32, output: f32, monitor: Option<(i32, i32)>) -> f32 {
    const LONGEST_SIDE_PX: f32 = 8192.0;
    let ceiling = monitor.map_or(f32::INFINITY, |(w, h)| LONGEST_SIDE_PX / w.max(h).max(1) as f32);
    // Never below 100%, which a screen can always show.
    (output * share).min(ceiling.max(output))
}

/// The canvas scale: `CORDIAL_RENDER_SCALE`, or that of the output the window
/// opened on. 1 without a viewport, which is what tells the compositor the
/// buffer's size. Main thread only, as it asks GTK.
pub(super) fn canvas_scale(host: &cordial_window::host_window::HostWindow, viewport: *mut c_void) -> f32 {
    static OVERRIDE: std::sync::OnceLock<Option<RenderScale>> = std::sync::OnceLock::new();
    static SCALE: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    if viewport.is_null() {
        return 1.0;
    }
    let setting = *OVERRIDE.get_or_init(|| super::scale_override("CORDIAL_RENDER_SCALE", parse_render_scale));
    settled_scale(&SCALE, setting, host.scale() as f32, host.monitor_size())
}

/// The scale the first call works out, kept for the run. The engine reads its
/// density once, so a canvas that followed the window to an output with another
/// scale would change the size of Roblox's interface (#769).
fn settled_scale(
    held: &std::sync::OnceLock<f32>,
    setting: Option<RenderScale>,
    output: f32,
    monitor: Option<(i32, i32)>,
) -> f32 {
    *held.get_or_init(|| match setting {
        Some(RenderScale::Fixed(scale)) => scale,
        Some(RenderScale::OfOutput(share)) => share_of_output(share, output, monitor),
        None => output,
    })
}

/// A logical length in physical pixels, rounded the way
/// `wp_fractional_scale_v1` asks for so the compositor need not resample.
pub(super) fn to_pixels(logical: i32, scale: f32) -> i32 {
    ((logical as f64 * scale as f64).round() as i32).max(1)
}

/// `wl_pointer.button` reports evdev `BTN_*` codes; see `x11/events.rs`'s table for
/// the primary/secondary/tertiary mismatch.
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
    /// Listen to the seat's pointer, unless there is one already. The cursor is
    /// hidden in `pointer_enter`, which has the serial; capture is GDK's and
    /// follows in `bind_relative_pointer`.
    pub(super) fn bind_pointer(&self) {
        if !self.pointer.load(Ordering::Relaxed).is_null() {
            return;
        }
        let interface = self.wl.pointer_interface;
        let pointer = self.bind_seat_device(self.seat, WL_SEAT_GET_POINTER, interface, 1, &POINTER_LISTENER);
        self.pointer.store(pointer, Ordering::Relaxed);
        if !self.wheel_seat.is_null() {
            let wheel =
                self.bind_seat_device(self.wheel_seat, WL_SEAT_GET_POINTER, interface, 8, &WHEEL_POINTER_LISTENER);
            self.wheel_pointer.store(wheel, Ordering::Relaxed);
        }
        if self.watch_seat.is_null() {
            return;
        }
        let watch = self.bind_seat_device(self.watch_seat, WL_SEAT_GET_POINTER, interface, 5, &WATCH_POINTER_LISTENER);
        if !watch.is_null() {
            self.watch_pointer.store(watch, Ordering::Relaxed);
            LOCK.watch_frames();
            tracing::info!(
                target: "wayland",
                "Hyprland takes the camera button away when the pointer lock \
                 activates and never reports its release; a version-5 pointer is watching for \
                 the frame that does, so right-drag can hold the lock"
            );
        }
    }

    /// The seat has no pointer any more: nothing is over the canvas, nothing is
    /// captured and no button is down, whether or not the compositor said so.
    pub(super) fn drop_pointer(&self) {
        if self.pointer.load(Ordering::Relaxed).is_null() {
            return;
        }
        LOCK.set_on_canvas(false);
        super::input::MOUSE_MOTION.reset();
        self.release_pointer();
        // Before the buttons, whose release asks whether to take the lock again.
        self.drop_relative_pointer();
        self.release_held_buttons();
        self.drop_seat_device(&self.pointer);
        self.drop_seat_device(&self.watch_pointer);
        self.drop_seat_device(&self.wheel_pointer);
        *wheel_frame() = WheelFrame::default();
    }

    pub(super) fn now_ms(&self) -> i64 {
        self.clock.elapsed().as_millis() as i64
    }

    pub(super) fn set_pointer_position(&self, x: f32, y: f32) {
        self.pointer_pos.store(pack_mouse_position(x, y), Ordering::Release);
    }

    pub(super) fn pointer_position(&self) -> (f32, f32) {
        unpack_mouse_position(self.pointer_pos.load(Ordering::Acquire))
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
        let due = LOCK.hold().batch_end(self.now_ms(), LOCK.active(), LOCK.last_counted_event_ms());
        if due != 0 {
            self.release_buttons(due);
        }
        let owns_pointer = LOCK.owns_pointer() || LOCK.hold().holding();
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
            LOCK.note_buttons(before | android_button);
            if before == 0 {
                self.down_time_ms.store(now, Ordering::Relaxed);
            }
            let down_time = self.down_time_ms.load(Ordering::Relaxed);
            if handle != 0 {
                super::input::deliver_mouse_button(handle, true, before, android_button, x, y, now, down_time);
            }
        } else {
            LOCK.hold().forget(android_button);
            let before = self.pointer_buttons.fetch_and(!android_button, Ordering::Relaxed);
            LOCK.note_buttons(before & !android_button);
            let down_time = self.down_time_ms.load(Ordering::Relaxed);
            if handle != 0 {
                super::input::deliver_mouse_button(handle, false, before, android_button, x, y, now, down_time);
            }
        }

        // Every button: a right-button drag is how a mouse turns the camera. A right
        // press outside a focused TextBox does not blur it, and that is the engine's
        // decision and not a missing event here. Left alone.
        super::input::pass_mouse_button(x, y, press, android_button);

        // Capture a camera drag now, not at the next pump: in 50 ms a fast pointer
        // leaves the canvas, and only now is pointer focus on it proven.
        if android_button == super::input::BUTTON_SECONDARY {
            // Recorded on the press: once the button comes up, the engine's answer may
            // be the drag's own doing.
            let engine_wants = || super::input::engine_wants_pointer_lock() == Some(true);
            if press {
                LOCK.right_pressed(engine_wants());
            } else {
                LOCK.right_released(engine_wants, || self.now_ms());
            }
            self.sync_pointer_lock_inner(true);
        } else if android_button == super::input::BUTTON_TERTIARY {
            self.sync_pointer_lock_inner(true);
        }
    }

    /// One `wl_pointer.axis` event from the version 1 pointer, converted to detents and handed to the
    /// shared wheel path.
    fn dispatch_pointer_axis(&self, axis: u32, value: f32) {
        let Some((hscroll, vscroll)) = axis_to_notches(axis, value) else {
            return;
        };
        self.send_wheel(hscroll, vscroll);
    }

    fn send_wheel(&self, hscroll: f32, vscroll: f32) {
        let (x, y) = self.pointer_position();
        let handle = self.active_handle.load(Ordering::Relaxed);
        super::input::wheel(handle, x, y, hscroll, vscroll, self.now_ms());
    }
}

/// `wl_pointer.axis`'s (axis, distance) as `(hscroll, vscroll)` in detents with
/// Android's signs, or `None` for an axis this does not know.
///
/// Wayland's positive is down and to the right, Android's is up and to the right, so
/// only the vertical one is negated.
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

/// `wl_pointer.axis` units per wheel detent where the compositor does not count
/// detents for us. Mutter sends 10 a click; KWin passes libinput's 15 degrees
/// through, so there it counts a click as 1.5. [`WheelFrame`] is exact.
const WHEEL_AXIS_STEP: f32 = 10.0;

/// One `wl_pointer.frame`'s worth of scrolling, per axis (vertical, horizontal).
#[derive(Default)]
struct WheelFrame {
    distance: [f32; 2],
    value120: [i32; 2],
}

impl WheelFrame {
    /// `(hscroll, vscroll)` as [`axis_to_notches`] reports them, and empties the
    /// frame. A wheel is counted from `axis_value120`, 120 to a detent; a
    /// touchpad sends none and is measured by distance.
    fn take(&mut self) -> (f32, f32) {
        let frame = std::mem::take(self);
        let [v, h] = [0, 1].map(|axis| match frame.value120[axis] {
            0 => frame.distance[axis] / WHEEL_AXIS_STEP,
            counted => counted as f32 / 120.0,
        });
        (h, -v)
    }
}

static WHEEL_FRAME: Mutex<WheelFrame> = Mutex::new(WheelFrame { distance: [0.0; 2], value120: [0; 2] });

fn wheel_frame() -> std::sync::MutexGuard<'static, WheelFrame> {
    WHEEL_FRAME.lock().unwrap_or_else(|e| e.into_inner())
}

unsafe extern "C" fn wheel_axis(_: *mut c_void, _: *mut c_void, _: u32, axis: u32, value: i32) {
    if let Some(distance) = wheel_frame().distance.get_mut(axis as usize) {
        *distance += fixed_to_f32(value);
    }
}
unsafe extern "C" fn wheel_value120(_: *mut c_void, _: *mut c_void, axis: u32, value120: i32) {
    if let Some(total) = wheel_frame().value120.get_mut(axis as usize) {
        *total += value120;
    }
}
/// Filtered as [`pointer_axis`] is. The frame is taken first, so scrolling over
/// the header bar is not saved up for the canvas.
unsafe extern "C" fn wheel_done(_: *mut c_void, _: *mut c_void) {
    let (hscroll, vscroll) = wheel_frame().take();
    if (hscroll == 0.0 && vscroll == 0.0) || !LOCK.owns_pointer() {
        return;
    }
    if let Some(w) = current()
        && !dialog_in_front(w)
    {
        w.send_wheel(hscroll, vscroll);
    }
}

/// The wheel-counting pointer: its own `wl_seat` at version 8, the first with
/// `axis_value120`, so that Cordial's seat keeps its version. Only the scroll
/// events are read; everything else arrives on Cordial's own pointer.
pub(super) static WHEEL_POINTER_LISTENER: PointerListener = PointerListener {
    enter: unused_enter,
    leave: unused_leave,
    motion: unused_motion,
    button: unused_button,
    axis: wheel_axis,
    frame: wheel_done,
    axis_source: pointer_axis_source,
    axis_stop: pointer_axis_stop,
    axis_discrete: pointer_axis_discrete,
    axis_value120: wheel_value120,
    axis_relative_direction: pointer_axis_relative_direction,
};
unsafe extern "C" fn unused_enter(_: *mut c_void, _: *mut c_void, _: u32, _: *mut c_void, _: i32, _: i32) {}
unsafe extern "C" fn unused_leave(_: *mut c_void, _: *mut c_void, _: u32, _: *mut c_void) {}
unsafe extern "C" fn unused_motion(_: *mut c_void, _: *mut c_void, _: u32, _: i32, _: i32) {}
unsafe extern "C" fn unused_button(_: *mut c_void, _: *mut c_void, _: u32, _: u32, _: u32, _: u32) {}

/// Whether an event on Cordial's `wl_pointer` is the engine's.
///
/// `on_canvas` alone is not enough: a confirmed lock on the toplevel moves focus
/// to the parent, and gating on it drops motion, clicks and scrolling in shift
/// lock and first person. Clicks confirmed on Hyprland 0.56; scrolling
/// `INFERRED`.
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

/// Whether a web-view dialog is in front of the engine. It does not move the
/// pointer, so `on_canvas` stays true and clicks would reach Roblox beneath it.
///
/// The text editor is left out, or no click in the game would work while typing;
/// `sync_pointer_lock` consults both ([`cordial_ui_in_front`]). `INFERRED`, not
/// seen with a live verification dialog.
pub(super) fn dialog_in_front(w: &WaylandWindow) -> bool {
    w.open_web_view_dialogs.load(Ordering::SeqCst) > 0
}

/// Whether anything of Cordial's own is drawn over the engine: a web-view dialog or the
/// text editor. The question for giving the cursor back, where [`dialog_in_front`] is
/// the one for withholding input.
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
    LOCK.set_on_canvas(ours);
    if !ours {
        return;
    }
    // Arriving somewhere is not moving there: the distance from where the pointer last
    // left the canvas is not a movement the user made.
    super::input::MOUSE_MOTION.reset();
    // Roblox draws its own cursor. This is the only place that can hide ours: the
    // compositor gives pointer focus to this subsurface, which GDK knows nothing
    // about, so a GTK `none` cursor does nothing.
    w.hide_pointer(pointer, serial);
    // Canvas-local already, so no offset for the header bar. They are logical and the
    // engine's surface is physical; see [`WaylandWindow::scale`].
    let scale = w.scale();
    w.dispatch_pointer_motion(fixed_to_f32(x) * scale, fixed_to_f32(y) * scale);
}
unsafe extern "C" fn pointer_leave(_data: *mut c_void, _pointer: *mut c_void, _serial: u32, _surface: *mut c_void) {
    // A leave may only be the toplevel taking focus for a lock, so held buttons
    // are reconciled after the event batch. `INFERRED` as the cause of lost shots
    // on Hyprland.
    LOCK.set_on_canvas(false);
    super::input::MOUSE_MOTION.reset();
    if let Some(w) = current() {
        let promoted = LOCK.hold().left_canvas(w.now_ms());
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
    super::input::MOUSE_MOTION.note_motion();
    if !LOCK.on_canvas() {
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
    let owns_pointer = LOCK.owns_pointer() && !dialog_in_front(w);
    // A press of a camera button already believed down means its release went by
    // unseen. Tell the engine now, or the press below is refused as a duplicate and the
    // drag it starts never begins.
    if state == 1 {
        let stale = LOCK.hold().press(android_button);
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
    // Hyprland's release for a button held under a lock it is just activating: set
    // aside until the `leave` or frame that follows says whose it was. See
    // [`DragHold`](super::drag_hold::DragHold).
    if state == 0 {
        let pending = !w.locked_pointer.lock().unwrap_or_else(|e| e.into_inner()).is_null() && !LOCK.active();
        if LOCK.hold().release(android_button, pending, LOCK.frame_watch()) {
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
    if !LOCK.owns_pointer() {
        return;
    }
    if let Some(w) = current() {
        // The wheel pointer, where there is one, is sent the same scroll.
        if dialog_in_front(w) || !w.wheel_pointer.load(Ordering::Relaxed).is_null() {
            return;
        }
        w.dispatch_pointer_axis(axis, fixed_to_f32(value));
    }
}
// These slots must exist (see `PointerListener`) and stay empty: none of them is
// delivered to a version 1 `wl_pointer`.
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

/// The frame-watching pointer: a second `wl_seat` at version 5 whose pointer only
/// receives `wl_pointer.frame`, since raising Cordial's own seat would change what
/// keyboard and touch deliver. An empty frame is Hyprland's only trace of a camera
/// button coming up under a lock ([`DragHold`](super::drag_hold::DragHold)).
/// Every other event counts as "something happened".
unsafe extern "C" fn watch_enter(_: *mut c_void, _: *mut c_void, _: u32, _: *mut c_void, _: i32, _: i32) {
    LOCK.count_event();
}
unsafe extern "C" fn watch_leave(_: *mut c_void, _: *mut c_void, _: u32, _: *mut c_void) {
    LOCK.count_event();
}
unsafe extern "C" fn watch_motion(_: *mut c_void, _: *mut c_void, _: u32, _: i32, _: i32) {
    LOCK.count_event();
}
unsafe extern "C" fn watch_button(_: *mut c_void, _: *mut c_void, _: u32, _: u32, _: u32, _: u32) {
    LOCK.count_event();
}
unsafe extern "C" fn watch_axis(_: *mut c_void, _: *mut c_void, _: u32, _: u32, _: i32) {
    LOCK.count_event();
}
unsafe extern "C" fn watch_axis_source(_: *mut c_void, _: *mut c_void, _: u32) {
    LOCK.count_event();
}
unsafe extern "C" fn watch_axis_stop(_: *mut c_void, _: *mut c_void, _: u32, _: u32) {
    LOCK.count_event();
}
unsafe extern "C" fn watch_axis_discrete(_: *mut c_void, _: *mut c_void, _: u32, _: i32) {
    LOCK.count_event();
}
unsafe extern "C" fn watch_axis_value120(_: *mut c_void, _: *mut c_void, _: u32, _: i32) {
    LOCK.count_event();
}
unsafe extern "C" fn watch_axis_relative_direction(_: *mut c_void, _: *mut c_void, _: u32, _: u32) {
    LOCK.count_event();
}
unsafe extern "C" fn watch_frame(_: *mut c_void, _: *mut c_void) {
    let events = LOCK.take_frame_events();
    let Some(w) = current() else { return };
    let released = LOCK.hold().frame(events, LOCK.active());
    if released != 0 {
        if super::input::trace_mouse() {
            tracing::trace!(target: "input::mouse",
                "pointer lock: a frame says the camera button came up ({released}); \
                 ending the drag"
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
    /// Hide the host cursor while over the canvas. Scoped to the enter serial, so
    /// only callable from `pointer_enter`. `CORDIAL_SHOW_CURSOR=1` keeps it.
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
    fn a_counted_wheel_click_is_one_detent_whatever_the_distance() {
        // KWin's click: 15 units down, counted as 120.
        let mut frame = WheelFrame { distance: [15.0, 0.0], value120: [120, 0] };
        assert_eq!(frame.take(), (0.0, -1.0));
        // Taken means gone.
        assert_eq!(frame.take(), (0.0, 0.0));
        // A quarter click of a high-resolution wheel, sideways.
        let mut frame = WheelFrame { distance: [0.0, 3.75], value120: [0, 30] };
        assert_eq!(frame.take(), (0.25, 0.0));
        // A touchpad counts nothing and keeps the distance rule.
        let mut frame = WheelFrame { distance: [-5.0, 0.0], value120: [0, 0] };
        assert_eq!(frame.take(), (0.0, 0.5));
    }

    #[test]
    fn a_confirmed_lock_makes_a_pointer_event_the_engines() {
        assert!(pointer_event_is_the_engines(true, false));
        assert!(pointer_event_is_the_engines(true, true));
        // The toplevel-lock case: focus moved to the parent window but the cursor is
        // captured.
        assert!(pointer_event_is_the_engines(false, true));
        // The header bar's click.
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
    fn a_render_scale_in_percent_follows_the_output_and_a_bare_number_does_not() {
        assert_eq!(parse_render_scale(" 1.5 "), Some(RenderScale::Fixed(1.5)));
        assert_eq!(parse_render_scale("75%"), Some(RenderScale::OfOutput(0.75)));
        for bad in ["", "%", "0%", "-50%", "900%", "NaN%", "75%%", "0", "9"] {
            assert_eq!(parse_render_scale(bad), None, "{bad:?}");
        }

        // The same 75% on a 100% and a 200% output.
        assert_eq!(share_of_output(0.75, 1.0, Some((1920, 1080))), 0.75);
        assert_eq!(share_of_output(0.75, 2.0, Some((1920, 1080))), 1.5);
        // 200% of a 4K screen fits; 200% of an 8K one is held to 8192 across.
        assert_eq!(share_of_output(2.0, 2.0, Some((1920, 1080))), 4.0);
        assert_eq!(to_pixels(3840, share_of_output(2.0, 2.0, Some((3840, 2160)))), 8192);
        // A screen past the ceiling is still drawn at its own size.
        assert_eq!(share_of_output(2.0, 1.0, Some((10240, 2880))), 1.0);
        assert_eq!(share_of_output(2.0, 1.5, None), 3.0);
    }

    #[test]
    fn the_canvas_keeps_the_launch_outputs_scale_on_another_monitor() {
        let cases = [(None, 1.5), (Some(RenderScale::OfOutput(0.5)), 0.75), (Some(RenderScale::Fixed(2.0)), 2.0)];
        for (setting, want) in cases {
            let held = std::sync::OnceLock::new();
            assert_eq!(settled_scale(&held, setting, 1.5, Some((2560, 1440))), want);
            assert_eq!(settled_scale(&held, setting, 1.0, Some((1920, 1080))), want, "{setting:?}");
        }
    }

    #[test]
    fn pointer_positions_and_side_buttons_keep_their_meaning() {
        let position = pack_mouse_position(123.5, -45.25);
        assert_eq!(unpack_mouse_position(position), (123.5, -45.25));

        assert_eq!(linux_button_to_android(0x110), Some(super::super::input::BUTTON_PRIMARY));
        assert_eq!(linux_button_to_android(0x111), Some(super::super::input::BUTTON_SECONDARY));
        assert_eq!(linux_button_to_android(0x112), Some(super::super::input::BUTTON_TERTIARY));
        assert_eq!(linux_button_to_android(0x113), Some(super::super::input::BUTTON_BACK));
        assert_eq!(linux_button_to_android(0x114), Some(super::super::input::BUTTON_FORWARD));
    }

    #[test]
    fn scrolling_down_reports_a_negative_vertical_notch() {
        // Wayland's positive is down; Android's AXIS_VSCROLL positive is away from the
        // user.
        let (h, v) = axis_to_notches(0, WHEEL_AXIS_STEP).expect("vertical axis is known");
        assert_eq!((h, v), (0.0, -1.0));
        let (h, v) = axis_to_notches(0, -WHEEL_AXIS_STEP).expect("vertical axis is known");
        assert_eq!((h, v), (0.0, 1.0));
        // Horizontal keeps Wayland's sign, because both call right positive.
        let (h, v) = axis_to_notches(1, WHEEL_AXIS_STEP).expect("horizontal axis is known");
        assert_eq!((h, v), (1.0, 0.0));
        assert!(axis_to_notches(2, WHEEL_AXIS_STEP).is_none());
    }
}
