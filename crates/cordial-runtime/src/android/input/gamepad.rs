//! The six gamepad natives, stored together or not at all.

use std::ffi::c_void;

use super::trace::trace_gamepad;
use super::{report_unregistered, ACTION_DOWN};

// ------------------------------------------------------------------- gamepad
//
// The same passthrough pattern as mouse and keyboard, but these six are stored
// all together or not at all. A build with the event natives and not the
// registration ones would take events for a pad it never heard the shape of,
// half the inputs silently dead with every call succeeding. mocktail does the
// same (`src/runtime/roblox_capability_resolver.cc`, Apache-2.0).

static GAMEPAD_CONNECT: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static GAMEPAD_DISCONNECT: std::sync::atomic::AtomicPtr<c_void> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static GAMEPAD_BUTTON: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static GAMEPAD_AXIS: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static GAMEPAD_SUPPORTED_KEY: std::sync::atomic::AtomicPtr<c_void> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static GAMEPAD_SUPPORTED_MOTION: std::sync::atomic::AtomicPtr<c_void> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// Store the gamepad natives, or refuse the lot and return the names that did not
/// resolve. Names are in argument order, as in `load.rs`. Nothing is logged here
/// so this is testable without a library.
#[allow(clippy::too_many_arguments)]
pub fn set_gamepad_natives(
    connect: *mut c_void,
    disconnect: *mut c_void,
    button: *mut c_void,
    axis: *mut c_void,
    supported_key: *mut c_void,
    supported_motion: *mut c_void,
) -> Vec<&'static str> {
    let all = [
        ("nativeGamepadConnectEventWithGamepadType", connect),
        ("nativeGamepadDisconnectEvent", disconnect),
        ("nativeGamepadButtonEvent", button),
        ("nativeGamepadAxisEvent", axis),
        ("nativeSetGamepadSupportedKeyWithGamepadType", supported_key),
        ("nativeSetGamepadSupportedMotionWithGamepadType", supported_motion),
    ];
    let missing: Vec<&'static str> = all.iter().filter(|(_, p)| p.is_null()).map(|(n, _)| *n).collect();
    if !missing.is_empty() {
        // Deliberately not a partial store. See the comment above.
        return missing;
    }
    GAMEPAD_CONNECT.store(connect, std::sync::atomic::Ordering::Relaxed);
    GAMEPAD_DISCONNECT.store(disconnect, std::sync::atomic::Ordering::Relaxed);
    GAMEPAD_BUTTON.store(button, std::sync::atomic::Ordering::Relaxed);
    GAMEPAD_AXIS.store(axis, std::sync::atomic::Ordering::Relaxed);
    GAMEPAD_SUPPORTED_KEY.store(supported_key, std::sync::atomic::Ordering::Relaxed);
    GAMEPAD_SUPPORTED_MOTION.store(supported_motion, std::sync::atomic::Ordering::Relaxed);
    Vec::new()
}

/// Whether all six gamepad natives resolved. False also means false for every
/// one of them individually, by [`set_gamepad_natives`]'s all-or-nothing rule,
/// so one load answers for the set.
pub fn gamepad_natives_ready() -> bool {
    !GAMEPAD_CONNECT.load(std::sync::atomic::Ordering::Relaxed).is_null()
}

/// `nativeGamepadConnectEventWithGamepadType`. See
/// [`super::gamepad`](crate::android::gamepad) for where `gamepad_type` comes from and why it is a
/// number a human has to supply.
pub fn deliver_gamepad_connect(id: i32, gamepad_type: i32) {
    let f = GAMEPAD_CONNECT.load(std::sync::atomic::Ordering::Relaxed);
    if f.is_null() {
        report_unregistered("nativeGamepadConnectEventWithGamepadType");
        return;
    }
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    let r = unsafe { cordial_linker_sys::game_activity::gamepad_connect(f, id, gamepad_type) };
    if trace_gamepad() {
        tracing::trace!(target: "input::gamepad", "nativeGamepadConnect(id={id}, type={gamepad_type}) -> {r:?}");
    }
}

pub fn deliver_gamepad_disconnect(id: i32) {
    let f = GAMEPAD_DISCONNECT.load(std::sync::atomic::Ordering::Relaxed);
    if f.is_null() {
        report_unregistered("nativeGamepadDisconnectEvent");
        return;
    }
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    let r = unsafe { cordial_linker_sys::game_activity::gamepad_disconnect(f, id) };
    if trace_gamepad() {
        tracing::trace!(target: "input::gamepad", "nativeGamepadDisconnect(id={id}) -> {r:?}");
    }
}

/// What `nativeGamepadButtonEvent` wants in its third argument: 1 while held, 0
/// once released. **Not** Android's `KeyEvent` action despite the JNI name:
/// sending that holds every button from its release until its next press (#113,
/// ADR-064).
const GAMEPAD_VALUE_HELD: i32 = 1;
const GAMEPAD_VALUE_RELEASED: i32 = 0;

/// Translate one Android `KeyEvent` action into the value the engine expects.
pub fn gamepad_button_value(action: i32) -> i32 {
    if action == ACTION_DOWN {
        GAMEPAD_VALUE_HELD
    } else {
        GAMEPAD_VALUE_RELEASED
    }
}

/// `nativeGamepadButtonEvent`. `action` is Android's `KeyEvent` action, the
/// convention every caller here uses; the value the engine actually wants is
/// derived by [`gamepad_button_value`].
pub fn deliver_gamepad_button(id: i32, key_code: i32, action: i32) {
    let f = GAMEPAD_BUTTON.load(std::sync::atomic::Ordering::Relaxed);
    if f.is_null() {
        report_unregistered("nativeGamepadButtonEvent");
        return;
    }
    let value = gamepad_button_value(action);
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    let r = unsafe { cordial_linker_sys::game_activity::gamepad_button(f, id, key_code, value) };
    if trace_gamepad() {
        tracing::trace!(target: "input::gamepad",
            "nativeGamepadButton(id={id}, key={key_code}, action={action}, \
             value={value}) -> {r:?}"
        );
    }
}

pub fn deliver_gamepad_axis(id: i32, axis: i32, x: f32, y: f32, z: f32) {
    let f = GAMEPAD_AXIS.load(std::sync::atomic::Ordering::Relaxed);
    if f.is_null() {
        report_unregistered("nativeGamepadAxisEvent");
        return;
    }
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    let r = unsafe { cordial_linker_sys::game_activity::gamepad_axis(f, id, axis, x, y, z) };
    if trace_gamepad() {
        tracing::trace!(target: "input::gamepad", "nativeGamepadAxis(id={id}, axis={axis}, {x}, {y}, {z}) -> {r:?}");
    }
}

pub fn deliver_gamepad_supported_key(id: i32, key_code: i32, supported: bool, gamepad_type: i32) {
    let f = GAMEPAD_SUPPORTED_KEY.load(std::sync::atomic::Ordering::Relaxed);
    if f.is_null() {
        report_unregistered("nativeSetGamepadSupportedKeyWithGamepadType");
        return;
    }
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    let r =
        unsafe { cordial_linker_sys::game_activity::gamepad_supported_key(f, id, key_code, supported, gamepad_type) };
    if trace_gamepad() {
        tracing::trace!(target: "input::gamepad",
            "nativeSetGamepadSupportedKey(id={id}, key={key_code}, \
             supported={supported}, type={gamepad_type}) -> {r:?}"
        );
    }
}

pub fn deliver_gamepad_supported_motion(id: i32, axis: i32, source: i32, supported: bool, gamepad_type: i32) {
    let f = GAMEPAD_SUPPORTED_MOTION.load(std::sync::atomic::Ordering::Relaxed);
    if f.is_null() {
        report_unregistered("nativeSetGamepadSupportedMotionWithGamepadType");
        return;
    }
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    let r = unsafe {
        cordial_linker_sys::game_activity::gamepad_supported_motion(f, id, axis, source, supported, gamepad_type)
    };
    if trace_gamepad() {
        tracing::trace!(target: "input::gamepad",
            "nativeSetGamepadSupportedMotion(id={id}, axis={axis}, source={source}, \
             supported={supported}, type={gamepad_type}) -> {r:?}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::super::ACTION_UP;
    use super::*;

    /// A held value, not Android's action (#113); see [`GAMEPAD_VALUE_HELD`].
    #[test]
    fn a_gamepad_button_is_delivered_as_a_held_value_not_an_android_action() {
        assert_eq!(gamepad_button_value(ACTION_DOWN), 1, "a press is held");
        assert_eq!(gamepad_button_value(ACTION_UP), 0, "a release is not held");
    }
}
