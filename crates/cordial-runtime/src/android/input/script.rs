//! The clicks and keystrokes Cordial delivers to itself.

use std::ffi::c_ulong;

use super::keyboard::{deliver_key, keysym_to_android, pass_key_event};
use super::mouse::{deliver_mouse, pass_mouse_button, pass_mouse_move};
use super::text::{
    apply_engine_text, can_return, edit_text_buffer, pass_text, return_pressed, text_buffer_snapshot, Edit,
};
use super::touch::{synthetic_device, touch_down, touch_motion, touch_up, SyntheticDevice, SYNTHETIC_CONTACT};
use super::trace::{trace_text, trace_touch};
use super::{ACTION_BUTTON_PRESS, ACTION_BUTTON_RELEASE, ACTION_DOWN, ACTION_HOVER_MOVE, ACTION_UP, BUTTON_PRIMARY};

/// The evdev code of the Enter key.
const KEY_ENTER: i32 = 28;

// ------------------------------------------------------------ scripted input
//
// A click and a keystroke Cordial delivers to itself. The rule against
// synthesising input (AGENTS.md) is about the compositor, where it lands on
// whatever has focus. These call the same natives the backends'
// `dispatch_button`/`dispatch_key` do, one layer below the display server; only
// the keysym translations are not exercised.

/// The evdev code for an ASCII character, for [`script_type`]'s
/// `nativePassKeyEvent` argument, which is not the vocabulary of
/// [`keysym_to_android`] (see [`pass_key_event`]). A character with no entry is
/// dropped, not guessed at.
fn ascii_to_evdev(c: char) -> Option<i32> {
    const LETTERS: [i32; 26] =
        [30, 48, 46, 32, 18, 33, 34, 35, 23, 36, 37, 38, 50, 49, 24, 25, 16, 19, 31, 20, 22, 47, 17, 45, 21, 44];
    Some(match c {
        'a'..='z' => LETTERS[c as usize - 'a' as usize],
        '1'..='9' => 2 + (c as i32 - '1' as i32),
        '0' => 11,
        ' ' => 57,
        _ => return None,
    })
}

/// One click at a canvas position, through whichever device
/// [`synthetic_device`] says this run is pretending to be. A mouse delivers what
/// `dispatch_button` does, plus `nativePassMouseButton`; a finger is one contact
/// down and up through the tracker `wl_touch` drives.
pub fn script_click(handle: i64, x: f32, y: f32, now_ms: i64) {
    if synthetic_device() == SyntheticDevice::Finger {
        // No hover: a finger cannot.
        let surface = super::canvas_size();
        touch_down(handle, SYNTHETIC_CONTACT, x, y, surface, now_ms);
        touch_up(handle, SYNTHETIC_CONTACT, surface, now_ms + 40);
        return;
    }
    // A hover first. Roblox's interface highlights on hover and hit-tests the
    // press against where it believes the pointer is, and a press with no
    // preceding motion is a shape a real mouse never produces.
    deliver_mouse(handle, ACTION_HOVER_MOVE, x, y, 0, 0, now_ms, 0);
    pass_mouse_move(x, y);

    deliver_mouse(handle, ACTION_DOWN, x, y, BUTTON_PRIMARY, 0, now_ms, now_ms);
    deliver_mouse(handle, ACTION_BUTTON_PRESS, x, y, BUTTON_PRIMARY, BUTTON_PRIMARY, now_ms, now_ms);
    pass_mouse_button(x, y, true, BUTTON_PRIMARY);

    let up = now_ms + 40;
    deliver_mouse(handle, ACTION_BUTTON_RELEASE, x, y, 0, BUTTON_PRIMARY, up, now_ms);
    deliver_mouse(handle, ACTION_UP, x, y, 0, 0, up, now_ms);
    pass_mouse_button(x, y, false, BUTTON_PRIMARY);
}

/// The control surface's `move`, routed by device.
///
/// A mouse sends `nativePassMouseMove` alone, not the AGDK pipe, because `move`
/// is the arm that isolates the two. A finger that is not down has nothing to
/// move, so it is dropped; an MCP `click` still works, its press starting the
/// contact.
pub fn script_move(handle: i64, x: f32, y: f32, now_ms: i64) {
    match synthetic_device() {
        SyntheticDevice::Mouse => pass_mouse_move(x, y),
        SyntheticDevice::Finger => touch_motion(handle, SYNTHETIC_CONTACT, x, y, super::canvas_size(), now_ms),
    }
}

/// The control surface's `down`/`up`, routed by device. A finger has no buttons,
/// so anything but the primary is dropped: a right-click must not become a tap.
pub fn script_button(handle: i64, x: f32, y: f32, down: bool, android_button: i32, now_ms: i64) {
    match synthetic_device() {
        SyntheticDevice::Mouse => pass_mouse_button(x, y, down, android_button),
        SyntheticDevice::Finger if android_button == BUTTON_PRIMARY => {
            let surface = super::canvas_size();
            if down {
                touch_down(handle, SYNTHETIC_CONTACT, x, y, surface, now_ms);
            } else {
                touch_up(handle, SYNTHETIC_CONTACT, surface, now_ms);
            }
        }
        SyntheticDevice::Finger => {
            if trace_touch() {
                tracing::trace!(target: "input::touch",
                    "scripted button {android_button:#x} has no meaning to a finger; \
                     dropped"
                );
            }
        }
    }
}

/// A key of the on-screen keyboard in VR (`guest::xr::keyboard`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum SoftKey {
    Char(char),
    Backspace,
    Enter,
}

/// Never what was typed, which may be a password.
impl std::fmt::Debug for SoftKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SoftKey(..)")
    }
}

/// One on-screen key, into whatever box has focus: the edit a desktop editor
/// makes, sent the way it is sent there. No key events, which a focused box is
/// never given ([`pass_key_event`]), so `handle` may be 0.
pub fn soft_key(handle: i64, key: SoftKey) {
    let Some(which) = cordial_linker_sys::game_activity::focused_textbox() else { return };
    // The engine's own changes first, since it cuts a box to its maximum length
    // and empties a chat box. Nothing else applies them on X11 under
    // `--app-bridge`.
    apply_engine_text();
    let multiline = cordial_linker_sys::game_activity::focused_textbox_info().is_some_and(|i| i.multiline != 0);
    let mut buf = [0u8; 4];
    let edit = match key {
        SoftKey::Char(c) => Edit::Insert(c.encode_utf8(&mut buf)),
        SoftKey::Backspace => Edit::Backspace,
        SoftKey::Enter if multiline => Edit::InsertLines("\n"),
        SoftKey::Enter => {
            // As the desktop editor: the final text, then Enter.
            let (contents, caret) = text_buffer_snapshot();
            pass_text(which, &contents, caret);
            if can_return() {
                return_pressed(which);
            } else {
                pass_key_event(true, KEY_ENTER, 0);
                pass_key_event(false, KEY_ENTER, 0);
            }
            return;
        }
    };
    if let Some((contents, caret)) = edit_text_buffer(edit) {
        // AGDK's copy, as `script_type`; it refuses handle 0 by name.
        if handle != 0 {
            let _ = cordial_linker_sys::game_activity::text_input(handle, &contents, caret, caret);
        }
        pass_text(which, &contents, caret);
    }
}

/// Type into whatever box has focus, down and up per character, through every
/// path a real keystroke takes. Returns how many characters reached a focused
/// box; zero means none had focus.
pub fn script_type(handle: i64, text: &str, now_ms: i64) -> usize {
    let mut delivered = 0;
    for (i, c) in text.chars().enumerate() {
        let keysym = c as c_ulong;
        let evdev = ascii_to_evdev(c);
        let t = now_ms + i as i64 * 60;
        if let (Some(keycode), Some(evdev)) = (keysym_to_android(keysym), evdev) {
            deliver_key(handle, true, keycode, evdev + 8, 0, 0, c as i32, t, t);
            pass_key_event(true, evdev, 0);
        }
        // **The release is owed whether or not a box had focus.** Skipping it
        // leaves the key in `KEYS_HELD`, and `idle_keepalive` then sends hovers
        // for as long as the client runs.
        if let Some(which) = cordial_linker_sys::game_activity::focused_textbox() {
            let mut buf = [0u8; 4];
            if let Some((contents, caret)) = edit_text_buffer(Edit::Insert(c.encode_utf8(&mut buf))) {
                let _ = cordial_linker_sys::game_activity::text_input(handle, &contents, caret, caret);
                pass_text(which, &contents, caret);
                delivered += 1;
            }
        } else if trace_text() {
            tracing::trace!(target: "input::text", "script type: no focused textbox");
        }
        if let (Some(keycode), Some(evdev)) = (keysym_to_android(keysym), evdev) {
            deliver_key(handle, false, keycode, evdev + 8, 0, 0, c as i32, t + 30, t);
            pass_key_event(false, evdev, 0);
        }
    }
    delivered
}

#[cfg(test)]
mod tests {
    use super::super::keyboard::KEYS_HELD;
    use super::*;

    /// `devctl text` with no box focused must still release every key it
    /// pressed, or one stays in `KEYS_HELD`.
    #[test]
    fn scripted_typing_with_no_box_releases_its_keys() {
        // 'q' is evdev 16; no other test in `input` presses it.
        script_type(0, "qq", 0);
        let held = KEYS_HELD.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!held.contains(&16), "key 16 left held after script_type: {held:?}");
    }

    #[test]
    fn evdev_codes_are_the_platforms_not_androids() {
        // The one collision that hid the vocabulary bug for days: `d` is 32 in
        // both numbering schemes. Every other letter must differ from its
        // AKEYCODE, or this table has been filled in from the wrong one.
        assert_eq!(ascii_to_evdev('d'), Some(32));
        assert_eq!(ascii_to_evdev('a'), Some(30));
        assert_eq!(keysym_to_android('a' as c_ulong), Some(29));
        assert_eq!(ascii_to_evdev('w'), Some(17));
        assert_eq!(ascii_to_evdev(' '), Some(57));
        assert_eq!(ascii_to_evdev('@'), None);
    }
}
