//! The keymap, keyboard focus and the `wl_keyboard` listener.

use gtk4::prelude::GtkWindowExt;
use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use super::libs::{
    close, mmap, munmap, Xkb, XKB_CONTEXT_NO_FLAGS, XKB_KEYMAP_FORMAT_TEXT_V1, XKB_STATE_MODS_EFFECTIVE,
};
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
// SAFETY: only ever touched from the input-pump thread (see the `wayland` module doc
// on `pump_input_events` never running concurrently with itself); the
// pointers are opaque libxkbcommon handles this runtime owns exclusively.
unsafe impl Send for XkbState {}
unsafe impl Sync for XkbState {}

// ----------------------------------------------------------------- keyboard

const MAP_FAILED: *mut c_void = -1isize as *mut c_void;

unsafe extern "C" fn keyboard_keymap(_data: *mut c_void, _kb: *mut c_void, format: u32, fd: c_int, size: u32) {
    let Some(w) = current() else {
        // SAFETY: the fd is Cordial's own now, per the protocol's fd-passing
        // contract, regardless of whether there is anywhere to put the
        // keymap it describes.
        unsafe { close(fd) };
        return;
    };
    if format != XKB_KEYMAP_FORMAT_TEXT_V1 {
        unsafe { close(fd) };
        return;
    }
    // SAFETY: `fd` was just received via `wl_keyboard.keymap`'s documented fd
    // argument, still open and exclusively Cordial's; `size` is the
    // compositor's own claim about its length, mapped read-only/private per
    // the protocol's stated contract for this event.
    let map = unsafe {
        mmap(std::ptr::null_mut(), size as usize, 1 /* PROT_READ */, 2 /* MAP_PRIVATE */, fd, 0)
    };
    if map == MAP_FAILED {
        unsafe { close(fd) };
        return;
    }

    let xkb = match Xkb::load() {
        Ok(x) => x,
        Err(e) => {
            super::trace(format_args!("wayland: {e}"));
            unsafe {
                munmap(map, size as usize);
                close(fd);
            }
            return;
        }
    };
    // SAFETY: `map` points at `size` bytes of the compositor-supplied keymap
    // text, which `wl_keyboard.keymap` documents as NUL-terminated.
    let context = unsafe { (xkb.context_new)(XKB_CONTEXT_NO_FLAGS) };
    let keymap = if context.is_null() {
        std::ptr::null_mut()
    } else {
        unsafe { (xkb.keymap_new_from_string)(context, map as *const c_char, XKB_KEYMAP_FORMAT_TEXT_V1, 0) }
    };
    unsafe {
        munmap(map, size as usize);
        close(fd);
    }
    if keymap.is_null() {
        super::trace(format_args!("wayland: xkb_keymap_new_from_string failed"));
        if !context.is_null() {
            unsafe { (xkb.context_unref)(context) };
        }
        return;
    }
    let state = unsafe { (xkb.state_new)(keymap) };
    if state.is_null() {
        unsafe {
            (xkb.keymap_unref)(keymap);
            (xkb.context_unref)(context);
        }
        return;
    }

    let mod_index = |name: &CStr| unsafe { (xkb.keymap_mod_get_index)(keymap, name.as_ptr()) };
    let new = XkbState {
        shift_idx: mod_index(c"Shift"),
        ctrl_idx: mod_index(c"Control"),
        alt_idx: mod_index(c"Mod1"),
        caps_idx: mod_index(c"Lock"),
        xkb,
        context,
        keymap,
        state,
    };

    let mut slot = w.xkb.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(old) = slot.take() {
        // A keymap change mid-session (layout switch) — release the old
        // one rather than leaking it.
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
    // **"Keyboard focus lands on the toplevel, never on the subsurface" is what
    // this comment used to say, and it is not true of every compositor.** The
    // reasoning was that a subsurface has no keyboard focus of its own in the
    // protocol, so the surface named here must be GTK's rather than the canvas.
    // Issue #31's reporter instrumented both handlers on Hyprland and the first
    // `enter` names the toplevel while the one after a refocus names
    // `w.surface`, the engine's own canvas subsurface, with GTK's live surface
    // still equal to the captured one. Whatever the protocol permits, that is
    // what arrives.
    //
    // Checked against a specific set rather than accepted outright, because
    // this client owns more than one window's worth of surfaces (GTK's dialogs,
    // its cursor surfaces) and "some surface of ours has focus" is not the same
    // claim as "the window the engine is in has focus".
    // Remembered unconditionally, because this can arrive before the window
    // exists to compare against. `wl_keyboard.enter` fires on a focus *change*,
    // so a client whose surface is registered while the compositor already
    // considers it focused gets exactly one of these and may get it early —
    // after which no further enter is ever sent, and a flag that missed it stays
    // false for the life of the process.
    //
    // That is the bug where a scripted launch could not walk: every key was
    // dropped by the gate in `keyboard_key`, permanently, because focus was
    // never observed rather than never held. Launching interactively hid it,
    // since clicking the window produces a fresh enter after the window is up.
    LAST_ENTERED_SURFACE.store(surface as usize, Ordering::Release);
    let Some(w) = current() else { return };
    // **Against GTK's *current* surface, not only the one captured at
    // start-up.** `parent_surface` is read once when the window is built and
    // never refreshed, and issue #31's reporter established that on Hyprland
    // the `enter` following a refocus names a different surface -- so the
    // pointer comparison failed, `KEYBOARD_FOCUSED` stayed false, and every
    // key after the first alt-tab was dropped by the gate in `keyboard_key`,
    // permanently, with the pointer and touch paths carrying on normally.
    // Relaunching was the only way back.
    //
    // Asking GDK for the surface each time costs one downcast on an event that
    // arrives a handful of times a session, and it is the honest question:
    // "is this the surface my window has now", rather than "is this the
    // surface my window had when it was created".
    //
    // Still a specific comparison and not `true`. The gate exists so that keys
    // aimed at another window never reach the game -- a `Ctrl+C` typed into a
    // terminal once appeared in Cordial's own trace -- and accepting any
    // surface would give that back to save a downcast.
    //
    // **The canvas is in the set, and that is the half that fixes Hyprland.**
    // The previous attempt added only GTK's live surface, on the theory that
    // GTK had recreated its toplevel -- and #31's trace rules that out
    // directly: `live` equals `parent` on the failing enter, and the surface
    // named is the canvas. Both are surfaces of the game window, so this does
    // not widen the gate to a dialog, a cursor surface or another client.
    // Found and fixed by the reporter of #31; this is their one-line change.
    let live = w.host.0.wl_surface();
    let ours = std::ptr::eq(surface, w.parent_surface)
        || std::ptr::eq(surface, w.surface)
        || live.is_some_and(|s| std::ptr::eq(surface, s));
    if ours {
        KEYBOARD_FOCUSED.store(true, Ordering::Release);
    }
    // **Say which surface, and whether it matched.**
    //
    // This gate is the difference between every key reaching the engine and
    // none of them doing so, and when it is shut there is nothing in the log
    // to say why. Two reports (#30, #31, both Hyprland) describe keys dying
    // permanently the moment another application takes focus and never coming
    // back -- exactly what a gate that fails to reopen looks like -- and
    // neither reporter could tell us whether the `enter` arrived at all or
    // arrived naming a surface this did not recognise. Those are different
    // bugs with different fixes and the log could not distinguish them.
    //
    // Not behind a trace flag. An enter or a leave is a handful of lines in a
    // whole session, and the case that needs them is the one where nobody
    // thought to turn tracing on.
    if ours && !std::ptr::eq(surface, w.parent_surface) {
        // Worth one line, and worth saying *which*: the two accepted
        // alternatives mean different things, and this message used to name
        // only one of them. The canvas is the Hyprland case from #31; GTK's
        // current surface differing from the captured one would mean the
        // toplevel had been recreated, which nothing has yet observed.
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

/// Settle a focus notification that arrived before the window did.
///
/// Called from the key path rather than the pump so that it costs nothing until
/// a key actually needs the answer, and so a client that never receives a key
/// never touches it.
fn reconcile_keyboard_focus() {
    if KEYBOARD_FOCUSED.load(Ordering::Acquire) {
        return;
    }
    let entered = LAST_ENTERED_SURFACE.load(Ordering::Acquire);
    if entered == 0 {
        return;
    }
    if let Some(w) = current() {
        // The same three-way comparison `keyboard_enter` makes, for the same
        // reason. Two places deciding "is this our surface" by different rules
        // is how one of them ends up wrong -- which this one was: until now it
        // checked `parent_surface` and GDK's live surface but not `w.surface`,
        // the canvas, which is exactly the surface #31 established Hyprland
        // names on a refocus. `keyboard_enter` picked that up when the window
        // already existed; this function only runs for the narrower case of an
        // `enter` that arrived before the window did, and it was still
        // comparing by the pre-#31 rule. Not the reported bug -- a window that
        // exists in time for `keyboard_enter` never reaches this path -- and
        // not reproduced, but there is no reason for the two checks to
        // disagree about what "ours" means.
        let live = w.host.0.wl_surface();
        if entered == w.parent_surface as usize
            || entered == w.surface as usize
            || live.is_some_and(|s| entered == s as usize)
        {
            KEYBOARD_FOCUSED.store(true, Ordering::Release);
        }
    }
}
/// Whether the compositor currently gives this surface keyboard focus.
///
/// `wl_keyboard.leave` was an empty stub, so Cordial kept processing every key
/// the seat delivered even after focus moved to another window — a `Ctrl+C`
/// typed into a terminal appeared in Cordial's own trace. That is a real
/// privacy problem and not merely a correctness one: a game client has no
/// business seeing keystrokes aimed at other applications, whatever it does
/// with them afterwards.
///
/// Wayland is not at fault here; the compositor sends `leave` precisely so a
/// client knows to stop. Cordial simply was not listening.
static KEYBOARD_FOCUSED: AtomicBool = AtomicBool::new(false);

/// Keys the compositor has told us are down and has not yet told us are up.
///
/// Exists so [`keyboard_leave`] can release them. See that function for the bug.
static HELD_KEYS: Mutex<Vec<u32>> = Mutex::new(Vec::new());

/// Whether to leave held keys pressed when the window loses focus.
///
/// **Off by default, because the default has to be the correct one**: a key the
/// compositor will never send a release for is a key the engine believes is
/// held for ever, and that is the WASD bug [`keyboard_leave`] describes.
///
/// It is a switch rather than a hard rule because the stranded-key behaviour is
/// load-bearing for somebody: holding W, alt-tabbing away and leaving a
/// character walking is how people AFK. Deleting that outright would fix a bug
/// by removing a feature, which is a poor trade when the two are the same
/// mechanism seen from different ends.
///
/// Read once and cached, in the same spirit as `branding::current` -- the
/// answer cannot change within a run and a per-keystroke `getenv` on the input
/// path would be a cost paid thousands of times for a value that never moves.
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
    // **Release everything still held, before anything else.**
    //
    // Wayland delivers `leave` and then simply stops sending key events -- the
    // compositor never sends the `release` for a key that was down when focus
    // moved away, because as far as it is concerned that key's story is no
    // longer ours to hear. So alt-tabbing mid-stride left the engine believing
    // W was still down for ever, and this is what a user reported as "alt-tab
    // to another window and only the WASD movement keys break": every other key
    // is pressed and released within one focus, so only the ones you hold while
    // switching away can strand.
    //
    // Reported as happening on Roblox's official client too, which is a reason
    // to fix it rather than to match it.
    //
    // The keys are collected and the lock dropped *before* dispatching, rather
    // than dispatching inside the loop under the lock. That is the same
    // discipline `AudioDevice::close` had to learn the hard way in c7215eb:
    // never hold one subsystem's lock while calling into another, because the
    // callee's threading is not yours to reason about.
    // Drained either way. If the keys are being deliberately left held, this
    // side must still forget them: the next `enter` starts a fresh focus, and
    // carrying the old list across would release, on some later alt-tab, a key
    // the user pressed in a different session entirely.
    let stranded: Vec<u32> = {
        let mut held = HELD_KEYS.lock().unwrap_or_else(|e| e.into_inner());
        std::mem::take(&mut *held)
    };
    if !stranded.is_empty() && !hold_keys_unfocused() {
        if let Some(w) = current() {
            for key in stranded {
                w.dispatch_key(key, false);
            }
        }
    }
    KEYBOARD_FOCUSED.store(false, Ordering::Release);
    tracing::debug!(target: "wayland", "keyboard leave; keys are gated until the next enter");
    // **And forget the surface `enter` named, or the gate above undoes
    // itself.** `reconcile_keyboard_focus` re-asserts focus from
    // `LAST_ENTERED_SURFACE` whenever `KEYBOARD_FOCUSED` is false — which is
    // exactly the state a `leave` has just produced — so the next thing to
    // call it set the flag straight back to true. `keyboard_key` calls it
    // before checking the gate, so the privacy fix the gate exists for was
    // defeated by its own reconciliation: a key delivered after focus moved
    // away re-armed the gate and was then processed.
    //
    // Found while wiring focus through to the engine: `focused()` reported
    // `Some(true)` on every tick of a run in which the window had been
    // minimised twenty seconds earlier and `GdkToplevelState` had long since
    // dropped `FOCUSED`. An `enter` that has been followed by a `leave` is not
    // an unsettled notification, and there is nothing left to reconcile.
    LAST_ENTERED_SURFACE.store(0, Ordering::Release);
    // A window that does not have focus has no business holding the cursor.
    // The compositor deactivates the lock by itself here — that is what
    // `unlocked` is for — but the *request* would survive, and with a
    // `persistent` lifetime it would be honoured again the moment focus came
    // back, even though by then nobody may be dragging anything. Dropping the
    // request is what makes alt-tab a way out rather than a pause.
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
    // Not ours to see. The seat can still deliver events around a focus
    // change; `KEYBOARD_FOCUSED` is what makes that harmless.
    //
    // Reconciled first, because "focus was never observed" and "focus is not
    // held" are different states and only the second should drop a key.
    reconcile_keyboard_focus();
    if !KEYBOARD_FOCUSED.load(Ordering::Acquire) {
        super::input::trace_gated_key(state == 1, key as i32);
        return;
    }
    if let Some(w) = current() {
        let pressed = state == 1;
        // Tracked so `keyboard_leave` can release whatever is still down. Kept
        // here rather than inferred from the engine's own state because the
        // engine has no interface to ask, and a key we never told it about is
        // not one it can strand.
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

// `repeat_info` — see `KeyboardListener`'s own comment on `PointerListener`
// for why this slot must exist; key-repeat cadence is not implemented, this
// file relies on whatever repeat the host's own input layer already applies
// before events reach `wl_keyboard.key`.
unsafe extern "C" fn keyboard_repeat_info(_data: *mut c_void, _kb: *mut c_void, _rate: i32, _delay: i32) {}

pub(super) static KEYBOARD_LISTENER: KeyboardListener = KeyboardListener {
    keymap: keyboard_keymap,
    enter: keyboard_enter,
    leave: keyboard_leave,
    key: keyboard_key,
    modifiers: keyboard_modifiers,
    repeat_info: keyboard_repeat_info,
};

impl WaylandWindow {
    /// Listen to the seat's keyboard, unless there is one already.
    ///
    /// Safe with the window already focused: the compositor answers with the
    /// keymap and then an `enter` for the surface that has focus.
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

    /// A physical key event from `wl_keyboard`. Composition (dead keys, CJK,
    /// autocorrect) never reaches here: a compositor with an active input
    /// method routes the keys it wants to compose with directly to that IME
    /// instead of delivering them to this client's `wl_keyboard` at all —
    /// that routing is the compositor's job, not something this module
    /// arbitrates — so a key that *does* arrive here is, by construction,
    /// one the IME either does not exist or chose not to consume. Treating
    /// it exactly like `window.rs`'s X11 `dispatch_key` — direct
    /// keysym-driven insert/backspace/delete/move — is therefore correct
    /// rather than a fallback that risks double-entry against
    /// `zwp_text_input_v3`'s own `commit_string`.
    // Linux evdev codes for the modifier keys, needed because a modifier's own
    // key event arrives before the compositor's `modifiers` describing it --
    // see `dispatch_key`'s correction.
    const KEY_LEFTCTRL: u32 = 29;
    const KEY_LEFTSHIFT: u32 = 42;
    const KEY_RIGHTSHIFT: u32 = 54;
    const KEY_LEFTALT: u32 = 56;
    const KEY_RIGHTCTRL: u32 = 97;
    const KEY_RIGHTALT: u32 = 100;
    const KEY_F11: u32 = 87;

    fn dispatch_key(&self, evdev_key: u32, down: bool) {
        // `xkb_keycode_t` is evdev's own code offset by 8 — XKB reserves the
        // low 8 for historical X11 reasons every xkbcommon consumer has to
        // replicate.
        let xkbcode = evdev_key + 8;

        let (keysym, unicode, text_len, text_buf, meta) = {
            let guard = self.xkb.lock().unwrap_or_else(|e| e.into_inner());
            let Some(xk) = guard.as_ref() else { return };
            // SAFETY: `xk.state` is live for as long as `guard` is held.
            let keysym = unsafe { (xk.xkb.state_key_get_one_sym)(xk.state, xkbcode) } as std::ffi::c_ulong;
            let mut text_buf = [0u8; 8];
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
            // itself, and this corrects that one case.**
            //
            // Wayland sends `key` and then `modifiers`, so when this runs for
            // Shift-down the compositor has not yet told us Shift is down.
            // Measured, a Ctrl+Alt+Shift chord as the engine saw it:
            //
            //     down CTRL  -> 0x0000   ctrl missing
            //     down ALT   -> 0x1000   alt missing
            //     down SHIFT -> 0x1002   shift missing
            //     up   SHIFT -> 0x1003   shift still set after release
            //
            // Every event one behind, in both directions. An ordinary key is
            // unaffected -- press F5 while Shift is held and the mask already
            // has Shift from the earlier `modifiers` -- which is why only
            // modifier keys appeared wrong in the trace.
            //
            // The fix is *not* `xkb_state_update_key`: the note beside
            // `state_update_mask`'s binding is right that re-deriving per
            // keystroke double-applies a toggle the server already accounted
            // for. This adjusts only the bit belonging to the key in hand, and
            // leaves xkb's own state to the compositor as before.
            let self_bit = match evdev_key {
                Self::KEY_LEFTSHIFT | Self::KEY_RIGHTSHIFT => super::input::META_SHIFT_ON,
                Self::KEY_LEFTCTRL | Self::KEY_RIGHTCTRL => super::input::META_CTRL_ON,
                Self::KEY_LEFTALT | Self::KEY_RIGHTALT => super::input::META_ALT_ON,
                _ => 0,
            };
            if self_bit != 0 {
                if down {
                    meta |= self_bit;
                } else {
                    meta &= !self_bit;
                }
            }
            let unicode = if n > 0 { text_buf[0] as i32 } else { 0 };
            (keysym, unicode, n.max(0) as usize, text_buf, meta)
        };

        // **Escape is not special here any more, and that is the point.** It
        // reaches the engine like any other key, Roblox opens its own menu and
        // drops its own cursor request, and the lock follows. Cordial used to
        // keep a suppression latch on this key; see `sync_pointer_lock` for the
        // measurement that showed it was duplicating a decision the engine
        // already makes, and why a client second-guessing the lock while it has
        // focus is the wrong shape.
        //
        // Shift while the right button is held is shift lock being engaged
        // mid-drag. Noted here so the release can tell that apart from a plain
        // camera drag -- see `shift_during_right_drag`.
        if down
            && matches!(evdev_key, Self::KEY_LEFTSHIFT | Self::KEY_RIGHTSHIFT)
            && self.pointer_buttons.load(Ordering::Relaxed) & super::input::BUTTON_SECONDARY != 0
        {
            LOCK.shift_pressed();
        }

        // This window has no GtkApplication accelerator group: the launcher's
        // `win.fullscreen` action can never receive a key pressed while the
        // game toplevel owns focus. Consume both halves so Roblox does not see
        // an unmatched function-key event, and let GTK's state notification
        // persist the choice in game-window.json.
        if evdev_key == Self::KEY_F11 {
            if down {
                self.host.0.set_fullscreen(!self.host.0.window().is_fullscreen());
            }
            return;
        }

        let handle = self.active_handle.load(Ordering::Relaxed);
        let now = self.now_ms();

        if super::input::trace_text() {
            // A length, not the character. See `input::trace_text_contents`.
            tracing::trace!(target: "input::text",
                "wayland key {} keysym={keysym:#x} text={} keycode={:?} focus={:?}",
                if down { "down" } else { "up" },
                super::input::redacted(
                    std::str::from_utf8(&text_buf[..text_len]).unwrap_or("")
                ),
                super::input::keysym_to_android(keysym),
                cordial_linker_sys::game_activity::focused_textbox(),
            );
        }

        // **`pass_key_event` is deliberately outside the `if let`.** It takes
        // the evdev code, which is always in hand, and needs nothing from the
        // Android table -- the comment below has said so for as long as the
        // call has existed, while the call itself sat inside a branch that
        // required a successful Android mapping anyway.
        //
        // The cost was the entire function row. `keysym_to_android` had no
        // entry for F1..F12, so every one of them took the `else` and reached
        // the engine through neither path. Reported as "combos work, just not
        // the function row", and two `CORDIAL_ANDROID_TRACE` captures contain
        // no F5 and no F11 at all. The `else` branch did say so on every press
        // -- `wayland: unmapped keysym` -- but it is a trace line, and the
        // greps that were run looked for `passKeyEvent`.
        //
        // **Enter is decided once, before either path.** While the editor
        // widget is on a box it is Android's `EditText` here, and an
        // `EditText` consumes the key: a multi-line box gets its newline from
        // GTK and a single-line one gets `nativeReturnPressedFromOnScreenKeyboard`
        // (see `connect_editor_activate`), and neither also hears a raw key.
        let enter_to_editor = super::input::editor_consumes_enter(down, evdev_key as i32);
        if let Some(keycode) = super::input::keysym_to_android(keysym) {
            if handle != 0 {
                if !enter_to_editor {
                    super::input::deliver_key(handle, down, keycode, evdev_key as i32, meta, 0, unicode, now, now);
                }
            } else {
                // **A mapped key with no handle went nowhere and said nothing.**
                //
                // The `else` below reports an unmapped keysym on every press,
                // but this arm -- mapped fine, no activity handle to deliver
                // to -- was silent, so a key that reached xkb, mapped
                // correctly, and was then dropped looked identical in every
                // log to a key that was never pressed. That is the shape this
                // codebase keeps paying for: not a wrong answer, an absent
                // one.
                //
                // Rate-limited to the first occurrence per key, because a held
                // movement key repeats and one stuck line per frame would bury
                // the thing it is trying to show.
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
                // **"Dropped before reaching the engine" was only half true.**
                // It is AGDK's `onKeyDownNative` that has nowhere to go;
                // `pass_key_event` below runs either way, and under
                // `--app-bridge`, which never has a handle, it is the only key
                // path there is. A user on that path read the old line as the
                // reason typing failed, when the key had in fact reached the
                // engine and been withheld from a focused box by design.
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

        if !down {
            return;
        }
        let Some(which) = cordial_linker_sys::game_activity::focused_textbox() else { return };

        // `CORDIAL_NO_TEXT_BUFFER=1` sends key events only and never text.
        //
        // Cordial keeping a shadow copy of a field Roblox owns is a design
        // error, not a feature: it is why an empty group cleared the box, why
        // characters land at the end of the string regardless of where the
        // caret actually is, and why the caret position is this side's guess
        // rather than the engine's fact. Editing a text field is the input
        // method's job on Android and the engine's job on desktop; it is not
        // the host shim's job in either case.
        //
        // The open question is whether Roblox's engine edits its own TextBox
        // from `nativePassKeyEvent` alone, as it does on desktop, in which case
        // the buffer can be deleted outright rather than repaired. This switch
        // is how that gets answered by running rather than by argument.
        if std::env::var_os("CORDIAL_NO_TEXT_BUFFER").is_some() {
            return;
        }

        // **The editor widget owns the text, so this path must not also edit
        // it.** A `gtk::Text` is placed on the focused box and given keyboard
        // focus, and GDK delivers these same keystrokes to it through its own
        // `wl_keyboard`. Cordial's is a *second* keyboard object on the same
        // seat -- see the `wayland` module doc -- so both clients see every key, and
        // inserting here as well would put every character in twice: once by
        // the widget, once by this buffer, and the engine would be told the
        // second.
        //
        // Returning here rather than earlier is deliberate. `pass_key_event`
        // above has already run, which is what suppresses text keys from
        // reaching the game while a box is focused; that behaviour is
        // unchanged. What stops is only this side's editing of a buffer that
        // is no longer the authority -- which is what the comment above wanted
        // and could not have until something else was willing to own it.
        //
        // **Enter is the editor's, as it is on Android -- and the engine's
        // answer to it comes back through its own callbacks.**
        //
        // The focused Roblox box is an `EditText` on a phone, and an
        // `EditText` consumes Enter: nothing downstream hears a key. On a
        // multi-line box it inserts "\n" into the text, the text is synced,
        // and whatever happens next (a chat script that sends on seeing the
        // newline and empties the box, or a box that simply keeps it) is the
        // engine's, delivered through `onLuaTextBoxChangedCallback` and
        // `input::apply_engine_text`. On a single-line box it is an editor
        // action: the final text is synced and
        // `nativeReturnPressedFromOnScreenKeyboard` tells the engine, which
        // decides whether the box loses focus (`hideKeyboard`) and whether its
        // text clears or stays -- see `connect_editor_activate`.
        //
        // So `editor_consumes_enter` above keeps the raw key from the engine
        // on both paths while a box is focused, and this module neither blurs a
        // box nor clears the editor on Enter itself.
        //
        // **An earlier version swallowed Return in the multi-line widget and
        // sent the engine the raw key instead, and that was the wrong
        // owner.** It fixed one symptom -- GTK's newline overwriting a chat
        // box the engine had just cleared -- by deciding in the host that a
        // multi-line box never keeps its newline, which is the engine's
        // decision per box, and it left single-line boxes with a key the
        // platform never sends them. The control for both is
        // `tools/text-input-e2e.py`'s section 15.
        //
        // What is INFERRED, because no signed-in run has held it: that the
        // engine acts on `nativeReturnPressedFromOnScreenKeyboard` the way it
        // acted on the raw key. A synthetic `fakefocus` box has no engine
        // behind it, so it can show that the call is made once and the key is
        // withheld; it cannot show what a chat box or a search box does next.
        //
        // **Escape and a click outside need no special case here either**, for
        // the same reason the comment above this function gives Escape: both
        // reach the engine as ordinary input (Escape through this same path,
        // an outside click through `dispatch_button`) and it is the engine's
        // `hideKeyboard`/focus-loss handling that decides whether the box
        // blurs.
        //
        // **`returnKeyType`/`manualFocusRelease` (`RawTextBoxInfo`'s slots 11
        // and 12) are read only to be traced, in `input::return_pressed`.** On
        // Android they pick the IME action button and say whether the game,
        // not the `EditText`, releases focus on it -- meaningless without a
        // soft keyboard to draw a button on, and Cordial supplies neither.
        if self.editor_owns_text() {
            return;
        }

        // Ctrl+V, and **below the guard above rather than before it**.
        //
        // See `window.rs` for why there is no engine call behind this and why
        // that is right: Cordial is the editor Android would have over the
        // surface, so a paste is an insert on this path rather than something
        // the engine asks for. `paste_into_engine` reads the host selection
        // through the same broker the copy direction uses.
        //
        // **It used to sit forty lines higher, above every guard, and that was
        // a bug of exactly the kind the guard's own comment describes.** GDK
        // delivers Ctrl+V to the `gtk::Text` too, which pastes natively; this
        // branch returned before `editor_owns_text` was ever consulted, so a
        // paste ran twice — once by the widget and once by this path — while
        // every ordinary character was correctly left to the widget alone.
        // Worse than doubled text: `paste_into_engine` pumps the GLib main
        // context for up to 400ms waiting on an async clipboard read, so the
        // two insertions interleave in an order nothing here controls.
        //
        // Below the guard it is what it was meant to be: the paste
        // implementation for the case where no widget owns the field.
        //
        // Note which cases those actually are, because the obvious guess is
        // wrong. `CORDIAL_NO_TEXT_BUFFER` returns *above* the guard, so that
        // switch now skips this too -- which is right, since it means "send
        // key events only and never text" and a paste is text. What is left
        // here is a Wayland session where the editor widget is not up, plus
        // the X11 path, which has its own copy of this branch in `window.rs`
        // for when its editor window is off (ADR-062).
        if super::input::is_paste_shortcut(keysym, meta) {
            if let Err(e) = super::clipboard::paste_into_engine(handle) {
                super::trace(format_args!("wayland: clipboard paste failed: {e}"));
            }
            return;
        }

        // If an input method is producing text for this session, it owns the
        // text and the keyboard must not also insert it — otherwise every
        // character an engine commits arrives twice. Editing keys still go
        // through: an IME consumes the characters it composes, not the arrows.
        let ime_owns_text = {
            let ime = self.ime.lock().unwrap_or_else(|e| e.into_inner());
            ime.ime_producing
        };

        let typed = std::str::from_utf8(&text_buf[..text_len]).unwrap_or("");
        // Same keysym set as `window.rs`'s X11 path — see its comment for why
        // these six are handled as edits rather than as text, and why an
        // unmapped keysym still falls through to `Edit::Insert` instead of
        // being dropped.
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
                let _ = cordial_linker_sys::game_activity::text_input(handle, &contents, caret, caret);
            }
            self.send_current_text(which);
            if handle != 0 {
                super::input::deliver_surface_redraw(handle);
            }
        }
    }
}
