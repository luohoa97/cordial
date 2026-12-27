//! Text entry: the focused box's buffer, Enter, and what the engine pushes back.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use super::keyboard::keys_to_game_while_typing;
use super::trace::{emit_key_trace, redacted, trace_keys, trace_text};
use super::{report_unregistered, PASS_TEXT, RETURN_PRESSED, RETURN_PRESSED_CALLS, SYNC_TEXTBOX};

/// Enter on a single-line box, as an editor action.
///
/// On Android the box is an `EditText`: Enter syncs the final text and calls
/// `nativeReturnPressedFromOnScreenKeyboard(handle)`, and the engine decides
/// whether the box loses focus and whether its text clears. So Cordial neither
/// blurs the box nor clears it here. The caller has already synced the text.
///
/// A synthetic box (devctl's `fakefocus`) is counted and traced but not sent:
/// the engine never issued its handle.
pub fn return_pressed(which: i64) {
    let n = RETURN_PRESSED_CALLS.fetch_add(1, Ordering::Relaxed) + 1;
    let synthetic = which == cordial_linker_sys::game_activity::SYNTHETIC_TEXTBOX_HANDLE;
    if trace_text() {
        let spec = cordial_linker_sys::game_activity::focused_textbox_info();
        tracing::trace!(target: "input::text",
            "return pressed #{n} handle={which}{} multiline={} returnKeyType={} \
             manualFocusRelease={}",
            if synthetic { " (synthetic)" } else { "" },
            spec.map_or(-1, |i| i.multiline),
            spec.map_or(-1, |i| i.return_key_type),
            spec.map_or(-1, |i| i.manual_focus_release),
        );
    }
    if synthetic {
        if trace_text() {
            tracing::trace!(target: "input::text", "nativeReturnPressedFromOnScreenKeyboard not sent: synthetic box");
        }
        return;
    }
    let f = RETURN_PRESSED.load(Ordering::Relaxed);
    if f.is_null() {
        report_unregistered("nativeReturnPressedFromOnScreenKeyboard");
        return;
    }
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded; `which` is the handle `showKeyboard` issued for the focused box.
    let r = unsafe { cordial_linker_sys::game_activity::return_pressed(f, which) };
    if trace_text() {
        tracing::trace!(target: "input::text", "nativeReturnPressedFromOnScreenKeyboard({which}) -> {r:?}");
    }
    // **Then the final text.** A game's own TextBox (chat, a phone's message
    // field) is submitted by the final `nativePassText(.., finished = true)`,
    // which the Android listener sends unless the box releases its own focus;
    // without it Enter does nothing there. The order follows mocktail
    // (Apache-2.0, `src/runtime/roblox_text_editor.cc`, `FinishLocked`).
    // `INFERRED` for a real chat box (`docs/analysis/log-text-entry.md`).
    if r.is_ok() && finish_text_after_return(spec_release_flag(), return_passtext_enabled()) {
        let pass = PASS_TEXT.load(Ordering::Relaxed);
        if pass.is_null() {
            report_unregistered("nativePassText");
        } else {
            let (text, caret) = text_buffer_snapshot();
            // SAFETY: `pass` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded; `which` is the handle `showKeyboard` issued for the focused box.
            let p = unsafe { cordial_linker_sys::game_activity::pass_text(pass, which, &text, true, caret) };
            if trace_text() {
                tracing::trace!(target: "input::text", "nativePassText({which}, <{} bytes>, finished=true) -> {p:?}", text.len());
            }
        }
    }
}

/// Whether the engine can be told of Enter at all.
pub(super) fn can_return() -> bool {
    !RETURN_PRESSED.load(Ordering::Relaxed).is_null()
}

/// `manualFocusRelease` of the focused box, if there is one.
fn spec_release_flag() -> Option<i32> {
    cordial_linker_sys::game_activity::focused_textbox_info().map(|i| i.manual_focus_release)
}

/// `CORDIAL_RETURN_PASSTEXT=0` turns the final-text call off, as the control.
fn return_passtext_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("CORDIAL_RETURN_PASSTEXT").map_or(true, |v| v != "0"))
}

/// Whether Enter on a single-line box also sends the final text: yes unless the
/// box releases its own focus. An unreadable spec counts as not releasing.
fn finish_text_after_return(manual_focus_release: Option<i32>, enabled: bool) -> bool {
    enabled && manual_focus_release.unwrap_or(0) == 0
}

/// Whether this evdev code is an Enter key: the main one and the keypad's.
fn evdev_is_enter(code: i32) -> bool {
    matches!(code, 28 | 96)
}

/// Whether an Enter belongs to the editor over the focused box, not the engine.
///
/// A multi-line box gets its newline from the editor; a single-line box gets
/// [`return_pressed`], and without that native the raw key is the only way Enter
/// reaches the engine, so it is left alone.
fn enter_belongs_to_editor(evdev: i32, box_focused: bool, multiline: bool, can_return: bool) -> bool {
    evdev_is_enter(evdev) && box_focused && (multiline || can_return)
}

/// Enter keys whose press was withheld, so the release is withheld too, and a
/// press forwarded before focus still gets its release (the mirror of
/// `keyboard::FORWARDED_PRESSES`).
static WITHHELD_ENTERS: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// Whether the editor consumes this Enter transition; `true` means it must not
/// reach the engine by any path. Wayland only: on X11 the editor is its own GTK
/// window (ADR-062) and calls `return_pressed` itself.
pub fn editor_consumes_enter(down: bool, evdev: i32) -> bool {
    if !evdev_is_enter(evdev) || keys_to_game_while_typing() {
        return false;
    }
    let consumed = if down {
        let spec = cordial_linker_sys::game_activity::focused_textbox_info();
        let take = enter_belongs_to_editor(
            evdev,
            cordial_linker_sys::game_activity::focused_textbox().is_some(),
            spec.is_some_and(|i| i.multiline != 0),
            !RETURN_PRESSED.load(Ordering::Relaxed).is_null(),
        );
        if take {
            let mut w = WITHHELD_ENTERS.lock().unwrap_or_else(|e| e.into_inner());
            if !w.contains(&evdev) {
                w.push(evdev);
            }
        }
        take
    } else {
        let mut w = WITHHELD_ENTERS.lock().unwrap_or_else(|e| e.into_inner());
        match w.iter().position(|&c| c == evdev) {
            Some(i) => {
                w.remove(i);
                true
            }
            None => false,
        }
    };
    if consumed {
        if trace_keys() {
            emit_key_trace("wayland", down, Some(evdev), None, 0, "withheld: the editor owns Enter");
        }
        if trace_text() {
            tracing::trace!(target: "input::text", "Enter code={evdev} down={down} withheld from the engine: the editor owns it");
        }
    }
    consumed
}

pub fn pass_text(which: i64, text: &str, cursor: i32) {
    // Remembered before it goes, so the engine's reflection of it cannot be
    // mistaken for its own edit -- see `apply_engine_text`.
    echo_guard(|g| g.note_sent(text, std::time::Instant::now()));
    // The per-keystroke sync: this is the call that actually fills the field.
    let sync = SYNC_TEXTBOX.load(std::sync::atomic::Ordering::Relaxed);
    if !sync.is_null() {
        // SAFETY: `sync` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        if let Err(e) = unsafe { cordial_linker_sys::game_activity::sync_textbox(sync, text, cursor) } {
            if trace_text() {
                tracing::trace!(target: "input::text", "syncTextbox failed: {e}");
            }
        }
    }
    // `nativePassText` is not driven per keystroke. `syncTextbox` updates
    // whichever box has focus; `nativePassText` takes a handle and is the finish
    // call. Driving it per key does not make the engine draw a focused box
    // (`docs/analysis/log-text-entry.md`). `CORDIAL_PASS_TEXT_ON_KEY=1` turns it
    // on.
    static PASS_TEXT_ON_KEY: OnceLock<bool> = OnceLock::new();
    let f = if *PASS_TEXT_ON_KEY.get_or_init(|| std::env::var_os("CORDIAL_PASS_TEXT_ON_KEY").is_some()) {
        PASS_TEXT.load(std::sync::atomic::Ordering::Relaxed)
    } else {
        std::ptr::null_mut()
    };
    if !f.is_null() {
        // `nativePassText(long, String, boolean, int)`. The boolean's meaning is
        // not declared anywhere Cordial can read, so it stays a knob until a run
        // settles it: `CORDIAL_PASSTEXT_FLAG=1` sends true.
        static PASS_TEXT_FLAG: OnceLock<bool> = OnceLock::new();
        let flag = *PASS_TEXT_FLAG.get_or_init(|| std::env::var_os("CORDIAL_PASSTEXT_FLAG").is_some());
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        if let Err(e) = unsafe { cordial_linker_sys::game_activity::pass_text(f, which, text, flag, cursor) } {
            if trace_text() {
                tracing::trace!(target: "input::text", "passText failed: {e}");
            }
        }
    }
    if trace_text() {
        // The size, not the text. See `trace_text_contents` — this line used to
        // print a password in full on every keystroke of it.
        tracing::trace!(target: "input::text",
            "text -> {} caret={cursor} sync={} passText={}",
            redacted(text),
            !sync.is_null(),
            !f.is_null()
        );
    }
}

// ------------------------------------------------------------------ text entry

static TEXT_BUFFER: Mutex<TextField> = Mutex::new(TextField::new());

/// The editing state Cordial keeps for the engine. Android delegates editing to
/// the IME, and Cordial is that IME, so it owns the caret as well as the
/// contents. The caret counts `char`s, not bytes, as the engine is told. Both
/// backends drive it through [`Edit`].
struct TextField {
    pub(super) text: String,
    pub(super) caret: usize,
}

impl TextField {
    pub(super) const fn new() -> Self {
        TextField { text: String::new(), caret: 0 }
    }

    /// Byte offset of the caret, for slicing.
    fn byte_offset(&self) -> usize {
        self.text.char_indices().nth(self.caret).map(|(i, _)| i).unwrap_or(self.text.len())
    }

    fn len_chars(&self) -> usize {
        self.text.chars().count()
    }

    pub(super) fn seed(&mut self, text: String) {
        self.caret = text.chars().count();
        self.text = text;
    }

    /// As [`Self::seed`], with the caret from `InputConnection.setState`, clamped
    /// so that a stale `selectionEnd` cannot break the char arithmetic.
    fn seed_with_caret(&mut self, text: String, caret_chars: i32) {
        let len = text.chars().count();
        self.caret = caret_chars.max(0) as usize;
        if self.caret > len {
            self.caret = len;
        }
        self.text = text;
    }

    fn insert(&mut self, s: &str) {
        let at = self.byte_offset();
        self.text.insert_str(at, s);
        self.caret += s.chars().count();
    }

    /// Delete the character before the caret. False when there is nothing to
    /// delete, so the caller can avoid sending an unchanged state.
    fn backspace(&mut self) -> bool {
        if self.caret == 0 {
            return false;
        }
        self.caret -= 1;
        let at = self.byte_offset();
        self.text.remove(at);
        true
    }

    /// Delete the character at the caret — the `Delete` key, as distinct from
    /// backspace. Without it, correcting a typo means deleting everything after
    /// it too.
    fn delete(&mut self) -> bool {
        if self.caret >= self.len_chars() {
            return false;
        }
        let at = self.byte_offset();
        self.text.remove(at);
        true
    }

    /// Move the caret. Returns whether it moved, so a Left at position zero
    /// does not resend identical state.
    fn move_caret(&mut self, to: Caret) -> bool {
        let before = self.caret;
        self.caret = match to {
            Caret::Left => self.caret.saturating_sub(1),
            Caret::Right => (self.caret + 1).min(self.len_chars()),
            Caret::Home => 0,
            Caret::End => self.len_chars(),
        };
        self.caret != before
    }

    /// `zwp_text_input_v3.delete_surrounding_text`: remove `before` bytes before
    /// the caret and `after` bytes after it. The protocol counts bytes, so each
    /// cut is clamped to a UTF-8 boundary, deleting less than asked and never
    /// part of a codepoint.
    fn delete_surrounding(&mut self, before: usize, after: usize) -> bool {
        let caret_byte = self.byte_offset();

        let start = if before == 0 {
            caret_byte
        } else {
            let want = caret_byte.saturating_sub(before);
            // Forward from `want`, so one already on a boundary stays put.
            (want..=caret_byte).find(|&i| self.text.is_char_boundary(i)).unwrap_or(caret_byte)
        };
        let end = if after == 0 {
            caret_byte
        } else {
            let want = (caret_byte + after).min(self.text.len());
            (caret_byte..=want).rev().find(|&i| self.text.is_char_boundary(i)).unwrap_or(caret_byte)
        };
        if start == end {
            return false;
        }

        let removed_chars_before_caret = self.text[start..caret_byte].chars().count();
        self.text.replace_range(start..end, "");
        self.caret = self.caret.saturating_sub(removed_chars_before_caret);
        true
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Caret {
    Left,
    Right,
    Home,
    End,
}

/// The focus generation `TEXT_BUFFER` was last seeded for. `showKeyboard` bumps
/// the engine's counter on every focus change; when this falls behind, the
/// buffer is another box's and is reseeded, or a username would carry into the
/// password field.
static TEXT_GENERATION: Mutex<Option<u32>> = Mutex::new(None);
/// Changes whenever the committed text buffer changes or is reseeded. The
/// Wayland overlay uses this as a cheap invalidation key, avoiding a clone of
/// the entire field and JNI metadata locks on every idle pump tick.
static TEXT_REVISION: AtomicU64 = AtomicU64::new(0);

/// What a key press means to the focused field.
pub enum Edit<'a> {
    Insert(&'a str),
    /// A block of text that may span lines: like `Insert`, but newlines are
    /// kept (other control characters are still refused). For the dev control
    /// surface's `paste` and `settext` into multi-line boxes.
    InsertLines(&'a str),
    Backspace,
    Delete,
    Move(Caret),
    /// `zwp_text_input_v3.delete_surrounding_text` — byte counts, not chars.
    /// See [`TextField::delete_surrounding`] for why that distinction is
    /// handled inside the buffer rather than by the caller pre-converting.
    DeleteSurrounding {
        before_bytes: usize,
        after_bytes: usize,
    },
}

/// Reseed the buffer when focus has moved (`textbox_generation()`), for both
/// [`edit_text_buffer`] and [`text_buffer_snapshot`].
///
/// The content comes from `InputConnection.setState` once one has arrived (it
/// carries a caret), else from `showKeyboard`'s snapshot. Deliberately not
/// reseeded on every `setState`: the engine may echo what Cordial just pushed,
/// and overwriting mid-keystroke is a feedback loop like the focus bounce
/// (`docs/analysis/log-text-entry.md`).
fn reseed_if_needed(buf: &mut TextField) {
    let generation = cordial_linker_sys::game_activity::textbox_generation();
    let mut seen = TEXT_GENERATION.lock().unwrap_or_else(|e| e.into_inner());
    if *seen != Some(generation) {
        if trace_text() {
            // **Lengths only, never the text**: one of these boxes is a password
            // field. `ime_gen` has been 0 on every run so far, meaning
            // `setState` never fires; this line would show if that changed.
            tracing::trace!(target: "input::text",
                "textbox reseed gen={generation} ime_gen={} ime_len={} showkb_len={}",
                cordial_linker_sys::game_activity::ime_state_generation(),
                cordial_linker_sys::game_activity::ime_state_text().chars().count(),
                cordial_linker_sys::game_activity::textbox_text().chars().count(),
            );
        }
        if cordial_linker_sys::game_activity::ime_state_generation() > 0 {
            let text = cordial_linker_sys::game_activity::ime_state_text();
            let (_, selection_end) = cordial_linker_sys::game_activity::ime_state_selection();
            buf.seed_with_caret(text, selection_end);
        } else {
            // No `setState` yet, which must not blank a pre-filled box.
            buf.seed(cordial_linker_sys::game_activity::textbox_text());
        }
        *seen = Some(generation);
        TEXT_REVISION.fetch_add(1, Ordering::Relaxed);
    }
}

/// Apply one edit to the focused field. Returns the contents and caret to send,
/// or `None` when nothing changed, so the engine does not redraw for nothing.
pub fn edit_text_buffer(edit: Edit<'_>) -> Option<(String, i32)> {
    let mut buf = TEXT_BUFFER.lock().unwrap_or_else(|e| e.into_inner());
    reseed_if_needed(&mut buf);

    let changed = match edit {
        Edit::Insert(s) => {
            // Control characters are not text. A field receives what a person
            // typed, not every key they pressed.
            if s.is_empty() || s.chars().any(|c| c.is_control()) {
                false
            } else {
                buf.insert(s);
                true
            }
        }
        Edit::InsertLines(s) => {
            if s.is_empty() || s.chars().any(|c| c.is_control() && c != '\n') {
                false
            } else {
                buf.insert(s);
                true
            }
        }
        Edit::Backspace => buf.backspace(),
        Edit::Delete => buf.delete(),
        Edit::Move(to) => buf.move_caret(to),
        Edit::DeleteSurrounding { before_bytes, after_bytes } => buf.delete_surrounding(before_bytes, after_bytes),
    };

    changed.then(|| {
        TEXT_REVISION.fetch_add(1, Ordering::Relaxed);
        (buf.text.clone(), buf.caret as i32)
    })
}

/// Flatten a bulk edit: CRLF becomes LF, newlines survive (a multi-line box
/// needs them), and other control characters become spaces, where
/// [`Edit::Insert`] would refuse the whole insert. Also used by
/// `clipboard::paste_text` and `set_text` for the widget path, so both backends
/// treat a payload alike.
pub fn flatten_for_field(text: &str) -> String {
    text.replace("\r\n", "\n").chars().map(|c| if c.is_control() && c != '\n' { ' ' } else { c }).collect()
}

/// `paste`/`settext`'s shared arithmetic: flatten, reject a payload over
/// `max_bytes`, and for `settext` clear the field first. Pure, so it can be
/// tested without a client.
fn compose_replacement(field: &mut TextField, text: &str, replace_all: bool, max_bytes: usize) -> Result<(), String> {
    if text.len() > max_bytes {
        return Err(format!("{} bytes; the limit is {max_bytes}", text.len()));
    }
    let flattened = flatten_for_field(text);
    if replace_all {
        // Clamped by `delete_surrounding` to whatever the field holds, same
        // as `clipboard::replace_focused_text`'s prototype did -- a caret
        // anywhere in the field still ends up with nothing on either side.
        field.delete_surrounding(1 << 30, 1 << 30);
    }
    if !flattened.is_empty() {
        field.insert(&flattened);
    }
    Ok(())
}

/// The devctl `paste`/`settext` buffer path, for X11 with
/// `CORDIAL_X11_EDITOR=off` (ADR-062) and Wayland before a window exists. **Not
/// used while a `gtk::Text` owns the field**: see `clipboard::paste_text`, which
/// writes the widget so it, this mirror and the engine cannot disagree.
///
/// `Ok(None)` means no box has focus. Otherwise returns the handle, contents and
/// caret for the caller to send; the engine is not touched here.
pub fn devctl_replace_text(
    text: &str,
    replace_all: bool,
    max_bytes: usize,
) -> Result<Option<(i64, String, i32)>, String> {
    // Asked here and not read off an empty result: `settext` with no text empties
    // the field, and the engine has to hear about that too.
    let Some(focused) = cordial_linker_sys::game_activity::focused_textbox() else {
        return Ok(None);
    };
    let mut buf = TEXT_BUFFER.lock().unwrap_or_else(|e| e.into_inner());
    reseed_if_needed(&mut buf);
    compose_replacement(&mut buf, text, replace_all, max_bytes)?;
    TEXT_REVISION.fetch_add(1, Ordering::Relaxed);
    Ok(Some((focused, buf.text.clone(), buf.caret as i32)))
}

/// Cheap invalidation key for consumers which only need a fresh snapshot
/// after the text buffer actually changes.
pub fn text_buffer_revision() -> u64 {
    TEXT_REVISION.load(Ordering::Relaxed)
}

/// The focused field's contents and caret, reseeding first as
/// [`edit_text_buffer`] does but without an edit. The IME bridge uses it to
/// splice preedit in at the caret for display.
pub fn text_buffer_snapshot() -> (String, i32) {
    let mut buf = TEXT_BUFFER.lock().unwrap_or_else(|e| e.into_inner());
    reseed_if_needed(&mut buf);
    (buf.text.clone(), buf.caret as i32)
}

/// The same reading without reseeding, for the control surface: a query must not
/// mutate the buffer it reports on.
pub fn text_buffer_peek() -> (String, i32) {
    let buf = TEXT_BUFFER.lock().unwrap_or_else(|e| e.into_inner());
    (buf.text.clone(), buf.caret as i32)
}

/// Take the editor widget's text as the truth. With a real `gtk::Text` owning the
/// field this buffer is only a mirror, kept for the overlay, preedit display,
/// reseeding, and X11 with `CORDIAL_X11_EDITOR=off` (ADR-062).
///
/// The generation is stamped current so [`reseed_if_needed`] does not overwrite
/// what was just typed.
pub fn adopt_editor_text(text: &str, caret: i32) {
    let mut buf = TEXT_BUFFER.lock().unwrap_or_else(|e| e.into_inner());
    let caret = caret.max(0) as usize;
    let caret = caret.min(text.chars().count());
    if buf.text == text && buf.caret == caret {
        return;
    }
    buf.text = text.to_owned();
    buf.caret = caret;
    *TEXT_GENERATION.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(cordial_linker_sys::game_activity::textbox_generation());
    TEXT_REVISION.fetch_add(1, Ordering::Relaxed);
}

// ------------------------------------------------------ engine-to-editor text

/// How long a text Cordial sent is expected back as an echo, which arrives
/// asynchronously: applying a late "o" after the user typed "ok" would undo a
/// keystroke. Kept short, because an entry never echoed would swallow a later
/// genuine push of the same text.
const ECHO_WINDOW: std::time::Duration = std::time::Duration::from_millis(1000);
/// More than a person types between two pump ticks, fewer than a paste storm.
const ECHO_CAPACITY: usize = 8;

/// Texts Cordial recently sent, for recognising the engine reflecting them back.
/// The bounded list, one entry used per echo, is mocktail's idea
/// (`RobloxTextEditor::ConsumePendingNativeEchoLocked`, Apache-2.0); the expiry
/// is for the reason on [`ECHO_WINDOW`]. `now` is a parameter so it is testable.
#[derive(Default)]
struct EchoGuard {
    sent: std::collections::VecDeque<(std::time::Instant, String)>,
}

impl EchoGuard {
    fn note_sent(&mut self, text: &str, now: std::time::Instant) {
        self.prune(now);
        // The editor re-sends identical state on caret moves; one entry is
        // enough and keeps the capacity for texts that differ.
        if self.sent.back().is_some_and(|(_, t)| t == text) {
            return;
        }
        if self.sent.len() >= ECHO_CAPACITY {
            self.sent.pop_front();
        }
        self.sent.push_back((now, text.to_owned()));
    }

    /// Whether `text` is the engine reflecting something Cordial sent. A match
    /// uses up that entry and every older one: replies come back in order, so
    /// the older ones were coalesced and would later eat a genuine push.
    fn consume_echo(&mut self, text: &str, now: std::time::Instant) -> bool {
        self.prune(now);
        match self.sent.iter().position(|(_, t)| t == text) {
            Some(i) => {
                self.sent.drain(..=i);
                true
            }
            None => false,
        }
    }

    fn prune(&mut self, now: std::time::Instant) {
        while self.sent.front().is_some_and(|(at, _)| now.saturating_duration_since(*at) > ECHO_WINDOW) {
            self.sent.pop_front();
        }
    }
}

static SENT_ECHOES: Mutex<Option<EchoGuard>> = Mutex::new(None);

fn echo_guard<R>(f: impl FnOnce(&mut EchoGuard) -> R) -> R {
    let mut g = SENT_ECHOES.lock().unwrap_or_else(|e| e.into_inner());
    f(g.get_or_insert_with(EchoGuard::default))
}

/// Where the caret goes when the engine rewrites a box under it. Kept if the new
/// text is the old with more appended and the caret was not at the end; otherwise
/// it goes to the end. Counts are characters.
fn caret_after_engine_text(old: &str, old_caret: usize, new: &str) -> usize {
    let new_len = new.chars().count();
    let old_len = old.chars().count();
    if !old.is_empty() && new.starts_with(old) && old_caret < old_len {
        old_caret.min(new_len)
    } else {
        new_len
    }
}

/// Apply the text `onLuaTextBoxChangedCallback` delivered to the mirror buffer,
/// from the pump. Returns whether it changed, so the next overlay sync seeds the
/// widget from it.
///
/// **The engine's text wins**, so that a chat box it empties on send is emptied
/// on screen. Except for an echo of what Cordial just sent ([`EchoGuard`]) and a
/// push tagged with a previous box's focus generation.
///
/// Deliberately no `text_input` call to refresh AGDK's copy: the engine acts on
/// it, which would be a loop. The next keystroke brings it level.
pub fn apply_engine_text() -> bool {
    static SEEN: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let generation = cordial_linker_sys::game_activity::engine_text_generation();
    if SEEN.swap(generation, Ordering::AcqRel) == generation {
        return false;
    }
    if cordial_linker_sys::game_activity::focused_textbox().is_none() {
        return false;
    }
    let (text, arrived_under) = cordial_linker_sys::game_activity::engine_text();
    if arrived_under != cordial_linker_sys::game_activity::textbox_generation() {
        if trace_text() {
            tracing::trace!(target: "input::text", "engine text dropped: it was for a previous box");
        }
        return false;
    }
    let mut buf = TEXT_BUFFER.lock().unwrap_or_else(|e| e.into_inner());
    // Seeded first, so "differs from what the box holds" compares against this
    // focus's text and not the previous box's.
    reseed_if_needed(&mut buf);
    // Echo first, even when the text also equals what the box holds -- the
    // common case, one keystroke and its reflection -- so the entry is used up
    // rather than left to swallow a genuine push of the same text later.
    if echo_guard(|g| g.consume_echo(&text, std::time::Instant::now())) {
        if trace_text() {
            tracing::trace!(target: "input::text", "engine text is an echo of what was sent, ignored");
        }
        return false;
    }
    if buf.text == text {
        return false;
    }
    let caret = caret_after_engine_text(&buf.text, buf.caret, &text);
    if trace_text() {
        // Lengths only; see `trace_text_contents`.
        tracing::trace!(target: "input::text",
            "engine text applied: {} -> {} chars, caret {} -> {caret}",
            buf.text.chars().count(),
            text.chars().count(),
            buf.caret
        );
    }
    buf.text = text;
    buf.caret = caret;
    TEXT_REVISION.fetch_add(1, Ordering::Relaxed);
    true
}

#[cfg(test)]
mod tests {
    use super::super::trace::{pump_gap_is_a_stall, pump_phase_sentence};
    use super::*;

    /// Enter belongs to the editor on a multi-line box always, on a single-line
    /// box only when the engine can be told about it, and never with no box.
    #[test]
    fn enter_goes_to_the_editor_only_where_something_can_act_on_it() {
        // (evdev, box focused, multiline, native present)
        assert!(enter_belongs_to_editor(28, true, true, false));
        assert!(enter_belongs_to_editor(96, true, true, true));
        assert!(enter_belongs_to_editor(28, true, false, true));
        // A game's own box sends its final text after the return call; a box that
        // releases its own focus (the sign-in fields) does not.
        assert!(!pump_gap_is_a_stall(999, 120_000));
        assert!(pump_gap_is_a_stall(1000, 120_000));
        assert!(!pump_gap_is_a_stall(30_000, 20_000), "loading the engine is not a stall");
        let inside = pump_phase_sentence(3057, 3051, 3055);
        assert!(inside.contains("ran for 3055 ms (3051 ms of that in GTK's main loop)"), "{inside}");
        assert!(inside.contains("so 2 ms of the gap were outside"), "{inside}");
        let outside = pump_phase_sentence(3020, 0, 1);
        assert!(outside.contains("so 3019 ms of the gap were outside"), "{outside}");
        assert!(finish_text_after_return(Some(0), true));
        assert!(finish_text_after_return(None, true));
        assert!(!finish_text_after_return(Some(1), true), "the box releases its own focus");
        assert!(!finish_text_after_return(Some(0), false), "the control switch");
        assert!(!enter_belongs_to_editor(28, true, false, false), "no native: the raw key is all there is");
        assert!(!enter_belongs_to_editor(28, false, true, true), "no box, no editor");
        assert!(!enter_belongs_to_editor(30, true, true, true), "only Enter");
    }

    fn at(ms: u64, base: std::time::Instant) -> std::time::Instant {
        base + std::time::Duration::from_millis(ms)
    }

    /// The reflection of a keystroke is recognised once, and only once.
    #[test]
    fn an_echo_of_what_was_sent_is_recognised_exactly_once() {
        let t0 = std::time::Instant::now();
        let mut g = EchoGuard::default();
        g.note_sent("ok", t0);
        assert!(g.consume_echo("ok", at(20, t0)));
        assert!(!g.consume_echo("ok", at(30, t0)), "an echo is used up by the first match");
    }

    /// "o" comes back after "ok" was typed: still an echo, and it must not be
    /// applied, or the box goes back a keystroke.
    #[test]
    fn a_stale_echo_of_an_earlier_keystroke_is_still_an_echo() {
        let t0 = std::time::Instant::now();
        let mut g = EchoGuard::default();
        g.note_sent("o", t0);
        g.note_sent("ok", at(60, t0));
        assert!(g.consume_echo("o", at(90, t0)));
        assert!(g.consume_echo("ok", at(100, t0)));
    }

    /// Matching the newer echo retires the older one, which was coalesced away
    /// and would otherwise sit there to eat a genuine push.
    #[test]
    fn a_newer_echo_retires_older_unreturned_ones() {
        let t0 = std::time::Instant::now();
        let mut g = EchoGuard::default();
        g.note_sent("o", t0);
        g.note_sent("ok", at(60, t0));
        assert!(g.consume_echo("ok", at(90, t0)));
        assert!(!g.consume_echo("o", at(95, t0)));
    }

    /// The chat-box case: "" was sent by backspacing a moment ago, and the engine
    /// clearing the box after Enter is the same string. Genuine only once the
    /// entry has expired.
    #[test]
    fn a_push_equal_to_an_old_send_is_genuine_once_the_entry_expires() {
        let t0 = std::time::Instant::now();
        let mut g = EchoGuard::default();
        g.note_sent("", t0);
        assert!(!g.consume_echo("x", at(10, t0)), "text never sent is never an echo");
        assert!(!g.consume_echo("", at(1500, t0)), "expired entries do not match");
    }

    #[test]
    fn the_guard_is_bounded_and_drops_the_oldest() {
        let t0 = std::time::Instant::now();
        let mut g = EchoGuard::default();
        for i in 0..(ECHO_CAPACITY + 3) {
            g.note_sent(&i.to_string(), at(i as u64, t0));
        }
        assert!(!g.consume_echo("0", at(50, t0)));
        assert!(g.consume_echo(&(ECHO_CAPACITY + 2).to_string(), at(50, t0)));
    }

    #[test]
    fn a_caret_move_that_resends_identical_text_takes_one_entry() {
        let t0 = std::time::Instant::now();
        let mut g = EchoGuard::default();
        for i in 0..20 {
            g.note_sent("same", at(i, t0));
        }
        g.note_sent("other", at(30, t0));
        assert!(g.consume_echo("same", at(40, t0)));
    }

    #[test]
    fn the_caret_follows_text_it_was_at_the_end_of() {
        assert_eq!(caret_after_engine_text("ok", 2, "okay"), 4);
    }

    #[test]
    fn a_mid_text_caret_survives_a_pure_extension() {
        assert_eq!(caret_after_engine_text("ab", 1, "abc"), 1);
    }

    #[test]
    fn a_rewrite_puts_the_caret_at_the_end_in_characters() {
        // The chat box emptied by sending.
        assert_eq!(caret_after_engine_text("ok", 2, ""), 0);
        // A different string: the old position means nothing in it.
        assert_eq!(caret_after_engine_text("abc", 1, "xy"), 2);
        // Characters, not bytes.
        assert_eq!(caret_after_engine_text("a", 0, "h\u{e9}llo"), 5);
        // Shrinking never leaves the caret past the end.
        assert_eq!(caret_after_engine_text("abcdef", 5, "ab"), 2);
    }

    // -------------------------------------------------- devctl paste/settext
    //
    // Against `compose_replacement` with a throwaway `TextField`.

    #[test]
    fn devctl_settext_clears_before_inserting() {
        // Unlike `paste`, `settext` throws away what was there whatever the
        // caret's position was -- it is a replace, not an edit at a point.
        let mut f = TextField::new();
        f.seed("old content".into());
        f.move_caret(Caret::Home);
        compose_replacement(&mut f, "new", true, 1 << 20).unwrap();
        assert_eq!(f.text, "new");
        assert_eq!(f.caret, 3);
        compose_replacement(&mut f, "", true, 1 << 20).unwrap();
        assert_eq!((f.text.as_str(), f.caret), ("", 0), "no text empties the field");
    }

    #[test]
    fn devctl_paste_inserts_at_the_caret_without_clearing() {
        // The rest of the field survives -- this is Ctrl+V's semantics, not
        // select-all's.
        let mut f = TextField::new();
        f.seed("hello".into());
        f.move_caret(Caret::Home);
        f.move_caret(Caret::Right);
        f.move_caret(Caret::Right); // caret between "he" and "llo"
        compose_replacement(&mut f, "XY", false, 1 << 20).unwrap();
        assert_eq!(f.text, "heXYllo");
        assert_eq!(f.caret, 4);
    }

    #[test]
    fn devctl_replace_rejects_a_payload_over_the_limit() {
        let mut f = TextField::new();
        let err = compose_replacement(&mut f, "toolong", false, 3).unwrap_err();
        assert!(err.contains("7 bytes"), "error should name the size it saw: {err}");
        assert_eq!(f.text, "", "a rejected payload must not touch the field");
    }

    #[test]
    fn devctl_replace_flattens_control_characters_but_keeps_newlines() {
        // Unlike the single-line clipboard path a newline survives here, and a
        // tab becomes a space. See `flatten_for_field`.
        let mut f = TextField::new();
        compose_replacement(&mut f, "a\nb\tc\r\nd", false, 1 << 20).unwrap();
        assert_eq!(f.text, "a\nb c\nd", "CRLF should collapse to one LF, not two lines");
    }

    #[test]
    fn a_caret_edits_where_it_is_not_at_the_end() {
        // Pinning the caret to the end of what is sent broke arrows and clicking
        // into the middle of a field.
        let mut f = TextField::new();
        f.seed("hello".into());
        assert_eq!(f.caret, 5);
        assert!(f.move_caret(Caret::Home));
        assert_eq!(f.caret, 0);
        f.insert("say ");
        assert_eq!(f.text, "say hello");
        assert_eq!(f.caret, 4);
    }

    #[test]
    fn backspace_and_delete_are_not_the_same_key() {
        // Backspace removes before the caret, Delete at it. Treating Delete as
        // backspace loses the character on the wrong side of the cursor, which
        // is the sort of bug people describe as "it eats my text".
        let mut f = TextField::new();
        f.seed("abc".into());
        f.move_caret(Caret::Home);
        assert!(!f.backspace()); // nothing before the caret
        assert!(f.delete());
        assert_eq!(f.text, "bc");
        assert_eq!(f.caret, 0);
        f.move_caret(Caret::End);
        assert!(f.backspace());
        assert_eq!(f.text, "b");
    }

    #[test]
    fn the_caret_is_counted_in_characters_not_bytes() {
        // The engine is told a character offset. Counting bytes puts the caret
        // mid-codepoint for any non-ASCII input and slices a String there, which
        // panics rather than misbehaving quietly.
        let mut f = TextField::new();
        f.seed("héllo".into());
        assert_eq!(f.caret, 5);
        f.move_caret(Caret::Home);
        f.move_caret(Caret::Right);
        f.move_caret(Caret::Right);
        assert_eq!(f.caret, 2);
        f.insert("X");
        assert_eq!(f.text, "héXllo");
    }

    #[test]
    fn a_caret_move_that_goes_nowhere_reports_no_change() {
        // Left at position zero must not resend identical state; the engine
        // would redraw the field on every held arrow key for nothing.
        let mut f = TextField::new();
        f.seed("ab".into());
        f.move_caret(Caret::Home);
        assert!(!f.move_caret(Caret::Left));
        assert!(f.move_caret(Caret::Right));
        f.move_caret(Caret::End);
        assert!(!f.move_caret(Caret::Right));
    }

    #[test]
    fn delete_surrounding_counts_bytes_not_chars() {
        // "café" is 4 chars but 5 bytes (é is 2 bytes in UTF-8). An IME asking
        // to delete 2 bytes before the caret means "delete é", not "delete fé"
        // — treating the count as chars would delete one codepoint too many.
        let mut f = TextField::new();
        f.seed("café".into());
        assert_eq!(f.caret, 4);
        assert!(f.delete_surrounding(2, 0));
        assert_eq!(f.text, "caf");
        assert_eq!(f.caret, 3);
    }

    #[test]
    fn delete_surrounding_deletes_both_sides_of_the_caret() {
        // set_surrounding_text/delete_surrounding_text lets an IME correct
        // text on either side of where composition is happening, not only
        // backspace-style before the caret.
        let mut f = TextField::new();
        f.seed("hello world".into());
        f.move_caret(Caret::Home);
        for _ in 0..6 {
            f.move_caret(Caret::Right);
        }
        assert_eq!(f.caret, 6); // caret sits just before "world"
        assert!(f.delete_surrounding(6, 2));
        assert_eq!(f.text, "rld");
        assert_eq!(f.caret, 0);
    }

    #[test]
    fn delete_surrounding_clamps_to_a_char_boundary_rather_than_panicking() {
        // A byte count landing mid-codepoint must not slice the string there.
        let mut f = TextField::new();
        f.seed("café".into()); // caret at 4 chars = byte 5 (é is 2 bytes)
                               // Asking for 1 byte lands inside é. The clamp moves to the next
                               // boundary, the caret itself, so deleting nothing is correct.
        assert!(!f.delete_surrounding(1, 0));
        assert_eq!(f.text, "café");
    }

    #[test]
    fn a_reported_snapshot_does_not_require_a_change_to_reflect_state() {
        // The preedit splice needs the state even when nothing has been typed.
        let mut f = TextField::new();
        f.seed("draft".into());
        assert_eq!((f.text.clone(), f.caret as i32), ("draft".to_string(), 5));
    }
}
