//! Display-server-independent input, shared by [`super::window`] (X11) and
//! [`super::wayland`].
//!
//! X11 delivers keysyms; Wayland delivers evdev keycodes and an xkb keymap the
//! client interprets (ADR-011). Each backend turns its events into keysyms,
//! button numbers and committed text, and everything below that lives here, so
//! the text-entry state machine is not duplicated and left to diverge.
use std::ffi::c_void;
use std::sync::Mutex;

use super::{canvas_size, looper, trace};

mod gamepad;
mod keyboard;
mod mouse;
mod script;
mod text;
mod throttle;
mod touch;
mod trace;
pub use gamepad::{
    deliver_gamepad_axis, deliver_gamepad_button, deliver_gamepad_connect, deliver_gamepad_disconnect,
    deliver_gamepad_supported_key, deliver_gamepad_supported_motion, gamepad_button_value, gamepad_natives_ready,
    set_gamepad_natives,
};
pub use keyboard::{
    deliver_key, is_paste_shortcut, keyboard_report_enabled, keysym_to_android, keysym_to_char, pass_key_event,
    report_keyboard_state,
};
pub use mouse::{
    deliver_mouse, deliver_mouse_button, engine_wants_pointer_lock, mouse_button_events, pass_mouse_button,
    pass_mouse_move, pass_mouse_move_delta, recently_active, roblox_mouse_button, set_mouse_lock_native,
    since_last_mouse_move, wheel, FAKE_ENGINE_LOCK, MOUSE_MOTION,
};
pub(crate) use mouse::{pack_mouse_position, unpack_mouse_position};
pub use script::{script_button, script_click, script_move, script_type, soft_key, SoftKey};
pub use text::{
    adopt_editor_text, apply_engine_text, devctl_replace_text, edit_text_buffer, editor_consumes_enter,
    flatten_for_field, pass_text, return_pressed, text_buffer_peek, text_buffer_revision, text_buffer_snapshot, Caret,
    Edit,
};
pub use throttle::{
    idle_keepalive, keepalive_wanted, seed_pointer_for_new_game, set_game_seed, set_throttle_policy, throttle_policy,
    NewGameSeed, SeedDue, ThrottleWhen, NEW_GAME_SEED_INTERVAL_MS, NEW_GAME_SEED_SECONDS,
};
pub use touch::{
    no_touch, report_touchscreen, set_pass_input_native, synthetic_device, touch_cancel, touch_down, touch_motion,
    touch_up, SyntheticDevice, ACTION_CANCEL, ACTION_POINTER_DOWN, ACTION_POINTER_UP,
};
pub use trace::{
    note_pump_phases, note_pump_tick, redacted, trace_gamepad, trace_gated_key, trace_keys, trace_mouse, trace_text,
    trace_touch, trace_wheel,
};

// --------------------------------------------------------- Android vocabulary
//
// `android.view.MotionEvent`/`KeyEvent` constants both backends synthesise
// events against, via `deliver_mouse` (in `mouse`) and `deliver_key` (in `keyboard`).

pub const BUTTON_PRIMARY: i32 = 1;
pub const BUTTON_SECONDARY: i32 = 2;
pub const BUTTON_TERTIARY: i32 = 4;
pub const BUTTON_BACK: i32 = 8;
pub const BUTTON_FORWARD: i32 = 16;

pub const ACTION_DOWN: i32 = 0;
pub const ACTION_UP: i32 = 1;
pub const ACTION_MOVE: i32 = 2;
pub const ACTION_HOVER_MOVE: i32 = 7;
pub const ACTION_BUTTON_PRESS: i32 = 11;
pub const ACTION_BUTTON_RELEASE: i32 = 12;
/// `ACTION_SCROLL`. Not delivered by [`deliver_mouse`] — a scroll carries no
/// button state and no gesture start, so it has its own call; see
/// `mouse::deliver_scroll`.
pub const ACTION_SCROLL: i32 = 8;

// `android.view.KeyEvent.META_*`.
pub const META_SHIFT_ON: i32 = 1;
pub const META_ALT_ON: i32 = 2;
pub const META_CTRL_ON: i32 = 0x1000;
pub const META_CAPS_LOCK_ON: i32 = 0x100000;

/// Say that a native the input path wanted is not there (an AGDK native not yet
/// in the natives table, or an export the loader could not resolve), so that
/// dropped input does not look like input never sent.
///
/// Logged at the first drop and then at each power of ten, so a startup race
/// prints one line and a native that never registers keeps coming back. Not
/// behind `CORDIAL_ANDROID_TRACE`: dropped input is not tracing.
pub(crate) fn report_unregistered(name: &'static str) {
    crate::unimplemented::record(crate::unimplemented::Kind::NativeNotRegistered, name);
    static DROPPED: Mutex<Vec<(&'static str, u64)>> = Mutex::new(Vec::new());
    let n = {
        let mut seen = DROPPED.lock().unwrap_or_else(|e| e.into_inner());
        match seen.iter_mut().find(|(k, _)| *k == name) {
            Some((_, count)) => {
                *count += 1;
                *count
            }
            None => {
                seen.push((name, 1));
                1
            }
        }
    };
    let decade = {
        let mut d = 1u64;
        while d < n {
            d = d.saturating_mul(10);
        }
        d == n
    };
    if decade {
        let line = format!(
            "{name} is not registered in the natives table (or was not \
             resolved at load); {n} input event(s) dropped so far, reported at \
             each power of ten. A single line early in startup is the normal \
             race against initializeNativeCode; a line that keeps returning is not."
        );
        // One is the startup race and happens in healthy runs.
        if n == 1 {
            tracing::debug!(target: "input", "{line}");
        } else {
            tracing::warn!(target: "input", "{line}");
        }
    }
}

pub fn deliver_surface_redraw(handle: i64) {
    match cordial_linker_sys::game_activity::surface_redraw_needed(handle) {
        Ok(Some(())) => super::trace(format_args!("onSurfaceRedrawNeededNative")),
        Ok(None) => report_unregistered("onSurfaceRedrawNeededNative"),
        Err(e) => super::trace(format_args!("onSurfaceRedrawNeededNative failed: {e}")),
    }
}

// ------------------------------------------------------------ native passthrough
//
// The `NativeInputInterface` natives Roblox's interface actually reads. Resolved
// by the loader and stored here because the input drain runs on the looper
// thread, without the library. Null until set, leaving only the AGDK path, which
// the interface ignores.
static PASS_MOUSE_MOVE: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static PASS_MOUSE_BUTTON: std::sync::atomic::AtomicPtr<c_void> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static PASS_MOUSE_WHEEL: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static PASS_KEY_EVENT: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static PASS_TEXT: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
/// `syncTextboxTextAndCursorPosition2`. Separate from `PASS_TEXT` because it is
/// a different call at a different moment, not an alternative spelling of one.
static SYNC_TEXTBOX: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
/// `nativeReturnPressedFromOnScreenKeyboard`. If a build does not export it,
/// [`editor_consumes_enter`] leaves a single-line box's Enter as a raw key.
static RETURN_PRESSED: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
/// How many times [`return_pressed`] has been asked to speak for a box,
/// synthetic ones included. devctl's `textbox` reports it, to show Enter arrived
/// as one editor action and not also as a key.
static RETURN_PRESSED_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub fn set_return_pressed_native(native: *mut c_void) {
    RETURN_PRESSED.store(native, std::sync::atomic::Ordering::Relaxed);
}

pub fn return_pressed_calls() -> u64 {
    RETURN_PRESSED_CALLS.load(std::sync::atomic::Ordering::Relaxed)
}
/// `updateKeyboardSize`, the acknowledgement that an editor is up.
static UPDATE_KEYBOARD_SIZE: std::sync::atomic::AtomicPtr<c_void> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
/// `nativeGetMainWindowIsMouseLockedCenter`. See
/// [`engine_wants_pointer_lock`].
static GET_MOUSE_LOCKED_CENTER: std::sync::atomic::AtomicPtr<c_void> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
/// Focus generation the keyboard state was last reported for.
static KEYBOARD_REPORTED: Mutex<Option<u32>> = Mutex::new(None);

/// `NativeGLInterface.nativeGetTextBoxInfo()`, the engine's own answer to where
/// the focused box is.
static GET_TEXTBOX_INFO: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

pub fn set_textbox_info_native(native: *mut c_void) {
    GET_TEXTBOX_INFO.store(native, std::sync::atomic::Ordering::Relaxed);
}

/// Null when this build does not export it, in which case a caller has only
/// the spec `showKeyboard` volunteered and its own fallback.
pub fn textbox_info_native() -> *mut c_void {
    GET_TEXTBOX_INFO.load(std::sync::atomic::Ordering::Relaxed)
}

#[allow(clippy::too_many_arguments)]
pub fn set_input_natives(
    mouse_move: *mut c_void,
    mouse_button: *mut c_void,
    mouse_wheel: *mut c_void,
    key_event: *mut c_void,
    pass_text: *mut c_void,
    sync_textbox: *mut c_void,
    update_keyboard_size: *mut c_void,
) {
    PASS_MOUSE_MOVE.store(mouse_move, std::sync::atomic::Ordering::Relaxed);
    PASS_MOUSE_BUTTON.store(mouse_button, std::sync::atomic::Ordering::Relaxed);
    PASS_MOUSE_WHEEL.store(mouse_wheel, std::sync::atomic::Ordering::Relaxed);
    PASS_KEY_EVENT.store(key_event, std::sync::atomic::Ordering::Relaxed);
    PASS_TEXT.store(pass_text, std::sync::atomic::Ordering::Relaxed);
    SYNC_TEXTBOX.store(sync_textbox, std::sync::atomic::Ordering::Relaxed);
    UPDATE_KEYBOARD_SIZE.store(update_keyboard_size, std::sync::atomic::Ordering::Relaxed);
}
