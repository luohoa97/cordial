//! The clicks and keystrokes Cordial delivers to itself.

use std::ffi::c_ulong;

use super::keyboard::{deliver_key, keysym_to_android, pass_key_event};
use super::mouse::{deliver_mouse, pass_mouse_button, pass_mouse_move};
use super::text::{edit_text_buffer, pass_text, Edit};
use super::touch::{synthetic_device, touch_down, touch_motion, touch_up, SyntheticDevice, SYNTHETIC_CONTACT};
use super::trace::{trace_text, trace_touch};
use super::{ACTION_BUTTON_PRESS, ACTION_BUTTON_RELEASE, ACTION_DOWN, ACTION_HOVER_MOVE, ACTION_UP, BUTTON_PRIMARY};

// ------------------------------------------------------------ scripted input
//
// A click and a keystroke Cordial delivers to itself, for the experiments the
// text path cannot otherwise have.
//
// The rule against synthesising input (AGENTS.md, `docs/analysis/working-notes.md`'s "how to work
// on this") is about the *compositor*: `XTestFake*`, `ydotool`,
// `wlr-virtual-keyboard` and the RemoteDesktop portal all land on whatever has
// focus, which is the developer's session. Nothing here goes near one. Cordial
// is the client, so these call the same natives the backends' own
// `dispatch_button`/`dispatch_key` call, with the same arguments, one layer
// below the display server. The X11 keycode-to-keysym and the xkb translations
// are the only thing they do not exercise, and those are established (see
// `pass_key_event` on the evdev/AKEYCODE vocabulary that cost days).
//
// This exists because the last open question about text entry — does the engine
// draw a focused box's own text — takes a keystroke to answer, and every
// previous attempt stalled exactly there.

/// The evdev code for an ASCII character, for [`script_type`]'s
/// `nativePassKeyEvent` argument.
///
/// A separate table from [`keysym_to_android`] because the two want different
/// vocabularies and conflating them is the bug documented at length on
/// [`pass_key_event`]: the native takes the *platform's* code, and on Linux
/// that is evdev's. Deliberately small — a scripted run types identifiers and
/// digits, and a character with no entry is dropped rather than guessed at, so
/// a missing one shows up as a missing character rather than as some other key.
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
/// [`synthetic_device`] says this run is pretending to be.
///
/// As a mouse it is exactly what [`super::window::HostWindow`](crate::android::window::HostWindow)'s
/// `dispatch_button` delivers: `ACTION_DOWN`/`ACTION_BUTTON_PRESS`, then the
/// release pair, plus `nativePassMouseButton` on each half. As a finger it is
/// one contact down and up, through the same tracker a `wl_touch` drives, so
/// the pointer-id arithmetic and both natives are exercised rather than
/// bypassed.
pub fn script_click(handle: i64, x: f32, y: f32, now_ms: i64) {
    if synthetic_device() == SyntheticDevice::Finger {
        // No hover. A finger cannot hover, and inventing one would make this a
        // worse model of a touchscreen than the mouse path it is standing in
        // for. `touch_down` is where the surface size the touch native wants
        // comes from, so there is nothing to pass here that the real path does
        // not also pass.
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
/// As a mouse this is `nativePassMouseMove` and nothing else, which is what
/// `devctl` has always sent for a bare move -- deliberately not also the AGDK
/// pipe, because `move` is the arm that isolates the two.
///
/// As a finger it is a contact *dragging*, and a `move` for a contact that is
/// not down does nothing at all. That is not a gap: a finger has no hover, so
/// the tracker has no contact to move and drops it (loudly under
/// `CORDIAL_LOG=input::touch=trace`). An MCP `click`, which pushes a move and then a
/// press and a release, still works -- the move is discarded and the press
/// starts the contact.
pub fn script_move(handle: i64, x: f32, y: f32, now_ms: i64) {
    match synthetic_device() {
        SyntheticDevice::Mouse => pass_mouse_move(x, y),
        SyntheticDevice::Finger => touch_motion(handle, SYNTHETIC_CONTACT, x, y, super::canvas_size(), now_ms),
    }
}

/// The control surface's `down`/`up`, routed by device.
///
/// A finger has no buttons, so anything but the primary is dropped rather than
/// delivered as a contact -- the same reasoning as [`roblox_mouse_button`](super::mouse::roblox_mouse_button)
/// returning `None` for the side buttons. A right-click that silently became a
/// tap would be a worse answer than one that visibly does nothing.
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

/// Type a string into whatever box the engine says has focus, one character at
/// a time, down and up, through every path a real keystroke takes.
///
/// Returns how many characters were delivered to a focused box. Zero with a
/// non-empty argument means no box had focus, which is a result rather than a
/// failure — sending text with no focused box means sending it to handle 0 and
/// the engine drops it in silence.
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
        // **The release is owed whether or not a box had focus.** This used
        // to `continue` past it when none did, so the first character of a
        // `devctl text` sent while the box was still taking focus went down and
        // never came up: `KEYS_HELD` kept it (key 48 was seen), and
        // `idle_keepalive` then sent a hover sixty times a second for as long
        // as the client ran, which contaminated every measurement made after.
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
    /// pressed. It used to skip the release, leaving the key in `KEYS_HELD`.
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
