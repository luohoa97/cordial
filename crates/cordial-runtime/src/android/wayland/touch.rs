//! The `wl_touch` listener and binding it.

use std::ffi::c_void;
use std::sync::atomic::Ordering;

use super::pointer::fixed_to_f32;
use super::protocol::{TouchListener, WL_SEAT_GET_TOUCH};
use super::{current, WaylandWindow};

// -------------------------------------------------------------------- touch
//
// `wl_touch`: only which surface a contact landed on and the fixed-point
// conversion, the rest being `android::input`. **Deliberately no "is this
// contact ours" table**: a contact that went down on GTK's toplevel is not
// forwarded, so `input`'s tracker drops its `motion` and `up` by itself.

unsafe extern "C" fn touch_down(
    _data: *mut c_void,
    _touch: *mut c_void,
    _serial: u32,
    _time: u32,
    surface: *mut c_void,
    id: i32,
    x: i32,
    y: i32,
) {
    let Some(w) = current() else { return };
    // Filtered by surface exactly as `pointer_enter` is, and for the same
    // reason: Cordial's devices sit on the seat GDK also has devices on, so a
    // finger on the header bar or the close button arrives here too.
    if !std::ptr::eq(surface, w.surface) {
        // Traced so that #36 (a crash on first touch) can tell "dropped here"
        // from "faulted downstream".
        if super::input::trace_touch() {
            tracing::trace!(target: "input::touch",
                "wl_touch.down id={id} on {surface:p} -- not our surface ({:p}); dropped",
                w.surface
            );
        }
        return;
    }
    // Printed before the call: if `onTouchEventNative` faults, nothing after it
    // is ever logged (#36).
    if super::input::trace_touch() {
        tracing::trace!(target: "input::touch",
            "wl_touch.down id={id} x={} y={}",
            fixed_to_f32(x),
            fixed_to_f32(y)
        );
    }
    let (cw, ch, _) = w.geometry();
    let scale = w.scale();
    super::input::touch_down(
        w.active_handle.load(Ordering::Relaxed),
        id as i64,
        fixed_to_f32(x) * scale,
        fixed_to_f32(y) * scale,
        (cw, ch),
        w.now_ms(),
    );
}

unsafe extern "C" fn touch_up(_data: *mut c_void, _touch: *mut c_void, _serial: u32, _time: u32, id: i32) {
    let Some(w) = current() else { return };
    // See `touch_down` for why this is logged before dispatch rather than
    // after: a fault inside the engine's own handling of the event leaves
    // nothing else to print it.
    if super::input::trace_touch() {
        tracing::trace!(target: "input::touch", "wl_touch.up id={id}");
    }
    let (cw, ch, _) = w.geometry();
    super::input::touch_up(w.active_handle.load(Ordering::Relaxed), id as i64, (cw, ch), w.now_ms());
}

unsafe extern "C" fn touch_motion(_data: *mut c_void, _touch: *mut c_void, _time: u32, id: i32, x: i32, y: i32) {
    let Some(w) = current() else { return };
    // See `touch_down` for why this is logged before dispatch rather than
    // after.
    if super::input::trace_touch() {
        tracing::trace!(target: "input::touch",
            "wl_touch.motion id={id} x={} y={}",
            fixed_to_f32(x),
            fixed_to_f32(y)
        );
    }
    let (cw, ch, _) = w.geometry();
    let scale = w.scale();
    super::input::touch_motion(
        w.active_handle.load(Ordering::Relaxed),
        id as i64,
        fixed_to_f32(x) * scale,
        fixed_to_f32(y) * scale,
        (cw, ch),
        w.now_ms(),
    );
}

/// The end of one group of touch events. Deliberately empty: contacts are sent
/// eagerly, since `nativePassInput` has no batched form established.
unsafe extern "C" fn touch_frame(_data: *mut c_void, _touch: *mut c_void) {}

/// The compositor has taken the sequence over -- an edge swipe, a system
/// gesture -- and every contact is void.
unsafe extern "C" fn touch_cancel(_data: *mut c_void, _touch: *mut c_void) {
    let Some(w) = current() else { return };
    // See `touch_down` for why this is logged before dispatch rather than
    // after.
    if super::input::trace_touch() {
        tracing::trace!(target: "input::touch", "wl_touch.cancel");
    }
    let (cw, ch, _) = w.geometry();
    super::input::touch_cancel(w.active_handle.load(Ordering::Relaxed), (cw, ch), w.now_ms());
}

// `shape`/`orientation` are version 6 and cannot reach a version 1 seat's
// object; the slots exist for the reason on `TouchListener`.
unsafe extern "C" fn touch_shape(_data: *mut c_void, _touch: *mut c_void, _id: i32, _major: i32, _minor: i32) {}
unsafe extern "C" fn touch_orientation(_data: *mut c_void, _touch: *mut c_void, _id: i32, _orientation: i32) {}

pub(super) static TOUCH_LISTENER: TouchListener = TouchListener {
    down: touch_down,
    up: touch_up,
    motion: touch_motion,
    frame: touch_frame,
    cancel: touch_cancel,
    shape: touch_shape,
    orientation: touch_orientation,
};

impl WaylandWindow {
    /// Get a `wl_touch` unless there is one already, for a touchscreen that
    /// appears later. Idempotent, because `capabilities` fires for unrelated
    /// changes and a second proxy would deliver every contact twice.
    pub(super) fn bind_touch(&self) {
        if super::input::no_touch() || !self.touch.load(Ordering::Relaxed).is_null() {
            return;
        }
        // SAFETY: `self.seat` is the live `wl_seat` proxy `open` bound on this
        // connection, and the capability has just been advertised, which
        // `get_touch` requires: without it the client is disconnected.
        let touch = unsafe {
            (self.wl.marshal_flags)(
                self.seat,
                WL_SEAT_GET_TOUCH,
                self.wl.touch_interface,
                1,
                0,
                std::ptr::null_mut::<c_void>(),
            )
        };
        if touch.is_null() {
            tracing::warn!(target: "wayland", "wl_seat.get_touch returned nothing");
            return;
        }
        // SAFETY: `touch` is the proxy just created, and `TOUCH_LISTENER` is a
        // `'static` array of function pointers with one slot per event this
        // interface can carry. See `TouchListener` for why the count matters.
        unsafe {
            (self.wl.add_listener)(
                touch,
                &TOUCH_LISTENER as *const TouchListener as *const c_void,
                std::ptr::null_mut(),
            );
            (self.wl.flush)(self.display);
        }
        self.touch.store(touch, Ordering::Relaxed);
        tracing::info!(target: "wayland", "a touchscreen appeared on the seat; wl_touch bound");
    }
}
