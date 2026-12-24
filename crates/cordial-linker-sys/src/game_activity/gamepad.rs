use super::*;

// `NativeInputInterface`'s six gamepad natives. Descriptors read from the
// shipping APK's dex, not guessed; what the integer arguments *mean* is
// INFERRED and is argued out in `native/game_activity.cpp` beside each
// trampoline, and in `cordial_runtime::android::gamepad`. Callers should go
// through that module rather than these directly -- it is what holds the
// all-or-nothing resolution gate and the off switch.

/// `nativeGamepadConnectEventWithGamepadType(I id, I gamepadType)`.
///
/// **This build ships no type-less connect**, so there is no way to announce
/// a pad without naming a type, and no evidence available here says what the
/// ordinals are. See `android::gamepad::type_for`.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn gamepad_connect(native: *mut c_void, id: i32, gamepad_type: i32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `err` outlives the call.
    let rc = unsafe {
        cordial_input_gamepad_connect(native, id, gamepad_type, err.as_mut_ptr() as *mut c_char, err.len())
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `nativeGamepadDisconnectEvent(I id)` — no type, because the engine kept
/// the one it was given at connect.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn gamepad_disconnect(native: *mut c_void, id: i32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: as above.
    let rc = unsafe { cordial_input_gamepad_disconnect(native, id, err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `nativeGamepadButtonEvent(I id, I keyCode, I value)`.
///
/// `key_code` is an Android `KeyEvent.KEYCODE_BUTTON_*`. `value` is 1 while
/// the button is held and 0 once it is released, **not** `ACTION_DOWN`/
/// `ACTION_UP`, which are the other way round. See ADR-064.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn gamepad_button(native: *mut c_void, id: i32, key_code: i32, value: i32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: as above.
    let rc = unsafe {
        cordial_input_gamepad_button(native, id, key_code, value, err.as_mut_ptr() as *mut c_char, err.len())
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `nativeGamepadAxisEvent(I id, I axis, F x, F y, F z)`.
///
/// Three floats read as a `Vector3`, which is what Roblox's Lua
/// `InputObject.Position` is for a thumbstick. INFERRED with no control
/// behind it — the TV-remote family has no axis method to difference against.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn gamepad_axis(native: *mut c_void, id: i32, axis: i32, x: f32, y: f32, z: f32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: as above.
    let rc = unsafe {
        cordial_input_gamepad_axis(native, id, axis, x, y, z, err.as_mut_ptr() as *mut c_char, err.len())
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `nativeSetGamepadSupportedKeyWithGamepadType(I id, I keyCode, Z supported, I gamepadType)`
/// — one call per button, before any button event.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn gamepad_supported_key(
    native: *mut c_void,
    id: i32,
    key_code: i32,
    supported: bool,
    gamepad_type: i32,
) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: as above.
    let rc = unsafe {
        cordial_input_gamepad_supported_key(
            native,
            id,
            key_code,
            if supported { 1 } else { 0 },
            gamepad_type,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `nativeSetGamepadSupportedMotionWithGamepadType(I id, I axis, I source, Z supported, I gamepadType)`.
///
/// The middle pair is read as Android's `(axis, source)` motion-range key.
/// The least established of the six: `(IIIZI)` has one more `int` than the
/// key variant and nothing to difference it against.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn gamepad_supported_motion(
    native: *mut c_void,
    id: i32,
    axis: i32,
    source: i32,
    supported: bool,
    gamepad_type: i32,
) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: as above.
    let rc = unsafe {
        cordial_input_gamepad_supported_motion(
            native,
            id,
            axis,
            source,
            if supported { 1 } else { 0 },
            gamepad_type,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}
