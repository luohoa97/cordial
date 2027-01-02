//! The locked pointer's events, relative motion and its acceleration setting.

use std::ffi::c_void;

use super::lock_state::LOCK;
use super::pointer::{dialog_in_front, fixed_to_f32};
use super::pointer_lock::report_late_lock;
use super::protocol::{LockedPointerListener, RelativePointerListener};
use super::{current, WaylandWindow};

unsafe extern "C" fn locked_pointer_locked(_data: *mut c_void, _lp: *mut c_void) {
    LOCK.confirmed();
    if let Some(w) = current() {
        report_late_lock(w.lock_request.lock().unwrap_or_else(|e| e.into_inner()).take());
        *w.lock_inactive_since.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    // Arriving at a lock is not a movement: neither the last position nor a relative
    // sample from before the lock may reach the camera.
    super::input::MOUSE_MOTION.reset();
    if LOCK.engine_owns()
        && WaylandWindow::constrain_toplevel()
        && let Some(w) = current()
    {
        let (cx, cy) = w.canvas_centre();
        w.set_pointer_position(cx, cy);
    }
    if super::input::trace_mouse() {
        tracing::trace!(target: "input::mouse", "pointer lock: compositor sent locked");
    }
}

/// `unlocked`: the compositor took the lock away. The object is kept, as a
/// `persistent` lock may be reactivated.
unsafe extern "C" fn locked_pointer_unlocked(_data: *mut c_void, _lp: *mut c_void) {
    LOCK.deactivated();
    if let Some(w) = current() {
        // A drag held for the lock cannot outlive it: nothing is left to say when
        // the button comes up.
        let lost = LOCK.hold().lock_lost();
        if lost != 0 {
            w.release_buttons(lost);
        }
        let mut since = w.lock_inactive_since.lock().unwrap_or_else(|e| e.into_inner());
        if since.is_none() {
            *since = Some(std::time::Instant::now());
        }
    }
    super::input::MOUSE_MOTION.reset();
    if super::input::trace_mouse() {
        tracing::trace!(target: "input::mouse", "pointer lock: compositor sent unlocked");
    }
}

pub(super) static LOCKED_POINTER_LISTENER: LockedPointerListener =
    LockedPointerListener { locked: locked_pointer_locked, unlocked: locked_pointer_unlocked };

unsafe extern "C" fn relative_pointer_motion(
    _data: *mut c_void,
    _rp: *mut c_void,
    _utime_hi: u32,
    _utime_lo: u32,
    _dx: i32,
    _dy: i32,
    dx_unaccel: i32,
    dy_unaccel: i32,
) {
    // Counted before any early return: the frame that follows is not empty for having
    // been ignored here. See [`DragHold`](super::drag_hold::DragHold).
    LOCK.count_event();
    // Relative motion belongs to the seat, not a surface, so ask whose it is; a
    // confirmed lock is proof, the canvas having no focus under a toplevel lock.
    if !LOCK.owns_pointer() {
        return;
    }
    let Some(w) = current() else { return };
    // Cordial's dialog is in front: a sample taken now would move the game's
    // cursor after it closes.
    if dialog_in_front(w) {
        return;
    }
    // `dx`/`dy` have the desktop's pointer acceleration applied,
    // `dx_unaccel`/`dy_unaccel` have not.
    if LOCK.active() {
        // Locked: the camera. The pair is the player's setting
        // (`CORDIAL_POINTER_ACCEL`). Accelerated by default because players
        // preferred it.
        let (dx, dy) =
            cordial_window_policy::camera_motion(pointer_acceleration(), (_dx, _dy), (dx_unaccel, dy_unaccel));
        let scale = w.scale();
        w.dispatch_relative_motion(fixed_to_f32(dx) * scale, fixed_to_f32(dy) * scale);
        return;
    }
    // Unlocked: the cursor follows the desktop's acceleration. The sample is not
    // sent here; `pass_mouse_move` takes what accumulated instead of the position
    // difference, so one movement is not counted twice.
    //
    // Event order is unspecified: KWin and Mutter send the relative one after, so
    // each report carries the movement before it. A compositor that varied the
    // order would double one and drop the next (`INFERRED` that none does; see
    // `a_relative_sample_delivered_after_its_own_absolute_report_corrupts_the_next_one`).
    //
    // In the engine's pixels, like the absolute positions.
    let scale = w.scale();
    super::input::MOUSE_MOTION.accumulate(fixed_to_f32(_dx) * scale, fixed_to_f32(_dy) * scale);
}

/// Whether to pass accelerated deltas to the camera. Read from the environment
/// once and changeable through [`set_pointer_acceleration`] (ADR-044).
fn pointer_acceleration() -> bool {
    pointer_acceleration_cell().load(std::sync::atomic::Ordering::Relaxed)
}

fn pointer_acceleration_cell() -> &'static std::sync::atomic::AtomicBool {
    static ON: std::sync::OnceLock<std::sync::atomic::AtomicBool> = std::sync::OnceLock::new();
    ON.get_or_init(|| {
        // "unlocked" is the only value that selects the raw pair. It is named for what
        // happens: the unlocked cursor stays accelerated.
        std::sync::atomic::AtomicBool::new(cordial_window_policy::camera_is_accelerated(
            std::env::var("CORDIAL_POINTER_ACCEL").ok().as_deref(),
        ))
    })
}

/// Change the camera-acceleration choice in a running client. `true` passes the
/// compositor's accelerated deltas through, `false` uses the raw pair.
pub fn set_pointer_acceleration(accelerated: bool) {
    pointer_acceleration_cell().store(accelerated, std::sync::atomic::Ordering::Relaxed);
}

/// The value in force, for the live-settings `get` reply.
pub fn current_pointer_acceleration() -> bool {
    pointer_acceleration()
}

pub(super) static RELATIVE_POINTER_LISTENER: RelativePointerListener =
    RelativePointerListener { relative_motion: relative_pointer_motion };
