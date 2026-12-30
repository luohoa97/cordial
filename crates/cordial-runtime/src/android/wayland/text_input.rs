//! Input methods through `zwp_text_input_v3`.

use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::Ordering;

use super::protocol::{
    TextInputListener, TEXT_INPUT_COMMIT, TEXT_INPUT_DISABLE, TEXT_INPUT_ENABLE, TEXT_INPUT_SET_CONTENT_TYPE,
    TEXT_INPUT_SET_CURSOR_RECTANGLE, TEXT_INPUT_SET_SURROUNDING_TEXT,
};
use super::{current, WaylandWindow};

/// One double-buffered `zwp_text_input_v3` group, applied on `done`. `None`
/// (event not received) differs from an empty payload, hence `Option<Option<_>>`.
#[derive(Default)]
pub(super) struct PendingImeGroup {
    /// Outer: did `commit_string` arrive this group. Inner: its (nullable)
    /// text.
    commit: Option<Option<String>>,
    /// Outer: did `preedit_string` arrive this group. Inner: its (nullable)
    /// text plus the cursor range *within that preedit text*, in bytes.
    preedit: Option<Option<(String, i32, i32)>>,
    delete: Option<(u32, u32)>,
}

pub(super) struct ImeState {
    /// The composing string currently shown, spliced into the committed text
    /// at the caret — `None` when nothing is being composed. Kept apart from
    /// `input::edit_text_buffer`'s buffer on purpose: preedit is not committed.
    pub(super) preedit: Option<(String, i32, i32)>,
    pub(super) pending: PendingImeGroup,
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

/// Splice a composing string into committed text at the caret and report where
/// the caret should appear.
fn splice_preedit(committed: &str, committed_caret_chars: i32, preedit: Option<&(String, i32, i32)>) -> (String, i32) {
    let Some((preedit_text, cursor_begin, _cursor_end)) = preedit else {
        return (committed.to_string(), committed_caret_chars);
    };
    let caret_byte =
        committed.char_indices().nth(committed_caret_chars.max(0) as usize).map(|(i, _)| i).unwrap_or(committed.len());

    let mut spliced = String::with_capacity(committed.len() + preedit_text.len());
    spliced.push_str(&committed[..caret_byte]);
    spliced.push_str(preedit_text);
    spliced.push_str(&committed[caret_byte..]);

    // `cursor_begin` is a byte offset within the preedit; -1 (no cursor) means
    // the end.
    let want = if *cursor_begin < 0 { preedit_text.len() } else { (*cursor_begin as usize).min(preedit_text.len()) };
    let boundary = (0..=want).rev().find(|&i| preedit_text.is_char_boundary(i)).unwrap_or(0);
    let preedit_chars_before_cursor = preedit_text[..boundary].chars().count() as i32;

    (spliced, committed_caret_chars + preedit_chars_before_cursor)
}

impl WaylandWindow {
    /// Send committed text with the preedit spliced in. Both the hardware key
    /// path and IME `done` go through here.
    pub(super) fn send_current_text(&self, which: i64) {
        let (committed, caret) = super::input::text_buffer_snapshot();
        let preedit = self.ime.lock().unwrap_or_else(|e| e.into_inner()).preedit.clone();
        let (text, caret) = splice_preedit(&committed, caret, preedit.as_ref());
        super::input::pass_text(which, &text, caret);
        // The same resolution `sync_text_overlay` uses, and through the same
        // function so the two cannot drift apart again.
        let generation = cordial_native::game_activity::textbox_generation();
        let (info, placed) = self.resolve_textbox_geometry(generation);
        self.update_text_overlay(generation, super::input::text_buffer_revision(), &text, caret, info, placed);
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
            if now_focused != was_enabled {
                ime.preedit = None;
                ime.pending = PendingImeGroup::default();
            }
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

    /// Apply one group. Only `done` calls this; the other events just record into
    /// `ImeState::pending`.
    fn apply_ime_done(&self) {
        let Some(which) = cordial_native::game_activity::focused_textbox() else {
            // Nothing focused to apply this to — a group that arrived after a
            // blur raced `disable()`. Drop it rather than editing a buffer
            // whose focus generation has already moved on.
            let mut ime = self.ime.lock().unwrap_or_else(|e| e.into_inner());
            ime.pending = PendingImeGroup::default();
            return;
        };

        let (delete, commit, preedit_update) = {
            let mut ime = self.ime.lock().unwrap_or_else(|e| e.into_inner());
            let g = std::mem::take(&mut ime.pending);
            (g.delete, g.commit, g.preedit)
        };

        // **A `done` carrying nothing must not reach the engine.** It only
        // acknowledges `enable()`; treated as an edit it would clear the field
        // and the engine would drop focus.
        if delete.is_none() && commit.is_none() && preedit_update.is_none() {
            return;
        }

        // Protocol order: delete around the cursor as it was, insert the commit,
        // then replace the preedit (possibly with none).
        if let Some((before, after)) = delete {
            let _ = super::input::edit_text_buffer(super::input::Edit::DeleteSurrounding {
                before_bytes: before as usize,
                after_bytes: after as usize,
            });
        }
        if let Some(text) = commit {
            let text = text.unwrap_or_default();
            if !text.is_empty() {
                let _ = super::input::edit_text_buffer(super::input::Edit::Insert(&text));
            }
        }
        if let Some(new_preedit) = preedit_update {
            let mut ime = self.ime.lock().unwrap_or_else(|e| e.into_inner());
            ime.preedit = new_preedit;
        }

        let handle = self.active_handle.load(Ordering::Relaxed);
        if handle != 0 {
            let (committed, caret) = super::input::text_buffer_snapshot();
            let _ = cordial_native::game_activity::text_input(handle, &committed, caret, caret);
        }
        self.send_current_text(which);
        if handle != 0 {
            super::input::deliver_surface_redraw(handle);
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
        ime.preedit = None;
    }
}

unsafe extern "C" fn ti_preedit_string(
    _data: *mut c_void,
    _ti: *mut c_void,
    text: *const c_char,
    cursor_begin: i32,
    cursor_end: i32,
) {
    let Some(w) = current() else { return };
    // SAFETY: `text` is `zwp_text_input_v3.preedit_string`'s documented
    // nullable, NUL-terminated argument.
    let text = (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned());
    let mut ime = w.ime.lock().unwrap_or_else(|e| e.into_inner());
    // An input method has spoken for this session, so the keyboard path must
    // stop inserting text — see `ImeState::ime_producing`.
    ime.ime_producing = true;
    // A new preedit_string replaces the previous one entirely — this
    // assignment, not an append, is that rule.
    ime.pending.preedit = Some(text.map(|t| (t, cursor_begin, cursor_end)));
}

unsafe extern "C" fn ti_commit_string(_data: *mut c_void, _ti: *mut c_void, text: *const c_char) {
    let Some(w) = current() else { return };
    // SAFETY: as `ti_preedit_string`.
    let text = (!text.is_null()).then(|| unsafe { CStr::from_ptr(text) }.to_string_lossy().into_owned());
    let mut ime = w.ime.lock().unwrap_or_else(|e| e.into_inner());
    ime.pending.commit = Some(text);
}

unsafe extern "C" fn ti_delete_surrounding_text(_data: *mut c_void, _ti: *mut c_void, before: u32, after: u32) {
    let Some(w) = current() else { return };
    let mut ime = w.ime.lock().unwrap_or_else(|e| e.into_inner());
    ime.pending.delete = Some((before, after));
}

unsafe extern "C" fn ti_done(_data: *mut c_void, _ti: *mut c_void, _serial: u32) {
    if let Some(w) = current() {
        w.apply_ime_done();
    }
}

/// `action` (version 2): ignored. Cordial never sends `set_available_actions`,
/// so it should not arrive; the slot keeps that from being fatal. Enter from the
/// IME would go here if `returnKeyType` were wired through.
unsafe extern "C" fn ti_action(_data: *mut c_void, _ti: *mut c_void, _action: u32, _serial: u32) {}
/// `language` (version 2): a BCP 47 tag for whatever the input method is
/// currently composing in, sent on creation and on every change. Roblox has no
/// call that takes it, so it is accepted and dropped.
unsafe extern "C" fn ti_language(_data: *mut c_void, _ti: *mut c_void, _language: *const c_char) {}
/// `preedit_hint` (version 2, **event 8**): ignored, as the preedit is drawn by
/// the engine (`splice_preedit`). Its slot missing froze the display.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_preedit_leaves_committed_text_untouched() {
        let (text, caret) = splice_preedit("hello", 5, None);
        assert_eq!(text, "hello");
        assert_eq!(caret, 5);
    }

    #[test]
    fn preedit_is_spliced_at_the_caret_not_appended() {
        // Caret mid-string, where appending at the end would be wrong.
        let (text, caret) = splice_preedit("hello", 2, Some(&("XX".to_string(), 2, 2)));
        assert_eq!(text, "heXXllo");
        // Two committed chars before the caret, plus both preedit chars
        // (cursor_begin=2 is the end of a 2-char preedit).
        assert_eq!(caret, 4);
    }

    #[test]
    fn preedit_cursor_can_land_inside_the_composing_text() {
        // A predictive engine can put its cursor partway through what it is
        // suggesting, not only at the end — e.g. showing "ing" appended to a
        // stem with the cursor still after the stem.
        let (text, caret) = splice_preedit("run", 3, Some(&("ning".to_string(), 0, 0)));
        assert_eq!(text, "running");
        // cursor_begin=0 means the preedit's own cursor is at its start, so
        // the displayed caret stays at the committed caret (3), not
        // advanced into "ning".
        assert_eq!(caret, 3);
    }

    #[test]
    fn preedit_replaces_rather_than_appends_to_the_previous_one() {
        // A new preedit replaces the previous one; `apply_ime_done` must not
        // accumulate.
        let after_first = splice_preedit("x", 1, Some(&("a".to_string(), 1, 1)));
        assert_eq!(after_first.0, "xa");
        let after_second = splice_preedit("x", 1, Some(&("ab".to_string(), 2, 2)));
        assert_eq!(after_second.0, "xab");
    }

    #[test]
    fn an_empty_preedit_still_splices_as_a_real_value() {
        // An empty preedit clears composition and shows as no preedit.
        let (text, caret) = splice_preedit("hi", 2, Some(&(String::new(), 0, 0)));
        assert_eq!(text, "hi");
        assert_eq!(caret, 2);
    }

    #[test]
    fn preedit_splicing_counts_the_committed_caret_in_characters() {
        // The committed side of the splice takes a char index (that is what
        // `text_buffer_snapshot` reports), so a multi-byte character before
        // the caret must not shift where the preedit lands.
        let (text, caret) = splice_preedit("héllo", 2, Some(&("X".to_string(), 0, 0)));
        assert_eq!(text, "héXllo");
        assert_eq!(caret, 2);
    }
}
