//! Resolving the natives Cordial's input goes through.

use cordial_linker_sys as linker;

use crate::natives::report_native;

/// Resolve the input path Roblox's own interface reads. The engine accepts AGDK's
/// `onTouchEventNative` and its Lua interface ignores it.
pub(crate) fn resolve(lib: linker::Library) {
    let mv = lib
        .symbol("Java_com_roblox_engine_jni_NativeInputInterface_nativePassMouseMove")
        .unwrap_or(std::ptr::null_mut());
    let bt = lib
        .symbol("Java_com_roblox_engine_jni_NativeInputInterface_nativePassMouseButton")
        .unwrap_or(std::ptr::null_mut());
    let wh = lib
        .symbol("Java_com_roblox_engine_jni_NativeInputInterface_nativePassMouseWheel")
        .unwrap_or(std::ptr::null_mut());
    let ke =
        lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativePassKeyEvent").unwrap_or(std::ptr::null_mut());
    let tx = lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativePassText").unwrap_or(std::ptr::null_mut());
    let sy = lib
        .symbol("Java_com_roblox_engine_jni_NativeGLInterface_syncTextboxTextAndCursorPosition2")
        .unwrap_or(std::ptr::null_mut());
    let uk =
        lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_updateKeyboardSize").unwrap_or(std::ptr::null_mut());
    cordial_runtime::android::input::set_input_natives(mv, bt, wh, ke, tx, sy, uk);
    if mv.is_null() || bt.is_null() {
        tracing::debug!(target: "input", "NativeInputInterface not fully exported; UI input will not work");
    }
    // Named apart from the pair above: a build without only this one has a working
    // pointer and a dead scroll wheel.
    report_native("nativePassMouseWheel", !wh.is_null(), "the scroll wheel will do nothing");

    // Resolved and stored together: `set_gamepad_natives` stores none if one is
    // missing, because a build with the event natives and not the registration ones
    // would take every button and know nothing of the device.
    {
        let sym = |n: &str| lib.symbol(n).unwrap_or(std::ptr::null_mut());
        let missing = cordial_runtime::android::input::set_gamepad_natives(
            sym("Java_com_roblox_engine_jni_NativeInputInterface_nativeGamepadConnectEventWithGamepadType"),
            sym("Java_com_roblox_engine_jni_NativeInputInterface_nativeGamepadDisconnectEvent"),
            sym("Java_com_roblox_engine_jni_NativeInputInterface_nativeGamepadButtonEvent"),
            sym("Java_com_roblox_engine_jni_NativeInputInterface_nativeGamepadAxisEvent"),
            sym("Java_com_roblox_engine_jni_NativeInputInterface_nativeSetGamepadSupportedKeyWithGamepadType"),
            sym("Java_com_roblox_engine_jni_NativeInputInterface_nativeSetGamepadSupportedMotionWithGamepadType"),
        );
        if missing.is_empty() {
            tracing::debug!(target: "input", "gamepad natives resolved (all six)");
        } else {
            tracing::warn!(
                target: "input",
                "gamepad disabled; not exported: {}",
                missing.join(", ")
            );
        }
    }

    // Whether the engine wants the pointer locked to the window's centre. See
    // `input::engine_wants_pointer_lock` for what is still `INFERRED`.
    let ml = lib
        .symbol("Java_com_roblox_engine_jni_NativeInputInterface_nativeGetMainWindowIsMouseLockedCenter")
        .unwrap_or(std::ptr::null_mut());
    cordial_runtime::android::input::set_mouse_lock_native(ml);
    // Touch, `(IFFIII)V` in the dex. What its three action values mean is
    // `INFERRED`: see `input::TOUCH_DOWN`.
    let pi =
        lib.symbol("Java_com_roblox_engine_jni_NativeInputInterface_nativePassInput").unwrap_or(std::ptr::null_mut());
    cordial_runtime::android::input::set_pass_input_native(pi);
    report_native("nativePassInput", !pi.is_null(), "touch reaches AGDK only");
    // Where the focused text box is. `showKeyboard` volunteers this too and is
    // preferred, but it does so before a modal has laid out: see
    // `sync_text_overlay`.
    let gt =
        lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeGetTextBoxInfo").unwrap_or(std::ptr::null_mut());
    cordial_runtime::android::input::set_textbox_info_native(gt);
    report_native("nativeGetTextBoxInfo", !gt.is_null(), "a box focused with no geometry falls back to a placed bar");
    // Enter on a single-line box, once the final text is synced. See
    // `input::return_pressed`.
    let rp = lib
        .symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeReturnPressedFromOnScreenKeyboard")
        .unwrap_or(std::ptr::null_mut());
    cordial_runtime::android::input::set_return_pressed_native(rp);
    report_native(
        "nativeReturnPressedFromOnScreenKeyboard",
        !rp.is_null(),
        "Enter on a single-line box reaches the engine as a raw key",
    );
    report_native(
        "nativeGetMainWindowIsMouseLockedCenter",
        !ml.is_null(),
        "pointer capture falls back to the mouse button alone",
    );
}
