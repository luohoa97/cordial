//! Text entry: the focused box's buffer, Enter, and what the engine pushes back.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use super::keyboard::keys_to_game_while_typing;
use super::trace::{emit_key_trace, redacted, trace_keys, trace_text};
use super::{report_unregistered, PASS_TEXT, RETURN_PRESSED, RETURN_PRESSED_CALLS, SYNC_TEXTBOX};

/// Enter on a single-line box, as an editor action.
///
/// On Android the box is an `EditText` and Enter never reaches the engine as a
/// key: the IME's action listener syncs the final text and calls
/// `nativeReturnPressedFromOnScreenKeyboard(handle)`, and the engine decides
/// from there whether the box lets go of focus (it calls `hideKeyboard`) and
/// whether its text clears or stays (`onLuaTextBoxChangedCallback`). This is
/// that call and nothing more -- Cordial neither blurs the box nor clears the
/// editor itself, because a chat box that sends and empties, a search box that
/// submits and stays and a box that simply finishes are the engine's three
/// answers to one keypress, and guessing between them here is how Enter came to
/// leave a newline in a sent message.
///
/// The caller has already synced the text, which is what the Java side does
/// first. `returnKeyType` and `manualFocusRelease` are read only to be traced.
/// mocktail (Apache-2.0, `src/runtime/roblox_text_editor.cc`, `FinishLocked`)
/// goes further after this call, and says it matches `RbxKeyboard`'s editor
/// action listener: unless `manualFocusRelease` is set it also drives
/// `nativePassText(handle, text, finished = true)` and closes its editor
/// itself. INFERRED, and deliberately not done here: nothing in this project
/// shows the Java side ending the session itself rather than the engine's
/// `hideKeyboard` doing it, and driving `nativePassText` on a key was the thing
/// retracted on 2026-08-24 as buying nothing. If a signed-in single-line box
/// stays focused after Enter, that missing call, gated on
/// `manual_focus_release`, is the first thing to try.
///
/// A synthetic box (devctl's `fakefocus`) is counted and traced but not sent:
/// its handle was never issued by the engine.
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
    // **Then the final text, as the soft keyboard's action listener sends it.**
    //
    // `nativeReturnPressedFromOnScreenKeyboard` alone only says Enter was hit.
    // A game's own TextBox (a chat box, a phone's message field) is submitted
    // when it loses focus with Enter as the reason, and that is the engine's
    // answer to the final `nativePassText(.., finished = true)`, which the
    // Android listener sends right after the return call unless the box asked
    // to release its own focus. Without it Enter synced the text and told the
    // engine and then nothing happened: reported against a game's phone chat as
    // "pressing Enter no longer sends" after 3e21de0 replaced the raw Return
    // key. The sign-in fields declare `manualFocusRelease=1` and never needed
    // it, which is why the signed-out check of that commit passed.
    //
    // mocktail (Apache-2.0, `src/runtime/roblox_text_editor.cc`, `FinishLocked`)
    // does exactly this sequence and is the reference for the order. `INFERRED`
    // for a real chat box: no signed-in run has held it.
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

/// `manualFocusRelease` of the focused box, if there is one.
fn spec_release_flag() -> Option<i32> {
    cordial_linker_sys::game_activity::focused_textbox_info().map(|i| i.manual_focus_release)
}

/// `CORDIAL_RETURN_PASSTEXT=0` turns the final-text call off, as the control.
fn return_passtext_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("CORDIAL_RETURN_PASSTEXT").map_or(true, |v| v != "0"))
}

/// Whether Enter on a single-line box also sends the final text. The Android
/// listener does unless the box releases its own focus; a box whose spec could
/// not be read is treated as not releasing, which is the common case. Pure, so
/// the cases are tested.
fn finish_text_after_return(manual_focus_release: Option<i32>, enabled: bool) -> bool {
    enabled && manual_focus_release.unwrap_or(0) == 0
}

/// Whether this evdev code is an Enter key: the main one and the keypad's.
fn evdev_is_enter(code: i32) -> bool {
    matches!(code, 28 | 96)
}

/// Whether an Enter belongs to the editor over the focused box rather than to
/// the engine. Pure, so the cases are tested rather than argued.
///
/// On Android the `EditText` consumes the key and nothing downstream hears it.
/// A multi-line box gets its newline from the editor (GTK inserts it and the
/// text is synced); a single-line box gets [`return_pressed`], which needs the
/// native to exist -- without it the raw key is the only way Enter can reach
/// the engine, so it is left alone.
fn enter_belongs_to_editor(evdev: i32, box_focused: bool, multiline: bool, can_return: bool) -> bool {
    evdev_is_enter(evdev) && box_focused && (multiline || can_return)
}

/// Enter keys whose press was withheld from the engine, so the release is too.
/// The mirror of `keyboard::FORWARDED_PRESSES`, for the same stuck-key reason: a press
/// withheld while a box had focus must not leave a release the engine never
/// had a press for, and a press forwarded before focus must still be released.
static WITHHELD_ENTERS: Mutex<Vec<i32>> = Mutex::new(Vec::new());

/// Decide, for one Enter transition arriving at the Wayland keyboard, whether
/// the editor consumes it; `true` means it must not reach the engine by any
/// path. Only the Wayland path asks: on X11 the editor is its own GTK window
/// (ADR-062), which takes Enter itself and calls `return_pressed`.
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
    // The per-keystroke sync first: this is the call that actually fills the
    // field. `nativePassText` is driven alongside it for the same reason both
    // mouse paths are — the interface declares both and the cost of driving
    // one that turns out to be a no-op is nothing.
    let sync = SYNC_TEXTBOX.load(std::sync::atomic::Ordering::Relaxed);
    if !sync.is_null() {
        // SAFETY: `sync` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        if let Err(e) = unsafe { cordial_linker_sys::game_activity::sync_textbox(sync, text, cursor) } {
            if trace_text() {
                tracing::trace!(target: "input::text", "syncTextbox failed: {e}");
            }
        }
    }
    // `nativePassText` is deliberately NOT driven per keystroke.
    //
    // The two calls are not alternatives. `syncTextboxTextAndCursorPosition2`
    // takes no box handle and updates whichever box has focus — that is the
    // per-keystroke update. `nativePassText` takes the handle `showKeyboard`
    // issued and is the *finish* call: on Android it is the soft keyboard
    // delivering its final text and dismissing itself.
    //
    // **RETRACTED, 2026-08-24: driving both no longer blurs the box.** Nine
    // runs across two sessions -- six by an agent on the sign-in field, three
    // here with `CORDIAL_PASS_TEXT_ON_KEY=1` -- typed six and eight characters
    // with every keystroke driving `nativePassText` as well, and produced zero
    // early blurs. `textbox blurred` fired only at teardown. Whatever the
    // original trace caught, it does not reproduce on this build.
    //
    // The default stays off anyway, because the run that disproved the blur
    // also showed it buys nothing: with `nativePassText` on all eight
    // keystrokes the focused field still rendered **empty**, and only Cordial's
    // own editor overlay showed the text. Feeding the engine exactly what an
    // Android IME feeds does not make it draw a focused TextBox, which is
    // `docs/analysis/log-text-entry.md` §1 confirmed rather than escaped. A default flipped for a
    // reason that turned out to be wrong, with no measured benefit, is a change
    // nobody could attribute later.
    //
    // The original account, kept because the shape of it is what the flag is
    // for -- the character landed and the box immediately lost focus:
    //
    //     textbox focused ... current=0 bytes
    //     key down "g" focus=Some(140515299098752)
    //     text -> "g" caret=1
    //     textbox blurred
    //     ... textbox focused ... current=1 bytes   <- the "g" was accepted
    //
    // So the field really was receiving the text; every keystroke also ended
    // the editing session, which is why it needed re-clicking per character and
    // why no caret ever persisted.
    //
    // `CORDIAL_PASS_TEXT_ON_KEY=1` restores the old behaviour for anyone
    // testing this claim rather than taking it on trust.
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

/// The editing state Cordial keeps on behalf of the engine.
///
/// Android delegates text editing to the IME, and with a hardware keyboard the
/// IME is still in the loop — it receives the key events and commits finished
/// text through the InputConnection. Cordial is that IME here, so it owns the
/// caret as well as the contents. Sending the whole string with the caret
/// pinned to the end is what made typing feel broken: every keystroke dragged
/// the caret back, so arrows and clicking into the middle of a field could not
/// work by construction.
///
/// The caret is counted in `char`s, not bytes, because that is what the engine
/// is told and what a person means by "third character".
///
/// This state is display-server independent by construction: it is driven by
/// committed text and caret movements (`Edit`), which is exactly the vocabulary
/// `zwp_text_input_v3` hands over on Wayland and `XLookupString` approximates
/// on X11. Neither backend needs its own copy.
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

    /// As [`Self::seed`], but with the caret placed explicitly rather than at
    /// the end — for seeding from `InputConnection.setState`, which reports a
    /// real selection, unlike `showKeyboard`'s byte array which carries no
    /// caret at all. Clamped into range: a stale or out-of-sync `selectionEnd`
    /// from the engine must not panic the char-boundary arithmetic elsewhere
    /// in this struct.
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

    /// `zwp_text_input_v3.delete_surrounding_text`: remove `before` bytes
    /// immediately before the caret and `after` bytes immediately after it.
    ///
    /// The protocol counts in bytes, not characters — deliberately so an IME
    /// never has to know the client's internal representation — but this
    /// buffer is a `String`, so a byte count that does not land on a UTF-8
    /// character boundary would panic on `remove`/slicing rather than
    /// misbehave quietly. Both cuts are clamped to the nearest valid boundary
    /// at or before the requested byte offset, which only ever deletes less
    /// than asked, never more and never a partial codepoint.
    fn delete_surrounding(&mut self, before: usize, after: usize) -> bool {
        let caret_byte = self.byte_offset();

        let start = if before == 0 {
            caret_byte
        } else {
            let want = caret_byte.saturating_sub(before);
            // Walk forward from `want` to the next real boundary rather than
            // backward from `caret_byte`, so a `want` that already landed
            // exactly on a boundary is left alone rather than over-deleting
            // one extra character.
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

/// The focus generation `TEXT_BUFFER` was last seeded for. `showKeyboard`
/// bumps the engine-side counter on every focus change; when this falls behind
/// it, the buffer belongs to a box that no longer has focus and is reseeded
/// from whatever the engine says the newly focused box contains.
///
/// Without this, moving from the username field to the password field carries
/// the username into it, and the first keystroke in a pre-filled field appends
/// rather than continues.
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

/// Reseed the buffer when focus has moved since it was last filled, shared by
/// [`edit_text_buffer`] and [`text_buffer_snapshot`] so the two cannot drift
/// into different reseed conditions.
///
/// The *trigger* is still `textbox_generation()` — `showKeyboard`'s
/// focus-change counter, proven in practice (see `docs/analysis/log-text-entry.md` §1's account
/// of the bouncing-focus bug this generation check exists to survive). What
/// changed is the *content* reseeded: `InputConnection.setState` is the
/// engine's own outbound report of what a field contains, and — once at least
/// one has actually arrived — is preferred over `showKeyboard`'s byte array,
/// which is a one-shot snapshot taken only at the moment focus changed and
/// carries no caret at all (`seed_with_caret` uses `setState`'s
/// `selectionEnd`; `showKeyboard`'s path still defaults to the end of the
/// text, via `seed`, as it always has).
///
/// Deliberately *not* done: reseeding on every `ime_state_generation()`
/// change, i.e. treating each `setState` as a live overwrite regardless of
/// focus. `setState` is also how the engine would echo back a state Cordial
/// itself just pushed via `pass_text`/`sync_textbox`, and reseeding on that
/// echo — mid-keystroke, not at a focus boundary — is exactly the shape of
/// feedback loop that produced the focus-bounce bug `keyboard_report_enabled`
/// documents. Restricting the new source to the existing, already-safe reseed
/// boundary avoids reopening that without the interactive test needed to
/// confirm a live-overwrite version does not regress it.
fn reseed_if_needed(buf: &mut TextField) {
    let generation = cordial_linker_sys::game_activity::textbox_generation();
    let mut seen = TEXT_GENERATION.lock().unwrap_or_else(|e| e.into_inner());
    if *seen != Some(generation) {
        if trace_text() {
            // **Lengths only, never the text.** This runs on every focus and
            // one of the boxes it runs for is a password field.
            //
            // Worth keeping rather than deleting after the investigation it was
            // added for: `ime_gen` has been 0 on every run measured so far,
            // meaning `InputConnection.setState` never fires and the
            // `ime_state_*` branch below has never once been taken. If that
            // ever changes, this line is how anyone finds out. `showkb_len` is
            // the branch that does the work, and it is correct -- a box
            // refocused with content in it reports that content's length.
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
            // No `setState` has landed yet this session — nothing has told
            // Cordial anything through the new path, and treating that as
            // "the field is empty" would wrongly blank a pre-filled box that
            // `showKeyboard`'s snapshot still has correctly.
            buf.seed(cordial_linker_sys::game_activity::textbox_text());
        }
        *seen = Some(generation);
        TEXT_REVISION.fetch_add(1, Ordering::Relaxed);
    }
}

/// Apply one edit to the focused field.
///
/// Returns the contents and caret to send, or `None` when nothing changed —
/// resending identical state on every arrow key at the end of a field makes the
/// engine redraw for no reason.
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

/// What a bulk edit does with a control character on the way in: newlines
/// survive -- a multi-line box such as CM2's Assembler needs them, and this
/// path exists for payloads a harness writes, not for a single-line search
/// bar -- CRLF is normalised to LF first so a Windows-authored file does not
/// double every line, and any other control character becomes a space rather
/// than silently vanishing the whole insert the way [`Edit::Insert`]'s
/// all-or-nothing refusal would. Shared by [`compose_replacement`] below and,
/// for the Wayland `gtk::Text` widget which does not go through `Edit` at
/// all, by `clipboard::paste_text` and `clipboard::set_text` directly -- so a
/// payload is flattened identically whichever backend ends up holding the
/// field.
pub fn flatten_for_field(text: &str) -> String {
    text.replace("\r\n", "\n").chars().map(|c| if c.is_control() && c != '\n' { ' ' } else { c }).collect()
}

/// `paste`/`settext`'s shared arithmetic: flatten, reject a payload over
/// `max_bytes`, then either clear the field first (`settext`) or leave it
/// alone (`paste`, which inserts at the caret like a real Ctrl+V). Pure and
/// independent of `TEXT_BUFFER` and the engine, so it can be driven against a
/// throwaway [`TextField`] in a test instead of a running client -- see
/// `mod tests` below.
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

/// [`compose_replacement`] behind the one guard that cannot be tested through
/// it alone: nothing to edit when no box has focus. `focused` is a parameter
/// rather than a call to `game_activity::focused_textbox()` so a test can
/// supply `None` directly instead of needing an engine to answer it; the live
/// caller, [`devctl_replace_text`], passes the real answer straight through.
fn replace_if_focused(
    focused: Option<i64>,
    field: &mut TextField,
    text: &str,
    replace_all: bool,
    max_bytes: usize,
) -> Result<usize, String> {
    if focused.is_none() {
        return Ok(0);
    }
    compose_replacement(field, text, replace_all, max_bytes)?;
    Ok(field.len_chars())
}

/// The devctl `paste`/`settext` buffer path: X11 with `CORDIAL_X11_EDITOR=off`
/// (ADR-062), and Wayland's own fallback if this is ever reached before a
/// window exists. **Not what runs while a `gtk::Text` owns the field** -- see
/// `clipboard::paste_text`/`clipboard::set_text`, which write the widget
/// directly on Wayland so it, this mirror and the engine cannot disagree
/// afterward; this function exists for the backend that has no widget to be
/// the authority in the first place.
///
/// `Ok(None)` means no box has focus. Otherwise the handle text was sent to,
/// the field's new contents and its caret are returned for the caller to
/// forward to the engine — this function does not touch the engine itself,
/// so it stays as pure as `replace_if_focused` allows.
pub fn devctl_replace_text(
    text: &str,
    replace_all: bool,
    max_bytes: usize,
) -> Result<Option<(i64, String, i32)>, String> {
    let focused = cordial_linker_sys::game_activity::focused_textbox();
    let mut buf = TEXT_BUFFER.lock().unwrap_or_else(|e| e.into_inner());
    reseed_if_needed(&mut buf);
    let n = replace_if_focused(focused, &mut buf, text, replace_all, max_bytes)?;
    if n == 0 {
        return Ok(None);
    }
    TEXT_REVISION.fetch_add(1, Ordering::Relaxed);
    Ok(Some((
        focused.expect("replace_if_focused only returns non-zero when focused is Some"),
        buf.text.clone(),
        buf.caret as i32,
    )))
}

/// Cheap invalidation key for consumers which only need a fresh snapshot
/// after the text buffer actually changes.
pub fn text_buffer_revision() -> u64 {
    TEXT_REVISION.load(Ordering::Relaxed)
}

/// The focused field's contents and caret, reseeding first exactly as
/// [`edit_text_buffer`] does, but without requiring an edit to apply.
///
/// The Wayland IME bridge needs this to splice a not-yet-committed preedit
/// string into the caret position for display — that is not an edit to the
/// committed buffer (see `wayland.rs`'s module doc on why preedit is tracked
/// separately), so it cannot go through `edit_text_buffer`, which only ever
/// reports state when something actually changed.
pub fn text_buffer_snapshot() -> (String, i32) {
    let mut buf = TEXT_BUFFER.lock().unwrap_or_else(|e| e.into_inner());
    reseed_if_needed(&mut buf);
    (buf.text.clone(), buf.caret as i32)
}

/// The same reading, taken without touching anything.
///
/// [`text_buffer_snapshot`] reseeds from the engine before it answers, which is
/// right for a caller about to render the field and wrong for one that only
/// wants to know what is in it. The development control surface is the second
/// kind: a query that mutates the buffer it is reporting on is an instrument
/// that changes what it measures, and this project has lost enough time to
/// those already.
pub fn text_buffer_peek() -> (String, i32) {
    let buf = TEXT_BUFFER.lock().unwrap_or_else(|e| e.into_inner());
    (buf.text.clone(), buf.caret as i32)
}

/// Take the editor widget's text as the truth, wholesale.
///
/// **This is the buffer stopping being an editor and becoming a mirror.** The
/// comment on `CORDIAL_NO_TEXT_BUFFER` in `wayland.rs` calls Cordial keeping a
/// shadow copy of a field Roblox owns "a design error, not a feature", and
/// lists what it cost: an empty group clearing the box, characters landing at
/// the end regardless of the caret, and the caret being this side's guess
/// rather than anybody's fact. A real `gtk::Text` now owns the text and does
/// its own editing, so none of those are this buffer's to get wrong any more.
///
/// It is kept rather than deleted because three things still read it --
/// `text_buffer_snapshot` for the overlay, `splice_preedit` for IME display,
/// and `reseed_if_needed` for the engine's own value at a focus boundary -- and
/// because X11 with `CORDIAL_X11_EDITOR=off` (ADR-062) still edits it the old
/// way.
///
/// The generation is stamped as current so [`reseed_if_needed`] does not
/// immediately overwrite what the user just typed with what the engine last
/// said the box contained.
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

/// How long a text Cordial sent is still expected to come back as an echo.
///
/// The engine reflects what it was told through `onLuaTextBoxChangedCallback`,
/// and does so asynchronously, so by the time "o" comes back the user may have
/// typed "ok". Applying that echo would put the box back a keystroke. The
/// window is short on purpose: an entry that is never consumed (the engine does
/// not have to echo) would otherwise swallow a later, genuine engine push of
/// the same text -- a chat box emptied by sending is exactly an empty string
/// the user may have sent a moment earlier by backspacing to nothing.
const ECHO_WINDOW: std::time::Duration = std::time::Duration::from_millis(1000);
/// More than a person types between two pump ticks, fewer than a paste storm.
const ECHO_CAPACITY: usize = 8;

/// Texts Cordial recently sent to the engine, for recognising the engine
/// reflecting them back.
///
/// The idea is mocktail's (`RobloxTextEditor::ConsumePendingNativeEchoLocked`,
/// Apache-2.0): a bounded list, one entry used up per echo. Not its code, and
/// the expiry is Cordial's own addition for the reason on [`ECHO_WINDOW`].
///
/// Pure in time -- `now` is a parameter -- so the cases that matter (a stale
/// echo, an expired entry, a genuine push equal to an old send) are testable
/// without sleeping.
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
    /// uses up that entry *and every older one*: replies come back in order, so
    /// if the newer echo has arrived the older was coalesced away and will not
    /// come, and leaving it would make it eat a genuine push later.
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

/// Where the caret goes when the engine rewrites a box under it.
///
/// The user's position is kept only when it can still mean the same thing: the
/// new text is the old text with more on the end, and the caret was not at the
/// end. A caret that was at the end follows the text, as it would in a field
/// something is appending to; anything else is a different string, and "after
/// the last character" is the one position that is never out of range. Counts
/// are characters, not bytes.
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
/// from the pump. Returns whether the buffer changed, in which case its
/// revision has moved and the next overlay sync seeds the widget from it --
/// under `host_window.rs`'s seeding guard, so the widget's own change signal
/// does not echo the engine's text back at it as a keystroke.
///
/// **The engine's text wins over what is in the box, and that is the point.**
/// The case this exists for is a chat box: Enter makes the engine send the
/// message and empty its own TextBox, and until this ran the editor went on
/// showing the sent text. Two things stop it winning when it should not: a text
/// equal to one Cordial just sent is the engine reflecting it (see
/// [`EchoGuard`]), and a push tagged with a previous box's focus generation was
/// meant for a box that is gone.
///
/// Deliberately does not call `text_input` to refresh AGDK's own copy: that is
/// an inbound event the engine acts on, and sending one in response to the
/// engine's own push is the kind of loop `keyboard_report_enabled` documents.
/// The next keystroke carries the full text and brings AGDK's copy level.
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

    /// The chat-box case: the user backspaced to nothing a moment ago, so ""
    /// is in the guard, and the engine clearing the box after Enter is the same
    /// string. Genuine only once the entry has expired -- the window is the
    /// whole mitigation, so it is pinned.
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
    // All five against `replace_if_focused` directly, with a throwaway
    // `TextField` and no engine, no widget and no socket -- see its own doc
    // comment for why `focused` is a parameter rather than a live FFI call.

    #[test]
    fn devctl_replace_with_no_focus_does_nothing() {
        let mut f = TextField::new();
        f.seed("hello".into());
        let n = replace_if_focused(None, &mut f, "ignored", true, 1 << 20).unwrap();
        assert_eq!(n, 0);
        assert_eq!(f.text, "hello", "no box focused must leave the field untouched");
    }

    #[test]
    fn devctl_settext_clears_before_inserting() {
        // Unlike `paste`, `settext` throws away what was there whatever the
        // caret's position was -- it is a replace, not an edit at a point.
        let mut f = TextField::new();
        f.seed("old content".into());
        f.move_caret(Caret::Home);
        let n = replace_if_focused(Some(1), &mut f, "new", true, 1 << 20).unwrap();
        assert_eq!(f.text, "new");
        assert_eq!(f.caret, 3);
        assert_eq!(n, 3);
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
        let n = replace_if_focused(Some(1), &mut f, "XY", false, 1 << 20).unwrap();
        assert_eq!(f.text, "heXYllo");
        assert_eq!(f.caret, 4);
        assert_eq!(n, 7);
    }

    #[test]
    fn devctl_replace_rejects_a_payload_over_the_limit() {
        let mut f = TextField::new();
        let err = replace_if_focused(Some(1), &mut f, "toolong", false, 3).unwrap_err();
        assert!(err.contains("7 bytes"), "error should name the size it saw: {err}");
        assert_eq!(f.text, "", "a rejected payload must not touch the field");
    }

    #[test]
    fn devctl_replace_flattens_control_characters_but_keeps_newlines() {
        // Unlike `paste_into_engine`'s single-line host-clipboard path, a
        // newline survives here -- payloads through this path are written by
        // a harness, not typed into a search bar, and a multi-line box such
        // as CM2's Assembler needs them. A tab is not text a field can
        // represent and becomes a space rather than vanishing the whole
        // insert. See `flatten_for_field`.
        let mut f = TextField::new();
        let n = replace_if_focused(Some(1), &mut f, "a\nb\tc\r\nd", false, 1 << 20).unwrap();
        assert_eq!(f.text, "a\nb c\nd", "CRLF should collapse to one LF, not two lines");
        assert_eq!(n, 7);
    }

    #[test]
    fn a_caret_edits_where_it_is_not_at_the_end() {
        // Every keystroke used to send the whole string with the caret pinned to
        // the end, which meant arrows and clicking into the middle of a field
        // could not work however the engine behaved. This is the regression that
        // made typing feel broken rather than absent.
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
        // A byte count that lands mid-codepoint must not slice the string
        // there — this is the case the doc comment on `delete_surrounding`
        // calls out explicitly, so it gets its own test rather than trusting
        // the boundary-walk to be exercised incidentally.
        let mut f = TextField::new();
        f.seed("café".into()); // caret at 4 chars = byte 5 (é is 2 bytes)
                               // Asking for 1 byte lands between é's two bytes, mid-codepoint. The
                               // buffer clamps down to the nearest boundary at or after that point
                               // — which is the caret itself here — rather than either panicking or
                               // deleting more than the 1 byte actually requested. Nothing to
                               // delete is therefore the correct, safe answer, not a bug.
        assert!(!f.delete_surrounding(1, 0));
        assert_eq!(f.text, "café");
    }

    #[test]
    fn a_reported_snapshot_does_not_require_a_change_to_reflect_state() {
        // `text_buffer_snapshot` exists precisely because `edit_text_buffer`
        // only reports when something changed; the preedit splice needs the
        // current state unconditionally, including when nothing has been
        // typed into this field yet.
        let mut f = TextField::new();
        f.seed("draft".into());
        assert_eq!((f.text.clone(), f.caret as i32), ("draft".to_string(), 5));
    }
}
