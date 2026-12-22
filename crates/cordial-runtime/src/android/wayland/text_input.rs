//! Input methods through `zwp_text_input_v3`.

use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::Ordering;

use super::protocol::{
    TextInputListener, TEXT_INPUT_COMMIT, TEXT_INPUT_DISABLE, TEXT_INPUT_ENABLE, TEXT_INPUT_SET_CONTENT_TYPE,
    TEXT_INPUT_SET_CURSOR_RECTANGLE, TEXT_INPUT_SET_SURROUNDING_TEXT,
};
use super::{current, WaylandWindow};

/// One accumulated `zwp_text_input_v3` double-buffer group — see the module
/// doc's "double-buffered" paragraph. `None` means "this event type did not
/// arrive since the last `done`", which is different from arriving with an
/// empty/null payload — that distinction is exactly what an
/// `Option<Option<_>>` expresses and a plain default-empty value would lose.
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
    /// `input::edit_text_buffer`'s buffer on purpose: see the `wayland` module doc.
    pub(super) preedit: Option<(String, i32, i32)>,
    pub(super) pending: PendingImeGroup,
    /// Whether `enable()` has been sent for the currently focused box, so
    /// enable/disable only fire on an actual focus transition rather than on
    /// every input-pump tick.
    pub(super) enabled: bool,
    /// The last `textbox_generation()` this was synchronised against.
    pub(super) synced_generation: Option<u32>,
    /// Whether the input method has produced any text for the current focus
    /// session — set by the first `commit_string` or `preedit_string` to
    /// arrive, cleared on `leave`.
    ///
    /// This is what stops the two paths inserting the same character twice.
    /// Both `wl_keyboard` and `zwp_text_input_v3` can deliver text, and which
    /// one actually does depends entirely on the user's setup: with no input
    /// source configured — `org.gnome.desktop.input-sources sources` empty,
    /// which is the default on a fresh GNOME — the compositor answers `enable`
    /// with nothing but `done`, and every character arrives through
    /// `wl_keyboard`. Configure an engine such as ibus typing-booster and the
    /// same keystrokes arrive as preedit and commits instead, with the
    /// compositor free to also forward the raw key.
    ///
    /// So neither path can be the only one, and neither can be trusted to be
    /// silent. The keyboard path inserts text only while this is false; once
    /// an input method speaks for this session it owns the text and the
    /// keyboard is left to arrows, Enter and shortcuts.
    pub(super) ime_producing: bool,
}

// -------------------------------------------------------------------- IME
//
// See the `wayland` module doc's "double-buffered" and "preedit and committed text"
// paragraphs before changing anything below.

/// Splice a composing string into committed text at the caret, and report
/// where the caret should now appear to be. A pure function so its several
/// cases (no preedit; preedit with a mid-string cursor; preedit replacing the
/// prior one entirely) are unit-testable without any Wayland state at all —
/// see the tests at the bottom of this file.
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

    // `cursor_begin` is a byte offset *within the preedit text*, per the
    // protocol; -1 means "the IME expresses no cursor position", which is
    // treated as "at the end of the composing text" — a reasonable default
    // and never worse than pinning it to the start.
    let want = if *cursor_begin < 0 { preedit_text.len() } else { (*cursor_begin as usize).min(preedit_text.len()) };
    let boundary = (0..=want).rev().find(|&i| preedit_text.is_char_boundary(i)).unwrap_or(0);
    let preedit_chars_before_cursor = preedit_text[..boundary].chars().count() as i32;

    (spliced, committed_caret_chars + preedit_chars_before_cursor)
}

impl WaylandWindow {
    /// Forward committed-text-with-preedit-spliced-at-the-caret to the
    /// engine — the one place both the hardware-key path and the IME `done`
    /// path funnel through, so they cannot disagree about how a live preedit
    /// is displayed.
    pub(super) fn send_current_text(&self, which: i64) {
        let (committed, caret) = super::input::text_buffer_snapshot();
        let preedit = self.ime.lock().unwrap_or_else(|e| e.into_inner()).preedit.clone();
        let (text, caret) = splice_preedit(&committed, caret, preedit.as_ref());
        super::input::pass_text(which, &text, caret);
        // The same resolution `sync_text_overlay` uses, and through the same
        // function so the two cannot drift apart again.
        let generation = cordial_linker_sys::game_activity::textbox_generation();
        let (info, placed) = self.resolve_textbox_geometry(generation);
        self.update_text_overlay(generation, super::input::text_buffer_revision(), &text, caret, info, placed);
    }

    /// Whether the `gtk::Text` placed on the focused box is the authority for
    /// the text, rather than this module's buffer.
    ///
    /// It is, whenever a Roblox TextBox has focus, because that is exactly when
    /// the widget is visible and holding GTK's keyboard focus --
    /// `set_text_overlay` shows it and grabs focus on the same signal this
    /// reads. Deliberately the same condition rather than a second flag: two
    /// notions of "is the editor up" that can disagree is how the overlay and
    /// the input region got out of step before.
    pub(super) fn editor_owns_text(&self) -> bool {
        cordial_linker_sys::game_activity::focused_textbox().is_some()
    }

    /// The development control surface's `paste`/`settext`, dispatched to
    /// whichever GTK primitive a real edit of that shape uses --
    /// [`host_window::HostWindow::editor_paste_at_caret`] calls the same
    /// `delete_selection`/`insert_text` pair GTK's own Ctrl+V handler does,
    /// and `editor_set_text` is `set_text`, the primitive `set_text_overlay`
    /// already reaches for when the engine reseeds the field. Either one fires
    /// the widget's ordinary `changed`/`cursor-position` signals, so
    /// `connect_editor_changed` -- installed once, in `open` -- mirrors the write
    /// into `TEXT_BUFFER`, pushes it to the engine and redraws, exactly as it
    /// would for a keystroke. See `clipboard::paste_text`/`clipboard::set_text`
    /// for why this is what runs instead of touching `TEXT_BUFFER` directly.
    ///
    /// Callers have already checked a box has focus and already flattened
    /// `text` -- this only decides which GTK primitive to use.
    ///
    /// **Now three-way, not two.** Added alongside the multi-line editor:
    /// [`cordial_window::host_window::HostWindow::editor_multiline_active`]
    /// reports which of `editor`/`editor_multiline`
    /// [`cordial_window::host_window::HostWindow::set_text_overlay`] most
    /// recently placed, which is the same widget GDK is currently handing
    /// keystrokes to -- so a `paste`/`settext` into a multi-line box lands in
    /// the widget that owns it and keeps its newlines, rather than in the
    /// single-line widget, which would silently flatten them.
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

    /// Drive `enable()`/`disable()` off the same focus signal `input.rs`
    /// already tracks (`focused_textbox`/`textbox_generation`), rather than
    /// this module inventing a second notion of "which box is focused". Cheap
    /// to call every pump tick: an atomic load and a comparison unless focus
    /// actually changed.
    pub(super) fn sync_ime_focus(&self) {
        if self.text_input.is_null() {
            return;
        }
        let generation = cordial_linker_sys::game_activity::textbox_generation();
        let (was_enabled, just_focused, just_blurred) = {
            let mut ime = self.ime.lock().unwrap_or_else(|e| e.into_inner());
            if ime.synced_generation == Some(generation) {
                return;
            }
            ime.synced_generation = Some(generation);
            let now_focused = cordial_linker_sys::game_activity::focused_textbox().is_some();
            let was_enabled = ime.enabled;
            ime.enabled = now_focused;
            if now_focused != was_enabled {
                ime.preedit = None;
                ime.pending = PendingImeGroup::default();
            }
            (was_enabled, now_focused && !was_enabled, !now_focused && was_enabled)
        };
        let _ = was_enabled;
        // **GTK's input method speaks for Cordial now, and this one stays
        // quiet.** The `wayland` module doc says whoever adds a focusable editable
        // widget to this window has to resolve which of the two
        // `zwp_text_input_v3` objects speaks, because GDK creates its own as
        // soon as such a widget takes focus. The widget is here, it owns the
        // text, and it is the one with the caret rectangle and the surrounding
        // context an input method actually needs -- so it wins, and Cordial's
        // object is never enabled while a box is focused.
        //
        // `disable()` on blur is still sent, and must be: an object left
        // enabled from before this change, or from a path that enabled it, is
        // an object still receiving preedit for a box that no longer exists.
        // Sending `disable` to an already-disabled text input is a no-op.
        //
        // Cordial's object is deliberately not destroyed. Whether two of them
        // on one seat is tolerated by every compositor is the open question
        // this change tests, and keeping the object makes the answer visible
        // rather than pre-empting it. If the widget's IME turns out not to
        // work, re-enabling this is one line.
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
            // hint=0 (none), purpose=0 (normal) — Roblox's own login form
            // does not expose which of its fields is the password field
            // anywhere this backend can read, so no field is marked
            // password-purpose. The practical cost is a candidate window
            // that may show what was composed for a password field, exactly
            // as it would for any other; there is no channel to do better
            // without engine-side support this module does not have.
            (self.wl.marshal_flags)(self.text_input, TEXT_INPUT_SET_CONTENT_TYPE, std::ptr::null(), 1, 0, 0u32, 0u32);
        }
        self.send_surrounding_text();
        self.send_cursor_rectangle();
        unsafe { (self.wl.marshal_flags)(self.text_input, TEXT_INPUT_COMMIT, std::ptr::null(), 1, 0) };
    }

    fn ime_disable(&self) {
        unsafe {
            (self.wl.marshal_flags)(self.text_input, TEXT_INPUT_DISABLE, std::ptr::null(), 1, 0);
            (self.wl.marshal_flags)(self.text_input, TEXT_INPUT_COMMIT, std::ptr::null(), 1, 0);
        }
    }

    /// Tell the IME what the field currently contains, so a predictive
    /// engine's corrections are made against real context rather than
    /// nothing. Sent once per focus gain rather than after every keystroke —
    /// an IME already knows what it itself just committed or deleted, so
    /// re-announcing state after every `done` this module *caused* would only
    /// add commit/serial churn without new information.
    fn send_surrounding_text(&self) {
        let (text, caret_chars) = super::input::text_buffer_snapshot();
        let caret_byte =
            text.char_indices().nth(caret_chars.max(0) as usize).map(|(i, _)| i).unwrap_or(text.len()) as i32;
        // The protocol caps surrounding text at 4000 bytes; Roblox's login
        // fields are nowhere near that, so no truncation is implemented.
        let Ok(cstr) = CString::new(text) else { return };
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

    /// Best-effort candidate-window placement.
    ///
    /// The reverse `showKeyboard` contract `input.rs` answers hands over a
    /// box's handle and contents, not its on-screen bounds (see
    /// `docs/analysis/log-text-entry.md` §1) — there is no engine API this backend can reach
    /// that reports where a text field is drawn. The last pointer position is
    /// used instead: it is where the user just clicked to focus the field,
    /// which is inside or very close to it in practice. That is a stand-in
    /// for real field geometry, not a claim of pixel accuracy.
    ///
    /// The offset is not decoration. `set_cursor_rectangle` is in the
    /// coordinate space of the surface the text input is *entered* on, and
    /// that is GTK's toplevel — a subsurface never takes keyboard focus, so it
    /// is never the entered surface. The pointer position this reads is
    /// canvas-local. Sending it unadjusted would put the candidate window a
    /// header bar and a drop shadow away from where the user is typing.
    fn send_cursor_rectangle(&self) {
        let (x, y) = self.pointer_position();
        let (ox, oy) = *self.placed_at.lock().unwrap_or_else(|e| e.into_inner());
        // `pointer_position` is in engine pixels; the text-input object lives
        // on GTK's toplevel and takes surface-local logical units there.
        let scale = self.scale();
        let (x, y) = (x / scale, y / scale);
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

    /// Apply one accumulated `zwp_text_input_v3` double-buffer group. Only
    /// `done` calls this — every other text-input event above only records
    /// into `ImeState::pending`, never touches the committed buffer or the
    /// composing string directly. See the `wayland` module doc.
    fn apply_ime_done(&self) {
        let Some(which) = cordial_linker_sys::game_activity::focused_textbox() else {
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

        // A `done` carrying nothing is an acknowledgement, not an edit. The
        // compositor sends one in reply to `enable()`, and with no input method
        // configured it sends *only* these — the trace of a working client
        // shows `done(2)` through `done(13)` with no commit_string between
        // them.
        //
        // Treating that as an empty edit is destructive, because what gets
        // pushed to the engine is this side's whole idea of the field's
        // contents, which at focus time is nothing:
        //
        //     textbox focused handle=139983126597760 current=0 bytes
        //     text -> "" caret=0                  <- the field is cleared here
        //     textbox blurred                     <- and the engine drops focus
        //
        // Every keystroke after that logged `focus=None`, because there was no
        // longer a focused box to type into. So: an empty group changes
        // nothing and must not reach the engine at all.
        if delete.is_none() && commit.is_none() && preedit_update.is_none() {
            return;
        }

        // Applied in protocol order: delete relative to the cursor as it
        // stood before this group, then the commit is inserted at the
        // (now-current) cursor, then the new preedit — which may be "no
        // preedit" if the IME sent a null/empty one, a real event per the
        // `wayland` module doc — replaces whatever was composing before.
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
            let _ = cordial_linker_sys::game_activity::text_input(handle, &committed, caret, caret);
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

/// `action` (version 2): the input method reports that the user activated the
/// field — the on-screen keyboard's Go/Search key. Nothing is done with it
/// because Cordial never sends `set_available_actions`, so the protocol says
/// no action is available and this cannot legitimately arrive; the slot exists
/// so that a compositor which sends it anyway is ignored rather than fatal.
/// If Roblox's `returnKeyType` is ever wired through (docs/analysis/log-text-entry.md §1), this is
/// where Enter-from-the-IME belongs.
unsafe extern "C" fn ti_action(_data: *mut c_void, _ti: *mut c_void, _action: u32, _serial: u32) {}
/// `language` (version 2): a BCP 47 tag for whatever the input method is
/// currently composing in, sent on creation and on every change. Roblox has no
/// call that takes it, so it is accepted and dropped.
unsafe extern "C" fn ti_language(_data: *mut c_void, _ti: *mut c_void, _language: *const c_char) {}
/// `preedit_hint` (version 2): how a range of the composing string should be
/// styled — underline, selection, spelling error. Cordial does not draw the
/// preedit itself (it splices it into the string the engine renders, see
/// `splice_preedit`), so there is nothing here to style. **This is event 8**,
/// the one whose absence produced the freeze recorded in the `wayland` module doc.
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
        // The caret is mid-string (after "he"), not at the end — a splice
        // that always appended at the end would be indistinguishable from a
        // commit in this test and would miss the actual bug class this
        // guards: composing in the middle of existing text.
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
        // "A new preedit_string replaces the previous one entirely" — the
        // `wayland` module doc's own rule. This is really documenting `ImeState`'s
        // assignment (`ime.pending.preedit = Some(...)`, not a push/append),
        // but `splice_preedit` only ever sees the current value, so an
        // out-of-date caller passing a stale preedit is exactly the bug this
        // would catch if `apply_ime_done` ever accumulated instead of
        // replacing.
        let after_first = splice_preedit("x", 1, Some(&("a".to_string(), 1, 1)));
        assert_eq!(after_first.0, "xa");
        let after_second = splice_preedit("x", 1, Some(&("ab".to_string(), 2, 2)));
        assert_eq!(after_second.0, "xab");
    }

    #[test]
    fn an_empty_preedit_still_splices_as_a_real_value() {
        // "An empty `preedit_string` clears composition; that is a real
        // event, not a no-op" — `Some(("", ..))` must behave identically to
        // `None` for display purposes (nothing to splice in), which this
        // checks explicitly rather than trusting an empty string to fall out
        // of the general case correctly.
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
