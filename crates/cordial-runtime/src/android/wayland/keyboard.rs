//! The keymap, keyboard focus and the `wl_keyboard` listener.

use gtk4::prelude::GtkWindowExt;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::FileExt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use super::libs::{Xkb, XKB_CONTEXT_NO_FLAGS, XKB_KEYMAP_FORMAT_TEXT_V1, XKB_STATE_MODS_EFFECTIVE};
use super::lock_state::LOCK;
use super::protocol::{KeyboardListener, WlArray, WL_SEAT_GET_KEYBOARD};
use super::{current, WaylandWindow};

pub(super) struct XkbState {
    xkb: Xkb,
    context: *mut c_void,
    keymap: *mut c_void,
    state: *mut c_void,
    shift_idx: u32,
    ctrl_idx: u32,
    alt_idx: u32,
    caps_idx: u32,
}
// SAFETY: only ever touched from the input-pump thread, where `pump_input_events`
// never runs concurrently with itself; the pointers are opaque libxkbcommon
// handles this runtime owns exclusively.
unsafe impl Send for XkbState {}
// SAFETY: as `Send`.
unsafe impl Sync for XkbState {}

// ----------------------------------------------------------------- keyboard

/// The compositor's keymap, up to its NUL. Read rather than mapped, so that a
/// compositor that truncates the file later cannot fault us.
fn keymap_text(fd: OwnedFd, size: u32) -> Option<CString> {
    let mut text = vec![0u8; size as usize];
    // The offset is the compositor's as much as ours, so do not depend on it.
    std::fs::File::from(fd).read_exact_at(&mut text, 0).ok()?;
    text.truncate(text.iter().position(|&b| b == 0)?);
    CString::new(text).ok()
}

impl XkbState {
    fn from_keymap(text: &CStr) -> Option<XkbState> {
        let xkb = Xkb::load().map_err(|e| super::trace(format_args!("wayland: {e}"))).ok()?;
        // SAFETY: xkbcommon's own calls, on objects it has just made and which are
        // each checked for null, with a NUL-terminated text it copies from. What
        // was made is released again on the way out of a failure.
        unsafe {
            let context = (xkb.context_new)(XKB_CONTEXT_NO_FLAGS);
            if context.is_null() {
                super::trace(format_args!("wayland: xkb_context_new failed"));
                return None;
            }
            let keymap = (xkb.keymap_new_from_string)(context, text.as_ptr(), XKB_KEYMAP_FORMAT_TEXT_V1, 0);
            if keymap.is_null() {
                super::trace(format_args!("wayland: xkb_keymap_new_from_string failed"));
                (xkb.context_unref)(context);
                return None;
            }
            let state = (xkb.state_new)(keymap);
            if state.is_null() {
                (xkb.keymap_unref)(keymap);
                (xkb.context_unref)(context);
                return None;
            }
            let mod_index = |name: &CStr| (xkb.keymap_mod_get_index)(keymap, name.as_ptr());
            Some(XkbState {
                shift_idx: mod_index(c"Shift"),
                ctrl_idx: mod_index(c"Control"),
                alt_idx: mod_index(c"Mod1"),
                caps_idx: mod_index(c"Lock"),
                xkb,
                context,
                keymap,
                state,
            })
        }
    }
}

unsafe extern "C" fn keyboard_keymap(_data: *mut c_void, _kb: *mut c_void, format: u32, fd: c_int, size: u32) {
    // SAFETY: the protocol hands the descriptor over, so it is ours to close,
    // whether or not there is anywhere to put the keymap it describes.
    let fd = unsafe { OwnedFd::from_raw_fd(fd) };
    let Some(w) = current() else { return };
    if format != XKB_KEYMAP_FORMAT_TEXT_V1 {
        return;
    }
    let Some(text) = keymap_text(fd, size) else { return };
    let Some(new) = XkbState::from_keymap(&text) else { return };

    let mut slot = w.xkb.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(old) = slot.take() {
        // A layout switch sends a new keymap; release the old one.
        // SAFETY: `from_keymap` made all three, and `old` was their only holder.
        unsafe {
            (old.xkb.state_unref)(old.state);
            (old.xkb.keymap_unref)(old.keymap);
            (old.xkb.context_unref)(old.context);
        }
    }
    *slot = Some(new);
}

unsafe extern "C" fn keyboard_enter(
    _data: *mut c_void,
    _kb: *mut c_void,
    _serial: u32,
    surface: *mut c_void,
    _keys: *const WlArray,
) {
    // On Hyprland the `enter` after a refocus names `w.surface`, the engine's
    // canvas subsurface, not the toplevel (#31). Only the game window's surfaces
    // are accepted, not dialogs or cursors.
    //
    // Remembered unconditionally: this can arrive before the window exists, and
    // no further `enter` follows, so a scripted launch that missed it would drop
    // every key for good.
    LAST_ENTERED_SURFACE.store(surface as usize, Ordering::Release);
    let Some(w) = current() else { return };
    // **Against GTK's *current* surface too**, since `parent_surface` is read
    // once at start-up, **and the canvas**, which Hyprland names on a refocus
    // (#31). Not any surface: keys typed at another window must never reach the
    // game. The canvas fix is the reporter's of #31.
    let live = w.host.0.wl_surface();
    let ours = std::ptr::eq(surface, w.parent_surface)
        || std::ptr::eq(surface, w.surface)
        || live.is_some_and(|s| std::ptr::eq(surface, s));
    if ours {
        KEYBOARD_FOCUSED.store(true, Ordering::Release);
    }
    // Logged without a trace flag: when this gate stays shut every key is
    // dropped, and the log must say whether `enter` arrived and which surface it
    // named (#30, #31). A handful of lines a session.
    if ours && !std::ptr::eq(surface, w.parent_surface) {
        // Say which alternative: the canvas is Hyprland (#31), GTK's live surface
        // would mean a recreated toplevel.
        let which = if std::ptr::eq(surface, w.surface) {
            "the engine's canvas subsurface"
        } else {
            "GTK's current toplevel surface"
        };
        tracing::debug!(
            target: "wayland",
            "keyboard enter named {which} {surface:p}, not the toplevel \
             captured at start-up ({:p}); accepted",
            w.parent_surface
        );
    }
    tracing::debug!(
        target: "wayland",
        "keyboard enter on {surface:p}{} (the window's own surface is {:p})",
        if ours { "" } else { " -- NOT the engine window; keys stay gated" },
        w.parent_surface
    );
}

/// The surface `wl_keyboard.enter` last named, whether or not there was a window
/// to match it against at the time. Reconciled by [`reconcile_keyboard_focus`].
static LAST_ENTERED_SURFACE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Settle a focus notification that arrived before the window did. Called from
/// the key path, so it costs nothing until a key needs the answer.
fn reconcile_keyboard_focus() {
    if KEYBOARD_FOCUSED.load(Ordering::Acquire) {
        return;
    }
    let entered = LAST_ENTERED_SURFACE.load(Ordering::Acquire);
    if entered == 0 {
        return;
    }
    if let Some(w) = current() {
        // The same comparison `keyboard_enter` makes; the two must agree on what
        // "ours" means.
        let live = w.host.0.wl_surface();
        if entered == w.parent_surface as usize
            || entered == w.surface as usize
            || live.is_some_and(|s| entered == s as usize)
        {
            KEYBOARD_FOCUSED.store(true, Ordering::Release);
        }
    }
}
/// Whether the compositor gives this surface keyboard focus. Keys arriving
/// without it were aimed at another application and must not be processed.
static KEYBOARD_FOCUSED: AtomicBool = AtomicBool::new(false);

/// Keys the compositor has told us are down and has not yet told us are up.
///
/// Exists so [`keyboard_leave`] can release them. See that function for the bug.
static HELD_KEYS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Whether to leave held keys pressed when the window loses focus. Off by
/// default, because no release will ever arrive (see [`keyboard_leave`]); on for
/// people who AFK by alt-tabbing away with W held.
fn hold_keys_unfocused() -> bool {
    static HOLD: OnceLock<bool> = OnceLock::new();
    *HOLD.get_or_init(|| {
        let on = std::env::var_os("CORDIAL_HOLD_KEYS_UNFOCUSED").is_some();
        if on {
            tracing::info!(
                target: "wayland",
                "CORDIAL_HOLD_KEYS_UNFOCUSED is set; keys held when the window \
                 loses focus stay held, so a character keeps walking while you are away. Unset it \
                 if movement keys stop responding after alt-tabbing."
            );
        }
        on
    })
}

unsafe extern "C" fn keyboard_leave(_data: *mut c_void, _kb: *mut c_void, _serial: u32, _surface: *mut c_void) {
    // **Release everything still held, first.** After `leave` Wayland sends no
    // release for a key that was down, so alt-tabbing with W held would leave the
    // character walking for ever.
    //
    // The keys are taken and the lock dropped *before* dispatching into the
    // engine. Drained even when they are deliberately left held, or a later
    // alt-tab would release a key from an earlier focus.
    let stranded: Vec<u32> = {
        let mut held = HELD_KEYS.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *held)
    };
    if !stranded.is_empty()
        && !hold_keys_unfocused()
        && let Some(w) = current()
    {
        for key in stranded {
            w.dispatch_key(key, false);
        }
    }
    KEYBOARD_FOCUSED.store(false, Ordering::Release);
    tracing::debug!(target: "wayland", "keyboard leave; keys are gated until the next enter");
    // **And forget the surface `enter` named**, or `reconcile_keyboard_focus`
    // would set focus back to true from it, processing keys and reporting the
    // window focused after it had lost focus.
    LAST_ENTERED_SURFACE.store(0, Ordering::Release);
    // Drop the lock request too. The compositor only deactivates the lock, and a
    // `persistent` one would come back with focus when nobody is dragging, so
    // alt-tab would be a pause rather than a way out.
    if let Some(w) = current() {
        w.release_pointer();
    }
}

unsafe extern "C" fn keyboard_key(
    _data: *mut c_void,
    _kb: *mut c_void,
    _serial: u32,
    _time: u32,
    key: u32,
    state: u32,
) {
    // The seat can deliver events around a focus change; drop them. Reconcile
    // first, so that focus never *observed* does not count as focus not held.
    reconcile_keyboard_focus();
    if !KEYBOARD_FOCUSED.load(Ordering::Acquire) {
        super::input::trace_gated_key(state == 1, key as i32);
        return;
    }
    if let Some(w) = current() {
        let pressed = state == 1;
        // For `keyboard_leave` to release what is still down.
        {
            let mut held = HELD_KEYS.lock().unwrap_or_else(|e| e.into_inner());
            match (pressed, held.iter().position(|&k| k == key)) {
                // Key repeat re-sends press for a key already down; recording it
                // twice would leave a duplicate to release.
                (true, None) => held.push(key),
                (false, Some(i)) => {
                    held.swap_remove(i);
                }
                _ => {}
            }
        }
        w.dispatch_key(key, pressed);
    }
}

unsafe extern "C" fn keyboard_modifiers(
    _data: *mut c_void,
    _kb: *mut c_void,
    _serial: u32,
    depressed: u32,
    latched: u32,
    locked: u32,
    group: u32,
) {
    let Some(w) = current() else { return };
    let guard = w.xkb.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(xk) = guard.as_ref() {
        // SAFETY: `xk.state` is a live `xkb_state` this same struct owns.
        unsafe { (xk.xkb.state_update_mask)(xk.state, depressed, latched, locked, 0, 0, group) };
    }
}

// `repeat_info`: key repeat is not implemented, but the listener slot must exist
// (see the note above `PointerListener`).
unsafe extern "C" fn keyboard_repeat_info(_data: *mut c_void, _kb: *mut c_void, _rate: i32, _delay: i32) {}

pub(super) static KEYBOARD_LISTENER: KeyboardListener = KeyboardListener {
    keymap: keyboard_keymap,
    enter: keyboard_enter,
    leave: keyboard_leave,
    key: keyboard_key,
    modifiers: keyboard_modifiers,
    repeat_info: keyboard_repeat_info,
};

/// What xkb says one key event means.
struct KeyReading {
    keysym: std::ffi::c_ulong,
    unicode: i32,
    /// UTF-8 the key types, the first `text_len` bytes of `text_buf`.
    text_buf: [u8; TEXT_BUF],
    text_len: usize,
    meta: i32,
}

/// Room for a key that types several characters, which a keymap may define.
const TEXT_BUF: usize = 64;

/// The bytes xkb wrote. Like `snprintf` it returns the whole length even when the
/// text was cut to fit, and the last byte is always the NUL.
fn text_len(returned: c_int) -> usize {
    returned.clamp(0, TEXT_BUF as c_int - 1) as usize
}

impl KeyReading {
    fn text(&self) -> &str {
        std::str::from_utf8(&self.text_buf[..self.text_len]).unwrap_or("")
    }
}

impl WaylandWindow {
    /// Listen to the seat's keyboard, unless there is one already. Safe with the
    /// window already focused: the compositor sends the keymap and an `enter`.
    pub(super) fn bind_keyboard(&self) {
        if self.keyboard.load(Ordering::Relaxed).is_null() {
            let keyboard = self.bind_seat_device(
                self.seat,
                WL_SEAT_GET_KEYBOARD,
                self.wl.keyboard_interface,
                1,
                &KEYBOARD_LISTENER,
            );
            self.keyboard.store(keyboard, Ordering::Relaxed);
        }
    }

    /// The seat has no keyboard any more. Nothing says whether a `leave` came
    /// first, and without one a key held while the keyboard went is held for
    /// ever, so this does what `leave` does.
    pub(super) fn drop_keyboard(&self) {
        let keyboard = self.keyboard.load(Ordering::Relaxed);
        if keyboard.is_null() {
            return;
        }
        // SAFETY: the handler reads none of its arguments.
        unsafe { keyboard_leave(std::ptr::null_mut(), keyboard, 0, std::ptr::null_mut()) };
        self.drop_seat_device(&self.keyboard);
    }

    // Linux evdev codes for the modifier keys, needed because a modifier's own
    // key event arrives before the compositor's `modifiers` describing it --
    // see `read_key`'s correction.
    const KEY_LEFTCTRL: u32 = 29;
    const KEY_LEFTSHIFT: u32 = 42;
    const KEY_RIGHTSHIFT: u32 = 54;
    const KEY_LEFTALT: u32 = 56;
    const KEY_RIGHTCTRL: u32 = 97;
    const KEY_RIGHTALT: u32 = 100;
    const KEY_F11: u32 = 87;

    /// A physical key event from `wl_keyboard`. An active input method takes the
    /// keys it composes with, so what arrives here it did not consume, and is
    /// handled like X11's `dispatch_key` without risking double entry.
    fn dispatch_key(&self, evdev_key: u32, down: bool) {
        let Some(key) = self.read_key(evdev_key, down) else { return };

        // Escape is not special: it reaches the engine, which opens its menu and
        // drops its cursor request, and the lock follows (see
        // `sync_pointer_lock`).
        //
        // Shift with the right button held is shift lock engaged mid-drag, noted
        // so the release can tell it from a plain camera drag.
        if down
            && matches!(evdev_key, Self::KEY_LEFTSHIFT | Self::KEY_RIGHTSHIFT)
            && self.pointer_buttons.load(Ordering::Relaxed) & super::input::BUTTON_SECONDARY != 0
        {
            LOCK.shift_pressed();
        }

        // The launcher's `win.fullscreen` accelerator cannot hear keys while the
        // game window has focus. Both halves are consumed so Roblox sees no
        // unmatched function key.
        if evdev_key == Self::KEY_F11 {
            if down {
                self.host.0.set_fullscreen(!self.host.0.window().is_fullscreen());
            }
            return;
        }

        let handle = self.active_handle.load(Ordering::Relaxed);
        let now = self.now_ms();

        self.send_key_to_engine(handle, evdev_key, down, now, &key);

        if !down {
            return;
        }
        self.edit_focused_textbox(handle, &key);
    }

    /// The keysym, text and modifiers xkb gives for this key. `None` before there
    /// is a keymap.
    fn read_key(&self, evdev_key: u32, down: bool) -> Option<KeyReading> {
        // `xkb_keycode_t` is evdev's own code offset by 8 — XKB reserves the
        // low 8 for historical X11 reasons every xkbcommon consumer has to
        // replicate.
        let xkbcode = evdev_key + 8;

        let guard = self.xkb.lock().unwrap_or_else(|e| e.into_inner());
        let xk = guard.as_ref()?;
        // SAFETY: `xk.state` is live for as long as `guard` is held.
        let keysym = unsafe { (xk.xkb.state_key_get_one_sym)(xk.state, xkbcode) } as std::ffi::c_ulong;
        let mut text_buf = [0u8; TEXT_BUF];
        // SAFETY: as above, and `text_buf` is a live local of the length passed.
        let n = unsafe {
            (xk.xkb.state_key_get_utf8)(xk.state, xkbcode, text_buf.as_mut_ptr() as *mut c_char, text_buf.len())
        };
        let is_active = |idx: u32| -> bool {
            idx != 0xffff_ffff
                // SAFETY: as above.
                && unsafe { (xk.xkb.state_mod_index_is_active)(xk.state, idx, XKB_STATE_MODS_EFFECTIVE) } == 1
        };
        let mut meta = 0;
        if is_active(xk.shift_idx) {
            meta |= super::input::META_SHIFT_ON;
        }
        if is_active(xk.ctrl_idx) {
            meta |= super::input::META_CTRL_ON;
        }
        if is_active(xk.alt_idx) {
            meta |= super::input::META_ALT_ON;
        }
        if is_active(xk.caps_idx) {
            meta |= super::input::META_CAPS_LOCK_ON;
        }
        // **A modifier key's own event carries the mask from before
        // itself**, because Wayland sends `key` then `modifiers`. So adjust
        // the bit belonging to the key in hand. Not with
        // `xkb_state_update_key`, which would apply a toggle twice.
        let (self_bit, twin) = match evdev_key {
            Self::KEY_LEFTSHIFT => (super::input::META_SHIFT_ON, Self::KEY_RIGHTSHIFT),
            Self::KEY_RIGHTSHIFT => (super::input::META_SHIFT_ON, Self::KEY_LEFTSHIFT),
            Self::KEY_LEFTCTRL => (super::input::META_CTRL_ON, Self::KEY_RIGHTCTRL),
            Self::KEY_RIGHTCTRL => (super::input::META_CTRL_ON, Self::KEY_LEFTCTRL),
            Self::KEY_LEFTALT => (super::input::META_ALT_ON, Self::KEY_RIGHTALT),
            Self::KEY_RIGHTALT => (super::input::META_ALT_ON, Self::KEY_LEFTALT),
            _ => (0, 0),
        };
        if down {
            meta |= self_bit;
        } else if !HELD_KEYS.lock().unwrap_or_else(|e| e.into_inner()).contains(&twin) {
            meta &= !self_bit;
        }
        let unicode = if n > 0 { text_buf[0] as i32 } else { 0 };
        Some(KeyReading { keysym, unicode, text_len: text_len(n), text_buf, meta })
    }

    /// The key itself, to AGDK and to `nativePassKeyEvent`.
    fn send_key_to_engine(&self, handle: i64, evdev_key: u32, down: bool, now: i64, key: &KeyReading) {
        let &KeyReading { keysym, unicode, meta, .. } = key;
        if super::input::trace_text() {
            // A length, not the character. See `input::trace_text_contents`.
            tracing::trace!(target: "input::text",
                "wayland key {} keysym={keysym:#x} text={} keycode={:?} focus={:?}",
                if down { "down" } else { "up" },
                super::input::redacted(key.text()),
                super::input::keysym_to_android(keysym),
                cordial_native::game_activity::focused_textbox(),
            );
        }

        // **`pass_key_event` stays outside the `if let`**: it takes the evdev
        // code, so a keysym with no Android mapping must still reach it.
        //
        // **Enter is decided once, before either path.** While the editor widget
        // is on a box it consumes Enter as Android's `EditText` does (see
        // `connect_editor_activate`), and the engine gets no raw key.
        let enter_to_editor = super::input::editor_consumes_enter(down, evdev_key as i32);
        if let Some(keycode) = super::input::keysym_to_android(keysym) {
            if handle != 0 {
                if !enter_to_editor {
                    super::input::deliver_key(handle, down, keycode, evdev_key as i32, meta, 0, unicode, now, now);
                }
            } else {
                // Say when a mapped key has no handle to go to, or it looks like
                // a key never pressed. Once per key, since held keys repeat.
                static COMPLAINED: Mutex<Vec<u32>> = Mutex::new(Vec::new());
                let first = {
                    let mut seen = COMPLAINED.lock().unwrap_or_else(|e| e.into_inner());
                    if seen.contains(&evdev_key) {
                        false
                    } else {
                        seen.push(evdev_key);
                        true
                    }
                };
                //
                // Only AGDK's `onKeyDownNative` is missed: `pass_key_event` below
                // runs either way, and under `--app-bridge` is the only key path.
                if first {
                    tracing::debug!(
                        target: "wayland",
                        "key {evdev_key} (Android {keycode}) has no activity \
                         handle, so AGDK's onKey{}Native did not see it; it still goes to \
                         nativePassKeyEvent. Not reported again for this key.",
                        if down { "Down" } else { "Up" }
                    );
                }
            }
        } else {
            super::trace(format_args!("wayland: unmapped keysym {keysym:#x}"));
        }
        // The evdev code, not the Android keycode: this native speaks the
        // platform's own vocabulary. See `pass_key_event`.
        if !enter_to_editor {
            super::input::pass_key_event(down, evdev_key as i32, meta);
        }
    }

    /// Android text fields are edited by state, so on key-down the focused box's
    /// new contents are sent too.
    fn edit_focused_textbox(&self, handle: i64, key: &KeyReading) {
        let &KeyReading { keysym, meta, .. } = key;
        let Some(which) = cordial_native::game_activity::focused_textbox() else { return };

        // `CORDIAL_NO_TEXT_BUFFER=1` sends key events only and never text. A
        // shadow copy of a field Roblox owns is a design error (the caret is this
        // side's guess); this switch tests whether the engine can edit its own
        // TextBox from key events alone.
        if std::env::var_os("CORDIAL_NO_TEXT_BUFFER").is_some() {
            return;
        }

        // **The editor widget owns the text, so this path must not also edit
        // it.** GDK delivers the same keys to the `gtk::Text` through its own
        // `wl_keyboard`, so inserting here too puts every character in twice.
        // Returning here and not earlier is deliberate: `pass_key_event` above
        // is what keeps text keys from the game.
        //
        // Enter is likewise the editor's (`editor_consumes_enter` above, control
        // in `tools/text-input-e2e.py` section 15). Never send a multi-line box
        // the raw key in place of the newline: whether it keeps the newline is
        // the engine's decision per box. `INFERRED` that the engine acts on the
        // return call as it did on the raw key; no signed-in run has held it
        // (`docs/analysis/log-text-entry.md`). Escape and outside clicks need no
        // case here, the engine decides whether the box blurs.
        if self.editor_owns_text() {
            return;
        }

        // Ctrl+V, **below the guard above**: GDK delivers it to the `gtk::Text`
        // too, so pasting here as well pastes twice, interleaved because
        // `paste_into_engine` pumps the main context. This is for when no widget
        // owns the field; `x11/events.rs` has the X11 copy (ADR-062).
        if super::input::is_paste_shortcut(keysym, meta) {
            if let Err(e) = super::clipboard::paste_into_engine(handle) {
                super::trace(format_args!("wayland: clipboard paste failed: {e}"));
            }
            return;
        }

        // An input method producing text owns it, or every committed character
        // arrives twice. Editing keys still go through.
        let ime_owns_text = {
            let ime = self.ime.lock().unwrap_or_else(|e| e.into_inner());
            ime.ime_producing
        };

        let typed = key.text();
        // The same keysym set as `x11/events.rs`'s X11 path; see its comment.
        let edit = match keysym {
            0xff08 => super::input::Edit::Backspace, // XK_BackSpace
            0xffff => super::input::Edit::Delete,    // XK_Delete
            0xff51 => super::input::Edit::Move(super::input::Caret::Left),
            0xff53 => super::input::Edit::Move(super::input::Caret::Right),
            0xff50 => super::input::Edit::Move(super::input::Caret::Home),
            0xff57 => super::input::Edit::Move(super::input::Caret::End),
            _ if ime_owns_text => return,
            _ => super::input::Edit::Insert(typed),
        };
        if let Some((contents, caret)) = super::input::edit_text_buffer(edit) {
            if handle != 0 {
                let _ = cordial_native::game_activity::text_input(handle, &contents, caret, caret);
            }
            self.send_current_text(which);
            if handle != 0 {
                super::input::deliver_surface_redraw(handle);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Three CJK characters on one key are 9 bytes, which overran the old 8.
    #[test]
    fn a_key_that_types_more_than_fits_is_cut_and_not_a_panic() {
        assert_eq!(text_len(-1), 0);
        assert_eq!(text_len(9), 9);
        assert_eq!(text_len(TEXT_BUF as c_int), TEXT_BUF - 1);
        let key = |n| KeyReading { keysym: 0, unicode: 0, text_buf: [b'a'; TEXT_BUF], text_len: text_len(n), meta: 0 };
        assert_eq!(key(9).text(), "aaaaaaaaa");
        assert_eq!(key(1000).text().len(), TEXT_BUF - 1);
    }

    #[test]
    fn a_keymap_is_read_from_its_start_and_ends_at_its_nul() {
        let path = std::env::temp_dir().join(format!("cordial-keymap-{}", std::process::id()));
        let mut file = std::fs::File::options().read(true).write(true).create_new(true).open(&path).unwrap();
        std::fs::remove_file(&path).unwrap();
        // Written through the same offset, as a compositor may.
        file.write_all(b"xkb_keymap {}\0junk").unwrap();
        let fd = || OwnedFd::from(file.try_clone().unwrap());
        assert_eq!(keymap_text(fd(), 18).as_deref(), Some(c"xkb_keymap {}"));
        assert_eq!(keymap_text(fd(), 13), None, "no NUL");
        assert_eq!(keymap_text(fd(), 19), None, "longer than the file");
        assert_eq!(keymap_text(fd(), 0), None);
    }
}
