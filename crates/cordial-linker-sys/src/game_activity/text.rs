use super::*;

/// `GameActivity.onTextInputEventNative`: the whole field contents. Android text
/// fields receive state, not keystrokes, so keys alone leave boxes empty.
pub fn text_input(handle: i64, text: &str, sel_start: i32, sel_end: i32) -> Result<(), String> {
    let t = CString::new(text).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `t` and `err` outlive the call.
    let rc = unsafe {
        cordial_game_activity_text_input(
            handle,
            t.as_ptr(),
            sel_start,
            sel_end,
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

/// Which text box the engine has focus in, learned from `showKeyboard`.
/// `None` when nothing is focused — text must then not be sent at all,
/// rather than sent to handle 0, which is what left the login form empty.
pub fn focused_textbox() -> Option<i64> {
    // SAFETY: a plain atomic load on the C++ side.
    match unsafe { cordial_textbox_handle() } {
        0 => None,
        h => Some(h),
    }
}

/// Bumped on every focus change. Editing state keyed on this reseeds when
/// focus moves, without comparing handles — a handle can be reused once a
/// box is destroyed, so equal handles do not imply the same box.
pub fn textbox_generation() -> u32 {
    // SAFETY: a plain atomic load on the C++ side.
    unsafe { cordial_textbox_generation() as u32 }
}

/// Bumped by `onLuaTextBoxPropertyChangedCallback`, deliberately a
/// separate counter from [`textbox_generation`] — see the comment on
/// `g_textbox_property_generation` in `native/android_classes.cpp` for
/// why folding the two together would be wrong, not just redundant.
pub fn textbox_property_generation() -> u32 {
    // SAFETY: a plain atomic load on the C++ side.
    unsafe { cordial_textbox_property_generation() as u32 }
}

/// The spec for the editor drawn over the focused text box, as the engine handed
/// it to `showKeyboard`.
///
/// A `#[repr(C)]` mirror of `CordialTextBoxInfo` in `native/android_classes.cpp`,
/// so the layout must match field for field. The values are the fifteen arguments
/// of `NativeTextBoxInfo`'s constructor, `(FFFFFZIIIIIIZZZ)`. The dex lists the
/// class's fields by name and never gives the constructor's order, so the slot
/// names rest on captures of real boxes and on the order in mocktail's
/// constructor (Apache-2.0, `src/jnivm/jnivm.cc`). Read the comment on
/// `CordialTextBoxInfo` before renaming anything.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RawTextBoxInfo {
    /// Left edge in surface pixels. Observed 470 for two boxes on a
    /// 1280-wide surface, one of them 340 wide, and 470 = (1280-340)/2.
    pub x: f32,
    /// Top edge in surface pixels; the coordinate that differed between two
    /// vertically stacked login fields.
    pub y: f32,
    pub width: f32,
    /// `INFERRED`: observed 22 against a `font_size` of 16, and only that way
    /// round makes a text field. Nothing else tells slots 3 and 4 apart.
    pub height: f32,
    /// `INFERRED`; see [`RawTextBoxInfo::height`].
    pub font_size: f32,
    /// Roblox's `TextBox.MultiLine`. Slot 5 comes from mocktail's constructor
    /// order; Cordial's own captures could not place it.
    pub multiline: i32,
    /// Roblox's `Enum.TextXAlignment`, slot 6: `Left` = 0, `Right` = 1,
    /// `Center` = 2. Not alphabetical order, and `gtk_xalign` in
    /// `cordial-window` depends on it.
    pub x_alignment: i32,
    /// Roblox's `Enum.TextYAlignment`: `Top` = 0, `Center` = 1,
    /// `Bottom` = 2. Confirmed as slot 7 alongside `x_alignment`.
    pub y_alignment: i32,
    /// Packed ARGB. Observed `0xffd5d5dd` on both login boxes, which is
    /// what identified this slot: nothing else in the class is a colour.
    pub text_color: i32,
    /// Roblox's font id for this box. Slot 9, which is what
    /// `editor_font::font_slot` already defaulted to.
    pub font: i32,
    /// Roblox's own input-type enum, not Android's `InputType`: the two
    /// login boxes reported 5 and 7, which are far too small for Android's
    /// packed class-plus-variation words. Slot 10.
    pub text_input_type: i32,
    /// Which action key the box asks for -- the two login boxes differed
    /// here, Next against Done. Slot 11.
    pub return_key_type: i32,
    /// Slot 12. Both single-line login boxes report 1, so this is not
    /// `multiline`, which is slot 5.
    pub manual_focus_release: i32,
    /// Roblox's `TextBox.TextWrapped`, slot 13, also from mocktail's order.
    pub text_wrapped: i32,
    /// The fifteenth slot, a third trailing boolean of unknown meaning. Leaving
    /// it out makes the whole hook fail to match.
    pub z14: i32,
}

/// `NativeGLInterface.nativeGetTextBoxInfo()`: the focused box's geometry asked
/// for now. A second opinion for when [`focused_textbox_info`] is unusable, not a
/// replacement: the search modal is focused with `w=0 h=0` and this returns real
/// geometry about a second later. `Ok(None)` is normal, as on the whole sign-in
/// page. It costs a JNI call and a Java object, so the caller decides how often
/// (see `sync_text_overlay`).
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn textbox_info_now(native: *mut c_void) -> Result<Option<RawTextBoxInfo>, String> {
    let mut info = RawTextBoxInfo::default();
    let mut err = vec![0u8; 512];
    // SAFETY: `info` is a live, fully initialised mirror of the C++ struct
    // and `err` outlives the call; both are only written into.
    let rc = unsafe {
        cordial_textbox_info_now(native, &mut info as *mut RawTextBoxInfo, err.as_mut_ptr() as *mut c_char, err.len())
    };
    match rc {
        1 => Ok(Some(info)),
        0 => Ok(None),
        _ => Err(take_err(err)),
    }
}

/// The focused box's spec, or `None` when nothing is focused or the engine gave
/// no `NativeTextBoxInfo` for it. Do not treat `None` as a zeroed box: an editor
/// at the origin reads as a layout bug and hides that the value never arrived.
pub fn focused_textbox_info() -> Option<RawTextBoxInfo> {
    let mut info = RawTextBoxInfo::default();
    // SAFETY: `info` is a live, fully initialised mirror of the C++ struct
    // and outlives the call, which only copies into it.
    let known = unsafe { cordial_textbox_info(&mut info as *mut RawTextBoxInfo) };
    if known == 0 {
        None
    } else {
        Some(info)
    }
}

/// The focused box's contents, as the engine reported them at focus time.
pub fn textbox_text() -> String {
    // SAFETY: `read_whole` passes a buffer writable for the length it gives.
    read_whole(|buf, n| unsafe { cordial_textbox_text(buf, n) })
}

/// A string from a C++ side that copies what fits and returns the full length.
/// Never cut short: the editor sends what it was seeded with back to the engine,
/// so a short read deletes the rest of the player's text.
fn read_whole(mut read: impl FnMut(*mut c_char, c_int) -> c_int) -> String {
    let mut buf = vec![0u8; 4096];
    loop {
        let full = read(buf.as_mut_ptr() as *mut c_char, buf.len() as c_int);
        if full <= 0 {
            return String::new();
        }
        if (full as usize) < buf.len() {
            return String::from_utf8_lossy(&buf[..full as usize]).into_owned();
        }
        buf = vec![0u8; full as usize + 1];
    }
}

/// Moves each time `onLuaTextBoxChangedCallback` delivers text. A third
/// counter beside [`textbox_generation`] (focus changed) and
/// [`textbox_property_generation`] (geometry or style changed): this one
/// means "the engine has said what the box now contains".
pub fn engine_text_generation() -> u32 {
    // SAFETY: a plain atomic load on the C++ side.
    unsafe { cordial_textbox_engine_text_generation() as u32 }
}

/// What the engine last pushed through `onLuaTextBoxChangedCallback`, and
/// the [`textbox_generation`] that was current when it arrived. A caller
/// that finds the second no longer equals the first is holding text meant
/// for a box that has since lost focus.
pub fn engine_text() -> (String, u32) {
    let mut buf = vec![0u8; 4096];
    let mut focus_generation: u32 = 0;
    loop {
        // SAFETY: `buf` is writable for its full length and
        // `focus_generation` is a live out-parameter.
        let full = unsafe {
            cordial_textbox_engine_text(buf.as_mut_ptr() as *mut c_char, buf.len() as c_int, &mut focus_generation)
        };
        if full < 0 {
            return (String::new(), focus_generation);
        }
        if (full as usize) < buf.len() {
            let text = String::from_utf8_lossy(&buf[..full as usize]).into_owned();
            return (text, focus_generation);
        }
        buf = vec![0u8; full as usize + 1];
    }
}

/// Deliver `text` as `onLuaTextBoxChangedCallback` does, for devctl's
/// `enginetext` verb. Test-only: the engine never calls this, so report anything
/// measured through it as synthetic.
pub fn test_engine_text(text: &str) {
    let text = CString::new(text.replace('\0', "")).unwrap_or_default();
    // SAFETY: `text` outlives the call, which copies it.
    unsafe { cordial_textbox_engine_text_changed(text.as_ptr()) }
}

/// `NativeGLInterface.updateKeyboardSize` — tells the engine an editor is
/// up. Without it the engine focuses a box but never starts capturing.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn update_keyboard_size(
    native: *mut c_void,
    visible: bool,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `err` outlives the call.
    let rc = unsafe {
        cordial_input_update_keyboard_size(
            native,
            visible as c_int,
            x,
            y,
            w,
            h,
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

/// `NativeGLInterface.syncTextboxTextAndCursorPosition2` — the per-keystroke
/// text update. Takes no box handle: it applies to whatever has focus.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn sync_textbox(native: *mut c_void, text: &str, cursor: i32) -> Result<(), String> {
    let t = CString::new(text).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `t` and `err` outlive the call.
    let rc =
        unsafe { cordial_input_sync_textbox(native, t.as_ptr(), cursor, err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `NativeGLInterface.nativeReturnPressedFromOnScreenKeyboard`: Enter on a
/// single-line box, after the final text has been synced. Takes the
/// `showKeyboard` handle, like `nativePassText`.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it. `which` reaches the engine unchecked, so it must
/// be a handle `showKeyboard` issued, never [`SYNTHETIC_TEXTBOX_HANDLE`].
pub unsafe fn return_pressed(native: *mut c_void, which: i64) -> Result<(), String> {
    let mut err = vec![0u8; 512];
    // SAFETY: `err` outlives the call.
    let rc = unsafe { cordial_input_return_pressed(native, which, err.as_mut_ptr() as *mut c_char, err.len()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `NativeGLInterface.nativePassText` — text entered into a focused box.
///
/// `which` is the handle from `showKeyboard`, which is how the engine knows
/// which box the text belongs to.
///
/// # Safety
///
/// `native` must be the JNI export this call names, resolved with
/// [`crate::Library::symbol`] from a `libroblox.so` that is never `dlclose`d.
/// Nothing here can check it.
pub unsafe fn pass_text(native: *mut c_void, which: i64, text: &str, flag: bool, cursor: i32) -> Result<(), String> {
    let t = CString::new(text).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `t` and `err` outlive the call.
    let rc = unsafe {
        cordial_input_pass_text(
            native,
            which,
            t.as_ptr(),
            flag as c_int,
            cursor,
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

/// Bumped on every `InputConnection.setState`/`restartInput` the engine has
/// made — the outbound half of the IME contract, as distinct from
/// [`textbox_generation`]'s focus-change counter driven by `showKeyboard`.
pub fn ime_state_generation() -> u32 {
    // SAFETY: a plain atomic load on the C++ side.
    unsafe { cordial_ime_state_generation() }
}

/// The focused field's contents as the engine last reported them through
/// `InputConnection.setState`. Prefer it over `showKeyboard`'s one-shot bytes
/// once a `setState` has been seen for the current focus.
pub fn ime_state_text() -> String {
    // SAFETY: `read_whole` passes a buffer writable for the length it gives.
    read_whole(|buf, n| unsafe { cordial_ime_state_text(buf, n) })
}

/// The selection `InputConnection.setState` last reported, as `(start, end)` char
/// offsets. Roblox's boxes are single-caret, so `android::input` uses `end`.
pub fn ime_state_selection() -> (i32, i32) {
    let mut start: c_int = 0;
    let mut end: c_int = 0;
    // SAFETY: `start`/`end` are live out-parameters for the call.
    unsafe { cordial_ime_state_selection(&mut start, &mut end) };
    (start, end)
}

/// The handle devctl's `fakefocus` gives its synthetic box. No real engine
/// build has issued it, so nothing that takes a box handle may pass it on
/// to the engine: a native that looks the handle up would be handed a
/// number it never made.
pub const SYNTHETIC_TEXTBOX_HANDLE: i64 = 0x0063_6f72_6469_616c; // "cordial" in hex

/// Synthesise a focused `NativeTextBoxInfo` as the engine's `showKeyboard` hook
/// would, for devctl's `fakefocus` verb. Test-only: a reading taken through it
/// shows what the GTK side does with that spec, not what a real multi-line box
/// sends, which has not been captured. Say so when reporting one.
pub fn test_focus_textbox(handle: i64, text: &str, info: RawTextBoxInfo) {
    let text = CString::new(text.replace('\0', "")).unwrap_or_default();
    // SAFETY: `text` outlives the call, which only reads it, same as
    // `textbox_info_arrives_slot_for_slot` below.
    unsafe {
        cordial_textbox_test_focus(
            handle,
            text.as_ptr(),
            info.x,
            info.y,
            info.width,
            info.height,
            info.font_size,
            info.multiline,
            info.x_alignment,
            info.y_alignment,
            info.text_color,
            info.font,
            info.text_input_type,
            info.return_key_type,
            info.manual_focus_release,
            info.text_wrapped,
            info.z14,
        )
    }
}

/// Clear whatever [`test_focus_textbox`] focused -- the same
/// `cordial_textbox_blurred` call `hideKeyboard` makes, declared again in
/// this `extern` block so the binding exists outside `#[cfg(test)]` too.
pub fn test_blur_textbox() {
    // SAFETY: no arguments.
    unsafe { cordial_textbox_blurred() }
}
