//! The `wl_touch` listener and binding it.

use std::ffi::c_void;
use std::sync::atomic::Ordering;

use super::pointer::fixed_to_f32;
use super::protocol::{TouchListener, WL_SEAT_GET_TOUCH};
use super::{current, WaylandWindow};

// -------------------------------------------------------------------- touch
//
// `wl_touch`, which had never been bound at all: `grep wl_touch` over this
// tree returned nothing before this, so a touchscreen was not partially
// supported or mismapped, it was invisible. Everything above the wire lives in
// `android::input` -- pointer ids, the packed `ACTION_POINTER_DOWN` index, both
// natives -- and this section is only the part that is genuinely Wayland: which
// surface a contact landed on, and the fixed-point conversion.
//
// **There is deliberately no "is this contact ours" table here.** A contact
// that went down on GTK's toplevel is simply not forwarded, so the tracker in
// `input.rs` has never heard of its id and drops the `motion` and `up` that
// follow on their own -- which is the same guard, in the one place that already
// has to have it, rather than a second copy that can disagree with the first.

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
        // Worth a line under trace rather than nothing: issue #36 is a crash on
        // the very first touch with no Roblox-side log at all, and "the
        // contact was silently dropped as not ours" and "the contact reached
        // the engine and something downstream faulted" are different bugs that
        // otherwise look identical from outside.
        if super::input::trace_touch() {
            tracing::trace!(target: "input::touch",
                "wl_touch.down id={id} on {surface:p} -- not our surface ({:p}); dropped",
                w.surface
            );
        }
        return;
    }
    // Printed before the call into `android::input`, not after: if the fault
    // is inside `onTouchEventNative` -- i.e. inside `libroblox.so` itself, on
    // the far side of `game_activity.cpp` -- the process never returns to
    // print anything that logs its result. This line is the one thing
    // guaranteed to reach the log before that happens, which is what #36
    // needs: nobody who has hit it has a touchscreen-free way to reproduce it
    // here, so the trace has to carry the whole story on the first try.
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

/// The end of one atomic group of touch events.
///
/// Empty, and that is a choice rather than an omission. Batching would mean
/// holding every contact change until the frame and sending one `MotionEvent`
/// for the lot, which is closer to what Android's InputReader does -- but the
/// per-contact native this also drives has no batched form that anything here
/// has established (`nativePassInputBatch([I[FIIII)V` exists in the dex and has
/// never been called), so a batching implementation could only be tested on one
/// of the two paths. Sending eagerly is correct on both and one event later at
/// worst.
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

// `shape`/`orientation` are `wl_touch` version 6 and cannot reach an object
// created from a version 1 `wl_seat`. The slots exist because the listener
// array is indexed by wire opcode with no bounds check -- see `TouchListener`
// -- not because there is anything to do with an ellipse: `MotionEvent`'s
// `AXIS_TOUCH_MAJOR`/`_MINOR` are not among the axes AGDK enables, so even a
// delivered shape would have nowhere to go.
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
    /// Ask the seat for a `wl_touch` and listen to it, unless there is one
    /// already.
    ///
    /// Called from `open::seat_capabilities` when a touchscreen appears after
    /// startup. The idempotence is the load-bearing part: `capabilities` fires
    /// again for every unrelated change to the seat, and a second `get_touch`
    /// would leave the first proxy listening as well, so every contact would be
    /// delivered to the engine twice -- which is the shape of the bug
    /// `CORDIAL_AGDK_KEY` exists to record, arriving by a different route.
    pub(super) fn bind_touch(&self) {
        if super::input::no_touch() || !self.touch.load(Ordering::Relaxed).is_null() {
            return;
        }
        // SAFETY: `self.seat` is the live `wl_seat` proxy `open` bound on this
        // connection, and the capability has just been advertised -- which is
        // the precondition `get_touch` has, and getting it wrong disconnects
        // the client rather than returning null.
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
