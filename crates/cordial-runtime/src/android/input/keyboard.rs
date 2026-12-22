//! Keysyms, key events and the keyboard the engine is told about.

use std::ffi::c_ulong;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

use super::trace::{emit_key_trace, no_agdk_key, no_pass_key, trace_keys, trace_text};
use super::{
    report_unregistered, KEYBOARD_REPORTED, META_ALT_ON, META_CTRL_ON, META_SHIFT_ON, PASS_KEY_EVENT,
    UPDATE_KEYBOARD_SIZE,
};

/// A pragmatic subset of keysyms mapped to `android.view.KeyEvent.KEYCODE_*`.
///
/// The values are X11's `keysymdef.h` numbering, but that numbering is not an
/// X11 peculiarity — it is the shared keysym space `xkbcommon` also uses (the
/// "xkb" in the name is literally "X Keyboard extension"), which is what makes
/// this table usable from both backends rather than needing a second one keyed
/// on evdev codes. Covers what a desktop text field and basic UI navigation
/// need — letters, digits, common punctuation, arrows, and the usual control
/// keys. Anything outside this set is dropped rather than guessed at.
pub fn keysym_to_android(keysym: c_ulong) -> Option<i32> {
    let k = keysym as u32;
    Some(match k {
        0x30..=0x39 => 7 + (k - 0x30) as i32,  // 0..9 -> AKEYCODE_0..9
        0x61..=0x7a => 29 + (k - 0x61) as i32, // a..z -> AKEYCODE_A..Z
        0x41..=0x5a => 29 + (k - 0x41) as i32, // A..Z (shifted) -> the same keycodes
        // F1..F12. `XK_F1` is 0xffbe and `AKEYCODE_F1` is 131, both
        // contiguous, so one range covers the row. Absent until now, and their
        // absence dropped the whole function row before it reached the engine
        // -- see `dispatch_key`, where the evdev call used to sit inside the
        // `if let` this returns `None` to.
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

/// The character an X keysym names, for the text `XLookupString` cannot give.
///
/// Xlib's lookup only produces Latin-1, so on a Cyrillic layout it returns no
/// bytes and the letter never reached a TextBox. Two ranges are arithmetic
/// (Unicode keysyms and Latin-1); everything else asks libxkbcommon, which
/// shares X11's keysym numbering -- and therefore covers every layout X11 can
/// name, not a list of scripts maintained here. It is `dlopen`ed rather than
/// linked so this crate takes no build-time dependency; every binary that can
/// start Cordial already links `libxkbcommon.so.0` through GTK, so in practice
/// the lookup is always there.
///
/// **A hand-written Cyrillic table used to sit at the end of `input.rs` as a
/// fallback, and it was wrong twice over.** It was unreachable -- the only host
/// it claimed to serve is one with no libxkbcommon, which is not a host that
/// got as far as running this code -- and it privileged one script, so that
/// same imagined host would still have typed nothing in Greek, Hebrew or
/// Arabic. Locale coverage belongs in the keysym library, not in a map kept
/// up to date by hand.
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
        extern "C" {
            fn dlopen(filename: *const std::ffi::c_char, flag: std::ffi::c_int) -> *mut std::ffi::c_void;
            fn dlsym(handle: *mut std::ffi::c_void, symbol: *const std::ffi::c_char) -> *mut std::ffi::c_void;
        }
        unsafe {
            let lib = dlopen(b"libxkbcommon.so.0\0".as_ptr() as *const std::ffi::c_char, 2);
            if lib.is_null() {
                None
            } else {
                let p = dlsym(lib, b"xkb_keysym_to_utf32\0".as_ptr() as *const std::ffi::c_char);
                if p.is_null() {
                    None
                } else {
                    Some(std::mem::transmute(p))
                }
            }
        }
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

/// Tell the engine whether an editor is up, when that has changed.
///
/// This closes the handshake `showKeyboard` opens. It runs from the input pump
/// rather than from inside `showKeyboard` itself because on Android the reply
/// comes from the UI thread after the IME has actually appeared, not
/// synchronously from within the request — and calling back into the engine
/// from inside its own call is a re-entry this has no reason to risk.
pub fn report_keyboard_state(current_geometry: (i32, i32)) {
    // `CORDIAL_NO_KEYBOARD_REPORT=1` suppresses this entirely, and by default it
    // is suppressed — see `keyboard_report_enabled` for the measurement.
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
    // The dex declares this as `updateKeyboardSize(Z, I, I, I, I)`, and the
    // real-Android capture pins the argument order and the resting value. Its
    // Java-side layout callback logs, twice, at surface bring-up:
    //
    //     rbx.glview.layout: onUpdateKeyboardSize() v:false x:0 y:999 w:2491 h:0
    //
    // So it is (visible, x, y, width, height), and the keyboard-hidden baseline
    // the real client reports is *not* an empty rectangle: it is visible=false
    // with the box still pinned to the bottom edge of the UI space, full width,
    // zero height. Cordial's rectangle was already that shape; only the boolean
    // was wrong. It used to send `visible=true` with a zero height, which claims
    // a soft keyboard is on screen and simultaneously that it covers nothing,
    // and that was measured to bounce focus continuously.
    //
    // A desktop genuinely has no soft keyboard, so the resting baseline is the
    // truthful report here as well as the observed one, and it does not become
    // less true when a box takes focus. Do not "fix" this by zeroing x/y/w
    // as well: an all-zero rectangle is a third value nothing has ever been
    // seen to send. `INFERRED` only in that the capture shows the app's own
    // Java callback rather than the JNI call it feeds; the shape is observed,
    // the 1:1 with the native call is not.
    let (w, h) = current_geometry;
    // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
    let r = unsafe { cordial_linker_sys::game_activity::update_keyboard_size(f, false, 0, h, w, 0) };
    if trace_text() {
        tracing::trace!(target: "input::text", "updateKeyboardSize(visible=false, x=0, y={h}, w={w}, h=0) -> {r:?}");
    }
}

/// `NativeGLInterface.nativePassKeyEvent(Z down, I keyCode, I modifiers, Z isRepeat)`.
///
/// Traced, because it had never once been observed. Every keyboard
/// investigation here has read `onKeyDownNative` lines, and this is the *other*
/// path a keystroke takes — the one the interface actually reads, by the same
/// argument that made `nativePassMouseButton` rather than `onTouchEventNative`
/// the thing that moves the UI. A path with no instrumentation cannot be ruled
/// in or out, and both were being ruled on from the same silence.
///
/// `key_code` is an `android.view.KeyEvent.KEYCODE_*`, produced by
/// [`keysym_to_android`]. It is emphatically *not* an evdev code, and the trace
/// prints it so that a run can say which of the two the engine is being handed
/// rather than a reader having to trust the call chain. The two numbering
/// schemes agree at exactly one letter — evdev `KEY_D` and `AKEYCODE_D` are
/// both 32 — so "only D works" is the signature of a raw evdev code reaching
/// something that wanted an Android one, and one traced keystroke settles it.
/// `NativeInputInterface.nativePassKeyEvent(Z down, I code, I modifiers, Z repeat)`.
///
/// **`code` is a Linux evdev code, not an Android keycode**, and getting that
/// backwards cost days. The symptom was that exactly one key worked — `D` — and
/// that holding Alt made the character *jump*.
///
/// Both fall out of the same arithmetic. `AKEYCODE_D` is 32 and `KEY_D` is 32,
/// so `D` worked by pure collision and hid the problem. `AKEYCODE_ALT_LEFT` is
/// 57 and `KEY_SPACE` is 57, so Alt read as Space, and Space is jump. The rest
/// simply landed on codes with no meaning: `W` went as `AKEYCODE_W` 51, which is
/// `KEY_COMMA`; `A` as 29, which is `KEY_LEFTCTRL`; `S` as 47, which is `KEY_V`.
///
/// Four theories were measured and disproved before this, all of them assuming a
/// number was wrong somewhere in a translation table. The number was fine. It
/// was the *vocabulary* — every one of them took for granted that this native
/// wanted what AGDK's `onKeyDownNative` wants, and it does not. Note the
/// signature has no scan-code slot at all, which is the tell: a native that
/// takes one code and no scan code is taking the platform's own.
///
/// `CORDIAL_KEY_ANDROID_CODES=1` restores the old behaviour as a control.
/// Whether this evdev code is a key a focused text field would consume.
///
/// Letters, digits, space and the punctuation between them -- the keys that
/// produce a character. Deliberately *not* Escape, Tab, Enter, the function
/// keys, the arrows or the modifiers: a game legitimately hears those while a
/// box is open, and Escape in particular is how somebody gets out of one.
///
/// Ranges rather than a table because evdev's layout is contiguous here:
/// 2-13 is the number row, 16-27 and 30-41 and 44-53 are the three letter rows
/// with their neighbouring punctuation, and 57 is space.
fn evdev_is_text_key(code: i32) -> bool {
    matches!(code, 2..=13 | 16..=27 | 30..=41 | 44..=53 | 57)
}

/// Send the game keystrokes that a focused text box has already eaten.
///
/// Off by default, because doing it is a bug -- see `pass_key_event`. Kept as
/// the control, so the old behaviour can be measured against the new one in the
/// same session rather than argued about.
pub(super) fn keys_to_game_while_typing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_KEYS_TO_GAME_WHILE_TYPING").is_some())
}

pub fn pass_key_event(down: bool, evdev_code: i32, modifiers: i32) {
    if no_pass_key() {
        return;
    }
    // **A focused text box eats its own keys, and the game must not hear them
    // too.**
    //
    // Every path funnels through here, so this is the one place it can be said.
    // Without it, typing "w" into a chat box also walks the character and "/"
    // reopens chat over what you were writing -- reported against Sober, which
    // has the same shape: its #987 describes pressing "/" and the previous
    // message sending again.
    //
    // Android does this for us and that is why the engine never asked: an
    // `EditText` with focus consumes the key, the IME commits it, and the
    // activity's own key handler never sees it. Cordial is the platform here,
    // so the suppression is Cordial's job.
    //
    // Only character keys. Escape, Tab, Enter, the arrows, the function keys
    // and the modifiers still go through -- a game hears those while a box is
    // open, and Escape is how somebody leaves one.
    //
    // `KEYS_HELD` is still updated below, before this returns, or a key held
    // when a box took focus would never be recorded as released.
    let would_suppress = !keys_to_game_while_typing()
        && evdev_is_text_key(evdev_code)
        && cordial_linker_sys::game_activity::focused_textbox().is_some();

    // **A key whose press reached the engine must have its release reach it
    // too, whatever happened to the focus in between.**
    //
    // This is why "/" took two presses to open chat. Pressing "/" with nothing
    // focused is what *causes* chat's TextBox to focus, and that focus arrives
    // asynchronously, from `showKeyboard` on another thread. When it lands
    // between the key's own down and up -- which it does, on a timing that
    // varies run to run -- the test above answers "no box" for the down and
    // "box" for the up. The press went to the engine and the release did not,
    // so as far as the engine is concerned "/" is still held, and the next
    // press is a repeat of a key already down rather than a new one.
    //
    // Measured live, joined to an experience with `CORDIAL_TRACE_TEXT=1`,
    // sweeping the gap between down and up:
    //
    //     pass_key_event down=true  code=53 mods=0x0 focus=None
    //     textbox focused handle=140015588225152 current=0 bytes
    //     pass_key_event suppressed: code=53 down=false
    //
    // With the guard off entirely (`CORDIAL_KEYS_TO_GAME_WHILE_TYPING=1`) the
    // same race happens and nothing is dropped: 6 of 8 gaps opened chat,
    // against 2 of 8 with it on. So the guard, not engine timing, was the
    // unreliability.
    //
    // Pairing releases to presses keeps Sober #987 intact, which is the whole
    // reason the guard exists: a key whose *down* was suppressed because a box
    // already had focus is not recorded here, so its up is suppressed too, and
    // typing "/" into an open chat box still cannot reopen chat.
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
    // Focus is printed here rather than only in `dispatch_key` because the
    // control socket calls this function directly, so a synthetic keystroke
    // produced no focus line at all and "is a text box eating the movement
    // keys?" could not be answered from a driven run. `android::trace` is no use
    // for it: that is `CORDIAL_TRACE=1`, which aborts the engine.
    if trace_text() {
        tracing::trace!(target: "input::text",
            "pass_key_event down={down} code={key_code} mods={modifiers:#x} \
             focus={:?} gen={}",
            cordial_linker_sys::game_activity::focused_textbox(),
            cordial_linker_sys::game_activity::textbox_generation(),
        );
    }
}

/// Which evdev codes are currently held, tracked here rather than in
/// `window.rs`/`wayland.rs` because both backends already funnel every key
/// transition through this one function. A `Vec` rather than a `HashSet`: the
/// realistic size is single digits (nobody holds more than a few keys at
/// once), so a linear scan is cheaper than hashing and `Vec::new()` is a
/// `const fn`, which a `HashSet` field on a static would complicate for no
/// measured benefit.
///
/// This exists for [`idle_keepalive`](super::throttle::idle_keepalive) — see that function for what it is
/// tracking held keys *for*.
pub(super) static KEYS_HELD: Mutex<Vec<i32>> = Mutex::new(Vec::new());
pub(super) static KEYS_HELD_COUNT: AtomicUsize = AtomicUsize::new(0);

/// Codes whose press was forwarded to the engine and whose release has not
/// been yet.
///
/// Separate from [`KEYS_HELD`], which cannot answer this: that one is updated
/// on the suppressed path too, deliberately, so it records a key held when a
/// box took focus. This one records only what the engine was actually told
/// about, which is the distinction `pass_key_event` needs to pair a release to
/// its press.
///
/// A `Vec` for the same reason as `KEYS_HELD` -- a handful of entries at most,
/// a linear scan beats hashing, and `Vec::new()` is a `const fn`.
static FORWARDED_PRESSES: Mutex<Vec<i32>> = Mutex::new(Vec::new());

fn remember_forwarded_press(evdev_code: i32) {
    let mut sent = FORWARDED_PRESSES.lock().unwrap_or_else(|e| e.into_inner());
    if !sent.contains(&evdev_code) {
        sent.push(evdev_code);
    }
}

/// Whether this code's press was forwarded, consuming the record.
///
/// Consuming rather than peeking, so one press releases exactly once. Without
/// that, a release whose press was suppressed could ride on a stale entry from
/// an earlier press of the same key and defeat the guard.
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

/// Whether to acknowledge the keyboard to the engine at all. **Off by default.**
///
/// `updateKeyboardSize(visible=true)` was added to close the text-entry
/// handshake and instead destroys focus. Measured, in trace order:
///
/// ```text
/// textbox focused handle=139759059370112
/// updateKeyboardSize(visible=true)
/// textbox blurred
/// ```
///
/// Focus bounces continuously while it is driven, and a bouncing focus resets
/// the edit buffer between keystrokes because the reseed is generation-driven —
/// which is what made the field appear to clear as you typed. With it
/// suppressed, focus is stable, confirmed by control in the same session.
///
/// It is off rather than deleted because the engine plainly wants *something*
/// to acknowledge a keyboard; the fault is in the arguments or the moment, not
/// in the call existing. The arguments have since been corrected against the
/// real-Android capture — see `report_keyboard_state`, which now sends the
/// baseline that capture actually shows. `CORDIAL_KEYBOARD_REPORT=1` turns it
/// on, which is also the control for testing it. See `docs/analysis/log-text-entry.md` §1.
///
/// **The reason it is still off has changed.** It used to be that the corrected
/// form had never been driven through a live typing session. It has now
/// (2026-08-03, X11, `CORDIAL_SCRIPT` clicking a login field and typing into
/// it): the corrected report does *not* bounce focus, and it does not change
/// anything else either — the engine draws a focused box's text neither with it
/// nor without it, pixel-identical at every step of the same scripted sequence.
/// So it stays off for want of a reason to turn it on rather than for fear of
/// what it did, and turning it on is not a fix for text entry. Do not spend
/// another session on that hypothesis; §1 has the screenshots.
pub fn keyboard_report_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_KEYBOARD_REPORT").is_some())
}

/// Whether this key press is "paste".
///
/// Shared by both backends so the shortcut cannot end up meaning one thing on
/// X11 and another on Wayland, and so the one subtlety in it is written down
/// once: **Ctrl+Shift+V is not this**. That is "paste without formatting" in
/// most of the desktop and it is also what a terminal uses for plain paste; a
/// text field that treated the two as the same would be wrong in the case where
/// the difference matters. Alt+V is not this either — that is a menu mnemonic.
///
/// `keysym` rather than an evdev code, because paste lives on whichever
/// physical key the layout calls `v`, which is the whole point of a layout.
/// Both `v` and `V` are accepted: Caps Lock does not turn paste off.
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

    /// Consuming, not peeking.
    ///
    /// If the record survived, a release whose press was suppressed could ride
    /// on a stale entry from an earlier press of the same key, which is exactly
    /// the Sober #987 reopening this guard exists to stop.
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

    /// The suppression test itself, which decides whether the guard applies at
    /// all. "/" is 53 and has to be in it, because that is the key the whole
    /// bug is about; Escape and Enter must not be, because they are how
    /// somebody leaves a box.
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
        // Not a list of scripts. Naming Greek, Hebrew and Arabic would still be
        // a hand-maintained set -- just a longer one than the Cyrillic table it
        // replaced -- and it would pass while some script nobody thought of
        // stayed broken. The contract is the whole keysym space: whatever the
        // library can name, this function returns, with nothing special-cased
        // on the way. Reintroduce a per-script branch and this fails.
        extern "C" {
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

        // The legacy keysym block, which is every national layout X11 ships,
        // and the Unicode-keysym range. This file resolves parts of both
        // arithmetically before the library is consulted, so comparing them
        // also catches that arithmetic drifting.
        let mut resolved = 0usize;
        for k in (0x0020u32..=0x20ff).chain(0x01000100..=0x0100faff) {
            // Zero is how the library says "this keysym names no character",
            // not U+0000. Comparing it as `Some('\0')` is what made the first
            // version of this test fail on `0x7f` (DEL) while the function was
            // behaving correctly -- the bug was here, not in `keysym_to_char`.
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
