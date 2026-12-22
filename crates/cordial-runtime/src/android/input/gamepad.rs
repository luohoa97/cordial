//! The six gamepad natives, stored together or not at all.

use std::ffi::c_void;

use super::trace::trace_gamepad;
use super::{report_unregistered, ACTION_DOWN};

// ------------------------------------------------------------------- gamepad
//
// The same passthrough pattern as the mouse and keyboard natives, with
// one rule they do not need: these six are stored all together or not at all.
//
// A partial set is worse than none. `nativeSetGamepadSupportedKeyWithGamepadType`
// is the call that tells the engine which buttons the pad has, and a build that
// exported the event natives but not the registration ones would take button and
// axis events for a device it had never been told the shape of. That looks
// exactly like working gamepad support with half the inputs silently dead --
// which is the failure `report_unregistered` exists to make visible, arriving in
// the one form it cannot see, because each individual call would have succeeded.
//
// mocktail reaches the same conclusion from the other end and nulls its whole
// gamepad symbol set when the `WithGamepadType` trio is incomplete
// (`src/runtime/roblox_capability_resolver.cc`, Apache-2.0). The idea, not the
// code.

static GAMEPAD_CONNECT: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static GAMEPAD_DISCONNECT: std::sync::atomic::AtomicPtr<c_void> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static GAMEPAD_BUTTON: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static GAMEPAD_AXIS: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static GAMEPAD_SUPPORTED_KEY: std::sync::atomic::AtomicPtr<c_void> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
static GAMEPAD_SUPPORTED_MOTION: std::sync::atomic::AtomicPtr<c_void> =
    std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

/// Store the gamepad natives, or refuse the lot and say which were missing.
///
/// Returns the names that did not resolve, empty when all six did. The caller
/// prints them once at bring-up; nothing here logs, so that this stays testable
/// without a loaded library.
///
/// The names are in the order the six arguments are, which is the order they are
/// listed in `load.rs`.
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

/// What `nativeGamepadButtonEvent` wants in its third argument: 1 while the
/// button is held, 0 once it is released.
///
/// **Not** Android's `KeyEvent` action, although the JNI parameter is called
/// `action`. Measured on 2026-10-25 against the Roblox in-game menu on build
/// 2.741.0.1061 (the engine flag at `0x7334cb0` reads 0, so the legacy path
/// runs): a lone `action=0` left the menu untouched, and a lone `action=1`
/// toggled it, twice over, for `B` and for `Start`. The engine stores the
/// argument as the event's `value` and its input pipeline reads a non-zero
/// value as held; the legacy path also derives a `2*isDown` flag from it, but
/// nothing observable follows that flag.
///
/// Sending Android's convention instead holds every button from its release
/// until its next press. Games read that as a stuck button: #113's "the
/// buttons start pressing on their own", and a character that jumps on release
/// and never stops, which is what a mobile jump button does while it is held.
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

    /// `nativeGamepadButtonEvent` takes a held value, not Android's action: a
    /// press is 1 and a release is 0. Delivering the action instead leaves
    /// every button held from its release until its next press, which games
    /// read as a stuck button (#113).
    #[test]
    fn a_gamepad_button_is_delivered_as_a_held_value_not_an_android_action() {
        assert_eq!(gamepad_button_value(ACTION_DOWN), 1, "a press is held");
        assert_eq!(gamepad_button_value(ACTION_UP), 0, "a release is not held");
    }
}
