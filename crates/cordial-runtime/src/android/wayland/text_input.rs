//! Input methods through `zwp_text_input_v3`.

use std::ffi::{c_char, c_void, CString};

use super::protocol::{
    TextInputListener, TEXT_INPUT_COMMIT, TEXT_INPUT_DISABLE, TEXT_INPUT_ENABLE, TEXT_INPUT_SET_CONTENT_TYPE,
    TEXT_INPUT_SET_CURSOR_RECTANGLE, TEXT_INPUT_SET_SURROUNDING_TEXT,
};
use super::{current, WaylandWindow};

pub(super) struct ImeState {
    /// Whether `enable()` has been sent for the currently focused box, so
    /// enable/disable only fire on an actual focus transition rather than on
    /// every input-pump tick.
    pub(super) enabled: bool,
    /// The last `textbox_generation()` this was synchronised against.
    pub(super) synced_generation: Option<u32>,
    /// Whether the input method has produced text in this focus session, cleared
    /// on `leave`. **This stops characters arriving twice**: with no input source
    /// configured (fresh GNOME) everything comes through `wl_keyboard`, with one
    /// it comes as preedit and commits and the raw key may be forwarded too. So
    /// the keyboard inserts text only while this is false.
    pub(super) ime_producing: bool,
}

// -------------------------------------------------------------------- IME

impl WaylandWindow {
    /// Tell the engine what the focused box holds. **The editor is not written
    /// here**: this runs inside the editor's own change signal, and the pump's
    /// `sync_text_overlay` follows once that signal is over (#771).
    pub(super) fn send_current_text(&self, which: i64) {
        let (text, caret) = super::input::text_buffer_snapshot();
        super::input::pass_text(which, &text, caret);
    }

    /// Whether the `gtk::Text` owns the text: whenever a TextBox has focus, the
    /// same condition `set_text_overlay` shows it on. Deliberately no second
    /// flag that could disagree.
    pub(super) fn editor_owns_text(&self) -> bool {
        cordial_native::game_activity::focused_textbox().is_some()
    }

    /// devctl's `paste`/`settext`, applied to whichever editor widget is up
    /// (`editor_multiline_active`; the single-line one would flatten newlines),
    /// so the ordinary `changed` signals mirror it to the buffer and the engine.
    /// The caller has checked focus and flattened `text`.
    pub fn devctl_replace_editor_text(&self, text: &str, replace_all: bool) -> usize {
        if self.host.0.editor_multiline_active() {
            if replace_all {
                self.host.0.editor_multiline_set_text(text)
            } else {
                self.host.0.editor_multiline_paste_at_caret(text)
            }
        } else if replace_all {
            self.host.0.editor_set_text(text)
        } else {
            self.host.0.editor_paste_at_caret(text)
        }
    }

    /// `enable()`/`disable()` from the same focus signal the rest of input uses.
    /// Cheap enough for every pump tick.
    pub(super) fn sync_ime_focus(&self) {
        if self.text_input.is_null() {
            return;
        }
        let generation = cordial_native::game_activity::textbox_generation();
        let (was_enabled, just_focused, just_blurred) = {
            let mut ime = self.ime.lock().unwrap_or_else(|e| e.into_inner());
            if ime.synced_generation == Some(generation) {
                return;
            }
            ime.synced_generation = Some(generation);
            let now_focused = cordial_native::game_activity::focused_textbox().is_some();
            let was_enabled = ime.enabled;
            ime.enabled = now_focused;
            (was_enabled, now_focused && !was_enabled, !now_focused && was_enabled)
        };
        let _ = was_enabled;
        // **GTK's input method speaks, not this one.** The `gtk::Text` owns the
        // text and has the caret rectangle an input method needs, so Cordial's
        // object is never enabled while a box is focused. `disable()` on blur
        // is still sent. Whether every compositor tolerates two objects on a
        // seat is open.
        if just_focused {
            if !self.editor_owns_text() {
                self.ime_enable();
            }
        } else if just_blurred {
            self.ime_disable();
        }
    }

    fn ime_enable(&self) {
        // SAFETY: `self.text_input` is non-null — checked by the only caller,
        // `sync_ime_focus` — and every signature below matches
        // `TEXT_INPUT_METHODS`'s table exactly.
        unsafe {
            (self.wl.marshal_flags)(self.text_input, TEXT_INPUT_ENABLE, std::ptr::null(), 1, 0);
            // hint none, purpose normal: nothing tells us which field is the
            // password one, so a candidate window may show what was composed in
            // it.
            (self.wl.marshal_flags)(self.text_input, TEXT_INPUT_SET_CONTENT_TYPE, std::ptr::null(), 1, 0, 0u32, 0u32);
        }
        self.send_surrounding_text();
        self.send_cursor_rectangle();
        // SAFETY: as above.
        unsafe { (self.wl.marshal_flags)(self.text_input, TEXT_INPUT_COMMIT, std::ptr::null(), 1, 0) };
    }

    fn ime_disable(&self) {
        // SAFETY: as `ime_enable`; neither request has arguments.
        unsafe {
            (self.wl.marshal_flags)(self.text_input, TEXT_INPUT_DISABLE, std::ptr::null(), 1, 0);
            (self.wl.marshal_flags)(self.text_input, TEXT_INPUT_COMMIT, std::ptr::null(), 1, 0);
        }
    }

    /// Tell the IME the field's contents, once per focus gain; it already knows
    /// what it committed, and more would only churn serials.
    fn send_surrounding_text(&self) {
        let (text, caret_chars) = super::input::text_buffer_snapshot();
        let caret_byte =
            text.char_indices().nth(caret_chars.max(0) as usize).map(|(i, _)| i).unwrap_or(text.len()) as i32;
        // The protocol caps surrounding text at 4000 bytes; Roblox's login
        // fields are nowhere near that, so no truncation is implemented.
        let Ok(cstr) = CString::new(text) else { return };
        // SAFETY: as `ime_enable`, and `cstr` outlives the call, which copies it.
        unsafe {
            (self.wl.marshal_flags)(
                self.text_input,
                TEXT_INPUT_SET_SURROUNDING_TEXT,
                std::ptr::null(),
                1,
                0,
                cstr.as_ptr(),
                caret_byte,
                caret_byte,
            );
        }
    }

    /// Best-effort candidate window placement: the engine does not say where the
    /// box is (`docs/analysis/log-text-entry.md` §1), so use the last pointer
    /// position, which is where the user clicked. It is canvas-local and the
    /// entered surface is GTK's toplevel, so add the canvas offset.
    fn send_cursor_rectangle(&self) {
        let (x, y) = self.pointer_position();
        let (ox, oy) = *self.placed_at.lock().unwrap_or_else(|e| e.into_inner());
        // `pointer_position` is in engine pixels; the text-input object lives
        // on GTK's toplevel and takes surface-local logical units there.
        let scale = self.scale();
        let (x, y) = (x / scale, y / scale);
        // SAFETY: as `ime_enable`; the request is "iiii".
        unsafe {
            (self.wl.marshal_flags)(
                self.text_input,
                TEXT_INPUT_SET_CURSOR_RECTANGLE,
                std::ptr::null(),
                1,
                0,
                x as i32 + ox,
                y as i32 + oy,
                100i32,
                24i32,
            );
        }
    }
}

unsafe extern "C" fn ti_enter(_data: *mut c_void, _ti: *mut c_void, _surface: *mut c_void) {}
unsafe extern "C" fn ti_leave(_data: *mut c_void, _ti: *mut c_void, _surface: *mut c_void) {
    // Focus left this surface: whatever the input method was doing no longer
    // applies, so the keyboard path takes the text back until an input method
    // speaks again.
    if let Some(w) = current() {
        let mut ime = w.ime.lock().unwrap_or_else(|e| e.into_inner());
        ime.ime_producing = false;
    }
}

// **The text these carry is dropped.** The editor has GTK's own text-input
// object, and mutter sends every event to all of a client's objects, enabled or
// not, so text taken from here as well arrives twice. mutter also sends the end
// of a composition to one object only, which left the composing text in Cordial's
// copy to be added again at every change of the box (#771).
unsafe extern "C" fn ti_preedit_string(
    _data: *mut c_void,
    _ti: *mut c_void,
    _text: *const c_char,
    _cursor_begin: i32,
    _cursor_end: i32,
) {
    let Some(w) = current() else { return };
    // An input method has spoken for this session, so the keyboard path must
    // stop inserting text: see `ImeState::ime_producing`.
    w.ime.lock().unwrap_or_else(|e| e.into_inner()).ime_producing = true;
}
unsafe extern "C" fn ti_commit_string(_data: *mut c_void, _ti: *mut c_void, _text: *const c_char) {}
unsafe extern "C" fn ti_delete_surrounding_text(_data: *mut c_void, _ti: *mut c_void, _before: u32, _after: u32) {}
unsafe extern "C" fn ti_done(_data: *mut c_void, _ti: *mut c_void, _serial: u32) {}

/// `action` (version 2): ignored. Cordial never sends `set_available_actions`,
/// so it should not arrive; the slot keeps that from being fatal. Enter from the
/// IME would go here if `returnKeyType` were wired through.
unsafe extern "C" fn ti_action(_data: *mut c_void, _ti: *mut c_void, _action: u32, _serial: u32) {}
/// `language` (version 2): a BCP 47 tag for whatever the input method is
/// currently composing in, sent on creation and on every change. Roblox has no
/// call that takes it, so it is accepted and dropped.
unsafe extern "C" fn ti_language(_data: *mut c_void, _ti: *mut c_void, _language: *const c_char) {}
/// `preedit_hint` (version 2, **event 8**): ignored, as GTK draws the preedit. Its
/// slot missing froze the display.
unsafe extern "C" fn ti_preedit_hint(_data: *mut c_void, _ti: *mut c_void, _start: u32, _end: u32, _hint: u32) {}

pub(super) static TEXT_INPUT_LISTENER: TextInputListener = TextInputListener {
    enter: ti_enter,
    leave: ti_leave,
    preedit_string: ti_preedit_string,
    commit_string: ti_commit_string,
    delete_surrounding_text: ti_delete_surrounding_text,
    done: ti_done,
    action: ti_action,
    language: ti_language,
    preedit_hint: ti_preedit_hint,
};
