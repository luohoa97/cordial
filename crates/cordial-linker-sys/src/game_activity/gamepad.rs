use super::*;

// `NativeInputInterface`'s six gamepad natives. Descriptors come from the APK's
// dex; what the integers mean is INFERRED (see `native/game_activity.cpp` and
// `cordial_runtime::android::gamepad`). Call them through that module, which
// holds the all-or-nothing resolution gate and the off switch.

/// `nativeGamepadConnectEventWithGamepadType(I id, I gamepadType)`. This build
/// has no type-less connect, and nothing says what the ordinals are; see
/// `android::gamepad::type_for`.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn gamepad_connect(native: *mut c_void, id: i32, gamepad_type: i32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `native` is the exported JNI native; `err` outlives the call.
    let rc =
        unsafe { cordial_input_gamepad_connect(native, id, gamepad_type, err.as_mut_ptr() as *mut c_char, err.len()) };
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
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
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
/// `key_code` is an Android `KEYCODE_BUTTON_*`. `value` is 1 held and 0
/// released, **not** `ACTION_DOWN`/`ACTION_UP`, which are the other way round
/// (ADR-064).
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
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

/// `nativeGamepadAxisEvent(I id, I axis, F x, F y, F z)`. The floats are read as
/// the `Vector3` that Lua's `InputObject.Position` is for a thumbstick.
/// INFERRED, with no control.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn gamepad_axis(native: *mut c_void, id: i32, axis: i32, x: f32, y: f32, z: f32) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: as above.
    let rc =
        unsafe { cordial_input_gamepad_axis(native, id, axis, x, y, z, err.as_mut_ptr() as *mut c_char, err.len()) };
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
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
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
/// The middle pair is read as Android's `(axis, source)` motion-range key, the
/// least established reading of the six.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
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
