//! Keysyms, key events and the keyboard the engine is told about.

use crate::ffi_util::HostLibrary;
use std::ffi::c_ulong;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use super::trace::{emit_key_trace, no_agdk_key, no_pass_key, trace_keys, trace_text};
use super::{
    report_unregistered, KEYBOARD_REPORTED, META_ALT_ON, META_CTRL_ON, META_SHIFT_ON, PASS_KEY_EVENT,
    UPDATE_KEYBOARD_SIZE,
};

/// A subset of keysyms mapped to `android.view.KeyEvent.KEYCODE_*`, enough for
/// text fields and UI navigation. Anything else is dropped, not guessed.
///
/// The values are `keysymdef.h` numbering, which `xkbcommon` shares, so one table
/// serves both backends.
pub fn keysym_to_android(keysym: c_ulong) -> Option<i32> {
    let k = keysym as u32;
    Some(match k {
        0x30..=0x39 => 7 + (k - 0x30) as i32,  // 0..9 -> AKEYCODE_0..9
        0x61..=0x7a => 29 + (k - 0x61) as i32, // a..z -> AKEYCODE_A..Z
        0x41..=0x5a => 29 + (k - 0x41) as i32, // A..Z (shifted) -> the same keycodes
        // F1..F12: `XK_F1` (0xffbe) and `AKEYCODE_F1` (131) are both contiguous.
        0xffbe..=0xffc9 => 131 + (k - 0xffbe) as i32,
        0x0020 => 62,          // space
        0xff0d | 0xff8d => 66, // Return, KP_Enter
        0xff08 => 67,          // BackSpace
        0xff09 => 61,          // Tab
        0xff1b => 111,         // Escape
        0xff51 => 21,          // Left
        0xff52 => 19,          // Up
        0xff53 => 22,          // Right
        0xff54 => 20,          // Down
        0xffe1 => 59,          // Shift_L
        0xffe2 => 60,          // Shift_R
        0xffe3 => 113,         // Control_L
        0xffe4 => 114,         // Control_R
        0xffe9 => 57,          // Alt_L
        0xffea => 58,          // Alt_R
        0xffe5 => 115,         // Caps_Lock
        0xffff => 112,         // Delete (forward delete)
        0xff50 => 122,         // Home
        0xff57 => 123,         // End
        0xff55 => 92,          // Page_Up
        0xff56 => 93,          // Page_Down
        0xff63 => 124,         // Insert
        0x002c => 55,          // comma
        0x002e => 56,          // period
        0x002f => 76,          // slash
        0x003b => 74,          // semicolon
        0x0027 => 75,          // apostrophe
        0x0060 => 68,          // grave
        0x002d => 69,          // minus
        0x003d => 70,          // equal
        0x005b => 71,          // bracketleft
        0x005d => 72,          // bracketright
        0x005c => 73,          // backslash
        _ => return None,
    })
}

/// The character an X keysym names, for the text `XLookupString` cannot give: it
/// only produces Latin-1, so a Cyrillic layout would type nothing.
///
/// Unicode and Latin-1 keysyms are arithmetic; the rest ask libxkbcommon, which
/// shares the numbering and covers every layout, so keep no per-script table
/// here. It is `dlopen`ed to avoid a build-time dependency.
pub fn keysym_to_char(keysym: c_ulong) -> Option<char> {
    let k = keysym as u32;
    if (0x01000100..=0x0110ffff).contains(&k) {
        return char::from_u32(k - 0x01000000);
    }
    if (0x0020..=0x007e).contains(&k) || (0x00a0..=0x00ff).contains(&k) {
        return char::from_u32(k);
    }
    static FN: std::sync::OnceLock<Option<unsafe extern "C" fn(u32) -> u32>> = std::sync::OnceLock::new();
    let f = FN.get_or_init(|| {
        // SAFETY: libxkbcommon, and `uint32_t xkb_keysym_to_utf32(xkb_keysym_t)`.
        unsafe { HostLibrary::open(c"libxkbcommon.so.0").and_then(|lib| lib.function(c"xkb_keysym_to_utf32")).ok() }
    });
    if let Some(to_utf32) = f {
        let cp = unsafe { to_utf32(k) };
        if cp != 0 {
            return char::from_u32(cp);
        }
    }
    None
}

/// Deliver one AGDK key event, the `KeyEvent` synthesis both backends drive.
// The arguments are the fields of an Android `KeyEvent`.
#[allow(clippy::too_many_arguments)]
pub fn deliver_key(
    handle: i64,
    down: bool,
    key_code: i32,
    scan_code: i32,
    meta_state: i32,
    repeat_count: i32,
    unicode_char: i32,
    event_time_ms: i64,
    down_time_ms: i64,
) {
    if no_agdk_key() {
        return;
    }
    let r = cordial_linker_sys::game_activity::key(
        handle,
        down,
        key_code,
        scan_code,
        meta_state,
        repeat_count,
        unicode_char,
        event_time_ms,
        down_time_ms,
    );
    if trace_keys() {
        let result = match &r {
            Ok(Some(_)) => "ok".to_string(),
            Ok(None) => "unregistered".to_string(),
            Err(e) => format!("err:{e}"),
        };
        emit_key_trace("agdk", down, None, Some(key_code), meta_state, &result);
    }
    match r {
        Ok(Some(consumed)) => {
            super::trace(format_args!("onKey{}Native(code={key_code}) -> {consumed}", if down { "Down" } else { "Up" }))
        }
        Ok(None) => report_unregistered(if down { "onKeyDownNative" } else { "onKeyUpNative" }),
        Err(e) => {
            super::trace(format_args!("onKey{}Native(code={key_code}) failed: {e}", if down { "Down" } else { "Up" }))
        }
    }
}

/// Tell the engine whether an editor is up, when that has changed, closing the
/// handshake `showKeyboard` opens.
///
/// Runs from the input pump, not from inside `showKeyboard`: Android replies from
/// the UI thread later, and calling back into the engine from its own call is a
/// re-entry.
pub fn report_keyboard_state(current_geometry: (i32, i32)) {
    // Suppressed unless `CORDIAL_KEYBOARD_REPORT=1`; see `keyboard_report_enabled`.
    if !keyboard_report_enabled() {
        return;
    }
    let f = UPDATE_KEYBOARD_SIZE.load(std::sync::atomic::Ordering::Relaxed);
    if f.is_null() {
        return;
    }
    let generation = cordial_linker_sys::game_activity::textbox_generation();
    {
        let mut seen = KEYBOARD_REPORTED.lock().unwrap_or_else(|e| e.into_inner());
        if *seen == Some(generation) {
            return;
        }
        *seen = Some(generation);
    }
    // `(visible, x, y, width, height)`. The real-Android capture shows the hidden
    // baseline as not visible, pinned to the bottom edge, full width, zero
    // height, and a desktop has no soft keyboard, so report that even with a box
    // focused. `visible=true` with zero height bounced focus continuously, and an
    // all-zero rectangle is a value never seen sent. `INFERRED` that the Java
    // callback in the capture maps 1:1 to this call
    // (`docs/analysis/log-text-entry.md`).
    let (w, h) = current_geometry;
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    let r = unsafe { cordial_linker_sys::game_activity::update_keyboard_size(f, false, 0, h, w, 0) };
    if trace_text() {
        tracing::trace!(target: "input::text", "updateKeyboardSize(visible=false, x=0, y={h}, w={w}, h=0) -> {r:?}");
    }
}

/// Whether this evdev code is a key a focused text field would consume: the
/// number row, the three letter rows with their punctuation, and space. Not
/// Escape, Tab, Enter, function keys, arrows or modifiers, which a game
/// legitimately hears while a box is open.
fn evdev_is_text_key(code: i32) -> bool {
    matches!(code, 2..=13 | 16..=27 | 30..=41 | 44..=53 | 57)
}

/// Send the game keystrokes a focused text box has already eaten. Off by default
/// because it is a bug (see `pass_key_event`); kept as the control.
pub(super) fn keys_to_game_while_typing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_KEYS_TO_GAME_WHILE_TYPING").is_some())
}

/// `NativeGLInterface.nativePassKeyEvent(Z down, I code, I modifiers, Z isRepeat)`,
/// the key path the engine actually reads.
///
/// **`code` is a Linux evdev code, not an Android keycode.** Given keycodes, only
/// `D` works (`AKEYCODE_D` and `KEY_D` are both 32) and Alt makes the character
/// jump (`AKEYCODE_ALT_LEFT` is `KEY_SPACE`). Why: ADR-028.
pub fn pass_key_event(down: bool, evdev_code: i32, modifiers: i32) {
    if no_pass_key() {
        return;
    }
    // **A focused text box eats its own keys, or typing "w" into chat also walks
    // the character and "/" reopens chat.** Android's `EditText` does this for
    // the engine; here Cordial must. Only character keys are withheld.
    //
    // `KEYS_HELD` is still updated below before returning, or a key held when a
    // box took focus would never be recorded as released.
    let would_suppress = !keys_to_game_while_typing()
        && evdev_is_text_key(evdev_code)
        && cordial_linker_sys::game_activity::focused_textbox().is_some();

    // **A key whose press reached the engine must have its release reach it
    // too.** Chat's focus arrives asynchronously from another thread and can land
    // between "/" down and up; suppressing only the up leaves the key held in the
    // engine, so the next press is ignored. A key whose down was suppressed is
    // not recorded, so its up stays suppressed and "/" cannot reopen an open chat
    // (Sober #987).
    let release_of_a_forwarded_press = !down && take_forwarded_press(evdev_code);

    if would_suppress && !release_of_a_forwarded_press {
        track_key_held(down, evdev_code);
        if trace_keys() {
            emit_key_trace("native", down, Some(evdev_code), None, modifiers, "suppressed");
        }
        if trace_text() {
            tracing::trace!(target: "input::text",
                "pass_key_event suppressed: code={evdev_code} down={down} \
                 (a text box has focus and would eat this)"
            );
        }
        return;
    }
    if down {
        remember_forwarded_press(evdev_code);
    }
    if trace_text() && release_of_a_forwarded_press && would_suppress {
        tracing::trace!(target: "input::text",
            "pass_key_event code={evdev_code} up: forwarded anyway, \
             its press reached the engine before the box took focus"
        );
    }
    track_key_held(down, evdev_code);
    crate::android::zoom_pacing::key(down, evdev_code);
    let key_code = evdev_code;
    let f = PASS_KEY_EVENT.load(std::sync::atomic::Ordering::Relaxed);
    if f.is_null() {
        if trace_keys() {
            emit_key_trace("native", down, Some(evdev_code), None, modifiers, "unregistered");
        }
        report_unregistered("nativePassKeyEvent");
        return;
    }
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    let r = unsafe { cordial_linker_sys::game_activity::pass_key_event(f, down, key_code, modifiers, false) };
    if trace_keys() {
        let result = match &r {
            Ok(()) => "ok".to_string(),
            Err(e) => format!("err:{e}"),
        };
        emit_key_trace("native", down, Some(evdev_code), None, modifiers, &result);
    }
    super::trace(format_args!(
        "nativePassKeyEvent(down={down}, keyCode={key_code}, modifiers={modifiers:#x}) -> {r:?}"
    ));
    // Printed here, not only in `dispatch_key`, because the control socket calls
    // this function directly.
    if trace_text() {
        tracing::trace!(target: "input::text",
            "pass_key_event down={down} code={key_code} mods={modifiers:#x} \
             focus={:?} gen={}",
            cordial_linker_sys::game_activity::focused_textbox(),
            cordial_linker_sys::game_activity::textbox_generation(),
        );
    }
}

/// Which evdev codes are currently held, for
/// [`idle_keepalive`](super::throttle::idle_keepalive). Tracked here because both
/// backends funnel every key transition through this function.
pub(super) static KEYS_HELD: Mutex<Vec<i32>> = Mutex::new(Vec::new());
pub(super) static KEYS_HELD_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Codes whose press was forwarded to the engine and not yet released. Unlike
/// [`KEYS_HELD`], which also records suppressed keys, this is only what the
/// engine was told, so a release can be paired to its press.
static FORWARDED_PRESSES: Mutex<Vec<i32>> = Mutex::new(Vec::new());

fn remember_forwarded_press(evdev_code: i32) {
    let mut sent = FORWARDED_PRESSES.lock().unwrap_or_else(|e| e.into_inner());
    if !sent.contains(&evdev_code) {
        sent.push(evdev_code);
    }
}

/// Whether this code's press was forwarded. Consumes the record, so a later
/// suppressed press cannot ride on a stale entry and defeat the guard.
fn take_forwarded_press(evdev_code: i32) -> bool {
    let mut sent = FORWARDED_PRESSES.lock().unwrap_or_else(|e| e.into_inner());
    match sent.iter().position(|&c| c == evdev_code) {
        Some(i) => {
            sent.remove(i);
            true
        }
        None => false,
    }
}

fn track_key_held(down: bool, evdev_code: i32) {
    let mut held = KEYS_HELD.lock().unwrap_or_else(|e| e.into_inner());
    if down {
        if !held.contains(&evdev_code) {
            held.push(evdev_code);
        }
    } else {
        held.retain(|&c| c != evdev_code);
    }
    KEYS_HELD_COUNT.store(held.len(), Ordering::Release);
}

/// Whether to acknowledge the keyboard to the engine at all. **Off by default**,
/// and turning it on is not a fix for text entry.
///
/// `updateKeyboardSize(visible=true)` bounced focus, which reset the edit buffer
/// between keystrokes:
///
/// ```text
/// textbox focused handle=...
/// updateKeyboardSize(visible=true)
/// textbox blurred
/// ```
///
/// The corrected report does not bounce it, but the engine
/// draws a focused box's text no differently with it
/// (`docs/analysis/log-text-entry.md` §1). `CORDIAL_KEYBOARD_REPORT=1` turns it
/// on.
pub fn keyboard_report_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_KEYBOARD_REPORT").is_some())
}

/// Whether this key press is "paste", shared by both backends.
///
/// Ctrl+Shift+V is deliberately not ("paste without formatting" elsewhere), nor
/// is Alt+V. A keysym rather than an evdev code, because paste is on whichever
/// key the layout calls `v`, and Caps Lock must not turn it off.
pub fn is_paste_shortcut(keysym: c_ulong, meta: i32) -> bool {
    let ctrl_only = meta & META_CTRL_ON != 0 && meta & (META_SHIFT_ON | META_ALT_ON) == 0;
    ctrl_only && (keysym == 'v' as c_ulong || keysym == 'V' as c_ulong)
}

#[cfg(test)]
mod tests {
    use super::super::META_CAPS_LOCK_ON;
    use super::*;

    #[test]
    fn paste_is_ctrl_v_and_not_its_neighbours() {
        assert!(is_paste_shortcut('v' as c_ulong, META_CTRL_ON));
        assert!(is_paste_shortcut('V' as c_ulong, META_CTRL_ON | META_CAPS_LOCK_ON));
        // Ctrl+Shift+V is "paste without formatting" everywhere else, and a
        // terminal's plain paste. Not the same key.
        assert!(!is_paste_shortcut('v' as c_ulong, META_CTRL_ON | META_SHIFT_ON));
        assert!(!is_paste_shortcut('v' as c_ulong, META_ALT_ON | META_CTRL_ON));
        assert!(!is_paste_shortcut('v' as c_ulong, 0));
        assert!(!is_paste_shortcut('c' as c_ulong, META_CTRL_ON));
    }

    // Distinct codes per test on purpose: `FORWARDED_PRESSES` is a process
    // static and these run in parallel in one binary, so sharing a code between
    // two tests would make them flaky in a way that looks like a real bug.

    /// The pairing itself. A release forwards only if its own press did.
    #[test]
    fn a_release_is_paired_to_the_press_that_was_forwarded() {
        let code = 9001;
        assert!(!take_forwarded_press(code), "nothing was pressed yet");
        remember_forwarded_press(code);
        assert!(take_forwarded_press(code), "its press was forwarded");
    }

    /// A surviving record would let a suppressed press's release through on a
    /// stale entry, reopening chat (Sober #987).
    #[test]
    fn one_press_releases_exactly_once() {
        let code = 9002;
        remember_forwarded_press(code);
        assert!(take_forwarded_press(code));
        assert!(!take_forwarded_press(code), "the record must not survive its release");
    }

    /// A key held down does not get two records, or the second release would
    /// also be treated as paired.
    #[test]
    fn repeated_presses_of_a_held_key_record_once() {
        let code = 9003;
        remember_forwarded_press(code);
        remember_forwarded_press(code);
        assert!(take_forwarded_press(code));
        assert!(!take_forwarded_press(code));
    }

    /// Keys are tracked independently, so releasing one does not free another.
    #[test]
    fn one_keys_release_does_not_answer_for_another() {
        let (a, b) = (9004, 9005);
        remember_forwarded_press(a);
        assert!(!take_forwarded_press(b), "b was never pressed");
        assert!(take_forwarded_press(a));
    }

    /// "/" (53) must be covered, being the key the bug is about; Escape and Enter
    /// must not, being how somebody leaves a box.
    #[test]
    fn the_guard_covers_character_keys_and_not_the_ways_out_of_a_box() {
        assert!(evdev_is_text_key(53), "slash");
        assert!(evdev_is_text_key(57), "space");
        assert!(evdev_is_text_key(30), "a");
        assert!(!evdev_is_text_key(1), "escape");
        assert!(!evdev_is_text_key(28), "enter");
        assert!(!evdev_is_text_key(15), "tab");
    }

    #[test]
    fn keysym_to_char_agrees_with_libxkbcommon_everywhere() {
        // Deliberately not a list of scripts, which would pass while an unlisted
        // one stayed broken: whatever the library can name, this function must
        // return.
        unsafe extern "C" {
            fn dlopen(filename: *const std::ffi::c_char, flag: std::ffi::c_int) -> *mut std::ffi::c_void;
            fn dlsym(handle: *mut std::ffi::c_void, symbol: *const std::ffi::c_char) -> *mut std::ffi::c_void;
        }
        let to_utf32: unsafe extern "C" fn(u32) -> u32 = unsafe {
            let lib = dlopen(c"libxkbcommon.so.0".as_ptr(), 2);
            if lib.is_null() {
                // GTK links it into every binary that can start Cordial, so
                // this is a test-environment gap rather than a pass.
                eprintln!("libxkbcommon.so.0 not present; nothing to compare against");
                return;
            }
            let p = dlsym(lib, c"xkb_keysym_to_utf32".as_ptr());
            assert!(!p.is_null());
            std::mem::transmute(p)
        };

        // The legacy keysym block and the Unicode range. This file resolves parts
        // of both arithmetically first, so this also catches that drifting.
        let mut resolved = 0usize;
        for k in (0x0020u32..=0x20ff).chain(0x01000100..=0x0100faff) {
            // Zero means "names no character", not U+0000.
            let theirs = match unsafe { to_utf32(k) } {
                0 => None,
                cp => char::from_u32(cp),
            };
            let ours = super::keysym_to_char(k as std::ffi::c_ulong);
            assert_eq!(ours, theirs, "keysym {k:#x} disagrees with libxkbcommon");
            if theirs.is_some() {
                resolved += 1;
            }
        }
        // Guards against the loop silently comparing nothing at all.
        assert!(resolved > 1000, "only {resolved} keysyms resolved; the comparison did not run");
    }
}
