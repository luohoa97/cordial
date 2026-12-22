//! Resolving the natives Cordial's input goes through.

use cordial_linker_sys as linker;

use crate::natives::report_native;

// Resolve the input path Roblox's own
// interface reads. AGDK's
// onTouchEventNative is accepted by the
// engine and ignored by the Lua UI; this
// is what actually moves anything.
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
    // Named separately from the pair
    // above, because a build that
    // exports move and button but not
    // wheel has a working pointer and a
    // dead scroll wheel — which is
    // exactly the report this line was
    // added chasing, and "UI input will
    // not work" would be the wrong
    // thing to print for it.
    report_native("nativePassMouseWheel", !wh.is_null(), "the scroll wheel will do nothing");

    // The six gamepad natives, resolved
    // together and stored together.
    //
    // Reported once here rather than at
    // first use, and named individually
    // when any is missing, because the
    // failure this guards against is
    // silent by construction: a build
    // exporting the event natives but
    // not the registration ones would
    // take every button event and have
    // been told nothing about the
    // device they belong to.
    // `set_gamepad_natives` stores none
    // of them in that case, so the
    // gap is here in the log rather
    // than in a player's hands.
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

    // The one native on this interface
    // Cordial reads rather than writes:
    // whether the engine wants the
    // pointer locked to the window
    // centre. Nothing had ever called
    // it, so a first-person camera had
    // no way to ask for the cursor.
    // See `input::engine_wants_pointer_lock`
    // for what is still INFERRED about
    // which direction it is meant to be
    // read in.
    let ml = lib
        .symbol("Java_com_roblox_engine_jni_NativeInputInterface_nativeGetMainWindowIsMouseLockedCenter")
        .unwrap_or(std::ptr::null_mut());
    cordial_runtime::android::input::set_mouse_lock_native(ml);
    // The finger counterpart to
    // nativePassMouseButton, and a
    // native Cordial had never called
    // because it had never had a
    // `wl_touch` to call it from. Its
    // descriptor `(IFFIII)V` is read
    // out of this build's dex; what
    // its three action values mean is
    // still INFERRED -- see
    // `input::TOUCH_DOWN`.
    let pi =
        lib.symbol("Java_com_roblox_engine_jni_NativeInputInterface_nativePassInput").unwrap_or(std::ptr::null_mut());
    cordial_runtime::android::input::set_pass_input_native(pi);
    report_native("nativePassInput", !pi.is_null(), "touch reaches AGDK only");
    // The other native on this
    // interface Cordial reads rather
    // than writes: where the focused
    // text box is. `showKeyboard`
    // volunteers the same thing and is
    // preferred, but it volunteers it
    // before a modal has laid out --
    // see `sync_text_overlay`.
    let gt =
        lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeGetTextBoxInfo").unwrap_or(std::ptr::null_mut());
    cordial_runtime::android::input::set_textbox_info_native(gt);
    report_native("nativeGetTextBoxInfo", !gt.is_null(), "a box focused with no geometry falls back to a placed bar");
    // Enter on a single-line box: what
    // Android's IME action listener
    // calls once the final text is
    // synced. See `input::return_pressed`.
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
