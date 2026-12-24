use super::*;

/// `onWindowFocusChangedNative(hasFocus)`. `start` already drives the
/// `true` case inline at bring-up; this is for the `false` case Android
/// sends immediately before `onPauseNative` when a run ends.
/// `GameActivity.onTextInputEventNative` — the whole field contents.
///
/// Android text fields receive state, not keystrokes, which is why keys
/// alone left the login form's boxes empty.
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

/// The spec for the editor that has to be drawn over the focused text box,
/// as the engine handed it to `showKeyboard`.
///
/// Layout must match `CordialTextBoxInfo` in `native/android_classes.cpp`
/// field-for-field — this is a `#[repr(C)]` mirror, not a coincidence.
///
/// The fourteen values are `NativeTextBoxInfo`'s constructor arguments,
/// `(FFFFFZIIIIIIZZ)`. Slots that have been identified by watching real
/// boxes on the Login screen carry a name; the rest keep their slot number,
/// because the APK's declarations give the class's field list sorted by
/// name and never say which order the constructor takes them in. The long
/// comment on `CordialTextBoxInfo` in `native/android_classes.cpp` has the
/// captured numbers and the argument from each of them; read it before
/// renaming anything here.
///
/// Do not assume a numbered slot means what the field list's reading order
/// would suggest. That guess put `textColor` at slot 7 and it is at slot 8.
///
/// **`x_alignment`/`y_alignment` (slots 6/7) are confirmed, not
/// `INFERRED`, as of 2026-08-30** -- corroborated rather than guessed, by
/// mocktail's `NativeTextBoxInfo` constructor
/// (`~/Projects/mocktail/src/jnivm/jnivm.cc:4016-4024`, Apache-2.0), which
/// declares the same six ints in the order `xAlignment, yAlignment,
/// textColor, font, textInputType, returnKeyType`. That order is a fact
/// about Roblox's platform API and is taken as one; the values this
/// struct actually carries were captured from Cordial's own boxes and are
/// not mocktail's. See the long comment on `CordialTextBoxInfo` in
/// `native/android_classes.cpp` for the rest of the reasoning, and for
/// what these names are evidence of: two positional readings of the same
/// constructor agreeing, not a reflection of the real Java class.
///
/// Every slot but the fifteenth carries a name as of 2026-09-04.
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
    /// `INFERRED`. Observed 22 against a `font_size` of 16, and a 22px line
    /// box holding 16pt text is a text field where the reverse is not
    /// anything. Slots 3 and 4 are the two floats no observation has yet
    /// told apart.
    pub height: f32,
    /// `INFERRED`; see [`RawTextBoxInfo::height`].
    pub font_size: f32,
    /// Roblox's `TextBox.MultiLine`. Slot 5, settled 2026-09-04 by
    /// mocktail's constructor placing `textWrapped` at slot 13 -- which
    /// leaves 5 as the only candidate this project's own captures could
    /// not rule out. See `CordialTextBoxInfo` for both halves.
    pub multiline: i32,
    /// Roblox's `Enum.TextXAlignment`: `Left` = 0, `Right` = 1,
    /// `Center` = 2. Confirmed as slot 6 by mocktail's constructor field
    /// order; see this struct's own doc comment.
    ///
    /// **The ordinal-to-name mapping was wrong here until 2026-09-26.**
    /// This comment used to read `Left = 0, Center = 1, Right = 2` --
    /// alphabetical order, not Roblox's -- and nothing in this project had
    /// ever caught it: every real box captured so far reports `0`
    /// (`create.roblox.com/docs/reference/engine/enums/TextXAlignment`
    /// and `robloxapi.github.io/ref/enum/TextXAlignment.html`, checked
    /// against each other, both give `Left=0, Right=1, Center=2` -- the
    /// enum was reindexed at some point in Roblox's history, swapping
    /// `Right` and `Center`, and this struct's comment had the pre-reindex
    /// order). Fixed alongside `gtk_xalign` in
    /// `crates/cordial-window/src/host_window.rs`, which is where the wrong
    /// ordinal actually reached a pixel: it drew `Right`-styled boxes
    /// centred and `Center`-styled boxes flush right.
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
    /// Observed 1 on two single-line login fields, so this is *not*
    /// `multiline` — that is slot 5 or slot 13. Settling which wants a box
    /// that genuinely differs, such as an in-experience chat entry.
    /// Slot 12. Both login boxes reported 1.
    pub manual_focus_release: i32,
    /// Slot 13, which is what settles [`RawTextBoxInfo::multiline`].
    pub text_wrapped: i32,
    /// The fifteenth constructor slot. The dex signature is
    /// `(FFFFFZIIIIIIZZZ)` -- three trailing booleans, not two -- and
    /// omitting this one made the whole hook fail to match. Unnamed
    /// because nothing has established what it means, only that it exists.
    pub z14: i32,
}

/// `NativeGLInterface.nativeGetTextBoxInfo()` — the focused box's geometry
/// asked for now, rather than remembered from `showKeyboard`.
///
/// **Not a replacement for [`focused_textbox_info`], a second opinion when
/// that one is unusable.** The engine volunteers a spec at focus time and
/// sometimes volunteers it too early: Roblox's search modal is focused with
/// `w=0 h=0` and this call returns real geometry for the same box about a
/// second later. It is also null for the whole of the sign-in page, so
/// `Ok(None)` is an ordinary answer and not a failure.
///
/// `native` is `Java_com_roblox_engine_jni_NativeGLInterface_nativeGetTextBoxInfo`,
/// resolved by the loader. Calling this costs a JNI call and a Java object,
/// so the caller owns the decision about how often — see `sync_text_overlay`.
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
pub unsafe fn textbox_info_now(native: *mut c_void) -> Result<Option<RawTextBoxInfo>, String> {
    let mut info = RawTextBoxInfo::default();
    let mut err = vec![0u8; 512];
    // SAFETY: `info` is a live, fully initialised mirror of the C++ struct
    // and `err` outlives the call; both are only written into.
    let rc = unsafe {
        cordial_textbox_info_now(
            native,
            &mut info as *mut RawTextBoxInfo,
            err.as_mut_ptr() as *mut c_char,
            err.len(),
        )
    };
    match rc {
        1 => Ok(Some(info)),
        0 => Ok(None),
        _ => Err(take_err(err)),
    }
}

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
    let mut buf = vec![0u8; 4096];
    // SAFETY: `buf` is writable for its full length and outlives the call.
    let n = unsafe { cordial_textbox_text(buf.as_mut_ptr() as *mut c_char, buf.len() as c_int) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf8_lossy(&buf[..n as usize]).into_owned()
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

/// Deliver `text` exactly as `onLuaTextBoxChangedCallback` does -- for
/// devctl's `enginetext` verb.
///
/// **Test-only, and the engine never calls this.** A real engine-side
/// clear (a chat box emptied by sending) needs a signed-in session to
/// produce; this is the same entry point the callback uses, so the pump
/// side can be exercised without one. Anything measured through it is
/// synthetic and must be reported as such.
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
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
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
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn sync_textbox(native: *mut c_void, text: &str, cursor: i32) -> Result<(), String> {
    let t = CString::new(text).map_err(|e| e.to_string())?;
    let mut err = vec![0u8; 512];
    // SAFETY: `t` and `err` outlive the call.
    let rc = unsafe {
        cordial_input_sync_textbox(native, t.as_ptr(), cursor, err.as_mut_ptr() as *mut c_char, err.len())
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(take_err(err))
    }
}

/// `NativeGLInterface.nativeReturnPressedFromOnScreenKeyboard` -- Enter on
/// a single-line box, after the final text has been synced. Takes the
/// `showKeyboard` handle, like `nativePassText`.
///
/// # Safety
///
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` from the
/// process's own `JavaVM`. `which` is handed to the engine unchecked, so
/// it must be a handle `showKeyboard` issued, never
/// [`SYNTHETIC_TEXTBOX_HANDLE`].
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
/// `native` must be a live pointer to the exported JNI native this call
/// names, obtained via [`Library::symbol`] (or the module-level dlsym
/// equivalent) against a `libroblox.so` Cordial has `dlopen`'d and never
/// `dlclose`s. The C shim supplies the `JNIEnv`/`jobject` it invokes the
/// native with from the process's own `JavaVM`, not from anything passed
/// here -- so the one thing this call cannot check is that `native` really
/// is that resolved export and not a stale, null-masked, or wrong pointer.
pub unsafe fn pass_text(
    native: *mut c_void,
    which: i64,
    text: &str,
    flag: bool,
    cursor: i32,
) -> Result<(), String> {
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

/// Whether the engine last asked for a soft keyboard via
/// `InputConnection.setSoftKeyboardActive`. Not currently wired to
/// anything — `updateKeyboardSize` remains the outbound acknowledgement
/// path (see `android::input`'s `keyboard_report_enabled` doc) — kept
/// available for whichever future change replaces it, so that decision
/// does not also have to rediscover how to read this flag.
pub fn ime_soft_keyboard_active() -> bool {
    // SAFETY: a plain atomic load on the C++ side.
    unsafe { cordial_ime_soft_keyboard_active() != 0 }
}

/// The text `InputConnection.setState` last reported, i.e. what the engine
/// itself currently believes the focused field contains — the "real"
/// contents `android::input`'s reseed should prefer over `showKeyboard`'s
/// one-shot byte array once a `setState` has actually been observed for
/// the current focus.
pub fn ime_state_text() -> String {
    let mut buf = vec![0u8; 4096];
    // SAFETY: `buf` is writable for its full length and outlives the call.
    let n = unsafe { cordial_ime_state_text(buf.as_mut_ptr() as *mut c_char, buf.len() as c_int) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf8_lossy(&buf[..n as usize]).into_owned()
}

/// The selection `InputConnection.setState` last reported, as a
/// `(start, end)` char-offset pair. Roblox's own text boxes are
/// single-caret in practice, so `android::input` collapses this to
/// `end` for its own caret; the pair is returned as-is in case a future
/// caller needs a real selection range.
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

/// Synthesise a focused `NativeTextBoxInfo` exactly as the engine's own
/// `showKeyboard`/`<init>` hook would -- for devctl's `fakefocus` verb,
/// added alongside the multi-line `gtk::TextView` overlay so its GTK side
/// can be exercised without a running game.
///
/// **Test-only, and the engine never calls this.**
/// `native/android_classes.cpp` built `cordial_textbox_test_focus` for
/// this module's own `textbox_info_arrives_slot_for_slot` test below, to
/// prove the fifteen-slot layout survives the FFI boundary intact. This is
/// the same round trip, made reachable from outside the crate so devctl
/// can drive `WaylandWindow::sync_text_overlay`'s real placement and
/// styling code with a `multiline=1` box on demand. A reading taken
/// through it establishes that the GTK side does what the spec says --
/// it establishes nothing about what shape of spec a real multi-line
/// Roblox `TextBox` sends, which no capture in this project has yet held.
/// Say so plainly wherever a reading taken this way is reported.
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
