//! X11 events, translated and handed to the engine: mouse and keyboard through
//! the AGDK `GameActivity` natives (`native/game_activity.cpp`). This must never
//! block: it runs inside `looper::pump`, so the drain calls `XNextEvent` only
//! after `XPending` has counted an event. See [`x11_pump_wakes`].

use std::ffi::{c_char, c_int, c_uint, c_ulong, c_void};
use std::sync::atomic::Ordering;
use std::sync::OnceLock;

use super::pointer_lock::LockStep;
use super::xlib::{XEventBuf, XInputEvent, Xlib, WINDOW_CLOSED};
use super::{Display, HostWindow};
// Shared with the Wayland backend, keysym table included, since X11 and XKB
// keysyms use the same numbering.
use crate::android::input::{
    self, deliver_key, deliver_mouse, deliver_mouse_button, deliver_surface_redraw, edit_text_buffer,
    keysym_to_android, pass_key_event, pass_mouse_button, pass_mouse_move, pass_text, report_keyboard_state, Caret,
    Edit, ACTION_HOVER_MOVE, ACTION_MOVE, BUTTON_BACK, BUTTON_FORWARD, BUTTON_PRIMARY, BUTTON_SECONDARY,
    BUTTON_TERTIARY, META_ALT_ON, META_CAPS_LOCK_ON, META_CTRL_ON, META_SHIFT_ON,
};
use crate::android::{clipboard, density_scale, set_screen_px, trace, x11_text};

// `*mut c_void` to match the `poll` declaration in `bionic`, or rustc warns
// `clashing_extern_declarations`.
unsafe extern "C" {
    fn poll(fds: *mut c_void, nfds: c_ulong, timeout_ms: c_int) -> c_int;
}

/// Buttons and timing carried across calls to `pump_input_events`, the way a
/// real `InputDevice` accumulates gesture state between individual X11 events.
pub(super) struct InputState {
    /// Android `MotionEvent.BUTTON_*` bits currently held down.
    pub(super) buttons: i32,
    /// `uptimeMillis()` of the button that started the current gesture, like
    /// Android's `downTime`: constant until all buttons are up.
    pub(super) down_time_ms: i64,
    pub(super) clock: std::time::Instant,
    /// Keys the engine has been told are down and not yet told are up, as
    /// (X keycode, Android keycode it was pressed as, if it has one). See the
    /// `FOCUS_OUT` arm.
    pub(super) held_keys: Vec<(i32, Option<i32>)>,
}

/// Record that the key at `x_keycode` went down or up, so a focus loss can
/// release what is still down. A held key is not held twice, and it is
/// identified by the physical keycode, because its keysym changes under a
/// modifier or layout switch. Returns the Android keycode it was pressed as,
/// which its release must name, or `android` for a key not already held.
pub(super) fn track_held_key(
    held: &mut Vec<(i32, Option<i32>)>,
    down: bool,
    x_keycode: i32,
    android: Option<i32>,
) -> Option<i32> {
    match held.iter().position(|k| k.0 == x_keycode) {
        Some(i) if !down => held.remove(i).1,
        Some(i) => held[i].1,
        None => {
            if down {
                held.push((x_keycode, android));
            }
            android
        }
    }
}

/// Whether a KeyRelease is half of a server-generated auto-repeat: without
/// detectable auto-repeat, each repeat is a release and a press with the same
/// timestamp and key, which a real tap cannot be.
///
/// `next` is the event after the release, `(type, time, keycode)`, or `None`
/// when the queue is empty, in which case the release is real, because a
/// repeat's press is written to the connection with it.
pub(super) fn is_autorepeat_pair(release: (c_ulong, c_uint), next: Option<(c_int, c_ulong, c_uint)>) -> bool {
    matches!(next, Some((KEY_PRESS, time, key)) if time == release.0 && key == release.1)
}

/// Whether this press is a repeat of a key the engine already holds, which is
/// not forwarded as a second press (Wayland only ever sends one). The text path
/// still sees every repeat, so holding a letter types it again.
pub(super) fn is_key_repeat(held: &[(i32, Option<i32>)], down: bool, x_keycode: i32) -> bool {
    down && held.iter().any(|k| k.0 == x_keycode)
}

/// Whether the server now reports a held key as presses alone.
///
/// # Safety
/// `display` is open.
pub(super) unsafe fn use_detectable_autorepeat(xlib: &Xlib, display: Display) -> bool {
    // Without this a held key arrives as a release and a press per repeat, each
    // release restarting a hold-to-interact prompt. Per connection.
    // `CORDIAL_X11_NO_DETECTABLE_AUTOREPEAT=1` declines it, to exercise the
    // pairing fallback.
    let declined = std::env::var_os("CORDIAL_X11_NO_DETECTABLE_AUTOREPEAT").is_some();
    let in_use = match xlib.detectable_autorepeat {
        Some(set) if !declined => {
            let mut supported: c_int = 0;
            // SAFETY: `display` is open and `supported` is a live out-pointer.
            unsafe { set(display, 1, &mut supported) };
            supported != 0
        }
        _ => false,
    };
    if !in_use {
        tracing::debug!(
            target: "window",
            "X11: detectable auto-repeat is not in use; pairing a release with the \
             press that follows it instead, so a held key is not read as many taps"
        );
    }
    in_use
}

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}

// X11 event `type` values, from X.h.
pub(super) const KEY_PRESS: c_int = 2;

pub(super) const KEY_RELEASE: c_int = 3;

pub(super) const MOTION_NOTIFY: c_int = 6;

pub(super) const FOCUS_OUT: c_int = 10;

const BUTTON_PRESS: c_int = 4;

const BUTTON_RELEASE: c_int = 5;

const EXPOSE: c_int = 12;

const CONFIGURE_NOTIFY: c_int = 22;

pub(super) const CLIENT_MESSAGE: c_int = 33;

/// Whether the X11 pump should drain the queue this tick. An idle socket does
/// not mean an empty queue (#167, ADR-028): libX11 batch-reads it, and Mesa's
/// Vulkan WSI reads it through xcb, so events sit client-side. `XPending` counts
/// them, `XQLength` does not. `CORDIAL_X11_DRAIN=0` restores the socket check.
pub(super) fn x11_pump_wakes(ready: c_int, queued: c_int, queue_drain: bool) -> bool {
    ready > 0 || (queue_drain && queued > 0)
}

/// Whether the pump may count libX11's client-side queue when `poll` says the
/// connection is idle. Read once, like the switches in `input`. See
/// [`x11_pump_wakes`].
fn x11_queue_drain_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var_os("CORDIAL_X11_DRAIN").is_some_and(|v| v == "0"))
}

// X11 modifier bits (X.h) actually consulted below.
pub(super) const SHIFT_MASK: c_uint = 1 << 0;

const LOCK_MASK: c_uint = 1 << 1;
const CONTROL_MASK: c_uint = 1 << 2;

const MOD1_MASK: c_uint = 1 << 3;
fn android_meta_state(x11_state: c_uint) -> i32 {
    let mut m = 0;
    if x11_state & SHIFT_MASK != 0 {
        m |= META_SHIFT_ON;
    }
    if x11_state & CONTROL_MASK != 0 {
        m |= META_CTRL_ON;
    }
    if x11_state & MOD1_MASK != 0 {
        m |= META_ALT_ON;
    }
    if x11_state & LOCK_MASK != 0 {
        m |= META_CAPS_LOCK_ON;
    }
    m
}

/// X11 numbers buttons 1/2/3 left/middle/right, but Android puts secondary
/// (right) before tertiary. 8/9 are back/forward. 4-7 are the wheel, handled by
/// [`x11_button_to_wheel`], and must not fall through to here.
pub(super) fn x11_button_to_android(button: c_uint) -> Option<i32> {
    match button {
        1 => Some(BUTTON_PRIMARY),
        2 => Some(BUTTON_TERTIARY),
        3 => Some(BUTTON_SECONDARY),
        8 => Some(BUTTON_BACK),
        9 => Some(BUTTON_FORWARD),
        _ => None,
    }
}

/// X11's wheel: pseudo-buttons 4-7 (up, down, left, right), a press and release
/// per detent. Returns `(hscroll, vscroll)` in detents with Android's signs, the
/// unit [`input::wheel`] takes.
pub(super) fn x11_button_to_wheel(button: c_uint) -> Option<(f32, f32)> {
    match button {
        4 => Some((0.0, 1.0)),
        5 => Some((0.0, -1.0)),
        6 => Some((-1.0, 0.0)),
        7 => Some((1.0, 0.0)),
        _ => None,
    }
}

const POLLIN: i16 = 0x001;

/// Whether an `Expose` is the last of its batch (`count` is how many follow).
pub(super) fn is_final_expose(count: c_int) -> bool {
    count == 0
}

impl HostWindow {
    fn now_ms(&self) -> i64 {
        let state = self.input.lock().unwrap_or_else(|e| e.into_inner());
        state.clock.elapsed().as_millis() as i64
    }

    fn dispatch_button(&self, handle: i64, ev: &XInputEvent, press: bool) {
        // The wheel first: it sends a press and a release per detent, and
        // sending both would scroll twice.
        if let Some((hscroll, vscroll)) = x11_button_to_wheel(ev.detail) {
            if press {
                let now = self.now_ms();
                input::wheel(handle, ev.x as f32, ev.y as f32, hscroll, vscroll, now);
            }
            return;
        }
        let Some(android_button) = x11_button_to_android(ev.detail) else {
            return;
        };
        let (x, y) = (ev.x as f32, ev.y as f32);

        let mut state = self.input.lock().unwrap_or_else(|e| e.into_inner());
        let now = state.clock.elapsed().as_millis() as i64;

        let before = state.buttons;
        if press {
            if before == 0 {
                state.down_time_ms = now;
            }
            state.buttons |= android_button;
        } else {
            state.buttons &= !android_button;
        }
        let down_time = state.down_time_ms;
        drop(state);
        // Real Android mouse input delivers `ACTION_DOWN` for the first button
        // only, `ACTION_BUTTON_PRESS` for each, and `ACTION_UP` when the last
        // comes up. See `mouse_button_events`.
        deliver_mouse_button(handle, press, before, android_button, x, y, now, down_time);

        // The interface's own input path as well as AGDK's, for every button: a
        // right drag turns the camera.
        pass_mouse_button(x, y, press, android_button);
    }

    fn dispatch_motion(&self, handle: i64, ev: &XInputEvent) {
        {
            let mut state = self.pointer_lock.lock().unwrap_or_else(|e| e.into_inner());

            if state.locked {
                let centre = state.centre;

                let (dx, dy) = match state.locked_motion((ev.x, ev.y)) {
                    LockStep::Echo => return,
                    LockStep::Real(dx, dy) => (dx, dy),
                };
                let (cx, cy) = centre;

                // The absolute position stays the capture centre, but Roblox
                // still sees the same MotionEvent sequence as unlocked.
                let input = self.input.lock().unwrap_or_else(|e| e.into_inner());

                let buttons = input.buttons;
                let down_time = input.down_time_ms;
                let now = input.clock.elapsed().as_millis() as i64;
                drop(input);

                let action = if buttons != 0 { ACTION_MOVE } else { ACTION_HOVER_MOVE };

                deliver_mouse(handle, action, cx as f32, cy as f32, buttons, 0, now, down_time);

                // The relative delta is still delivered through Roblox's
                // NativeInputInterface path for camera rotation.
                if dx != 0 || dy != 0 {
                    drop(state);

                    if input::trace_mouse() {
                        tracing::trace!(target: "input::mouse",
                            "X11 pointer lock: motion at ({}, {}) -> delta ({dx}, {dy}), re-warping to ({cx}, {cy})",
                            ev.x, ev.y
                        );
                    }

                    // A pixel here is about one count of the mouse whatever the
                    // desktop's scale, unlike Wayland's motion, which grows with
                    // it. Undo the division by density on the way out, or the
                    // camera turns half as fast at 200%.
                    let [dx, dy] = [dx, dy].map(|v| v as f32 * density_scale());
                    input::pass_mouse_move_delta(cx as f32, cy as f32, dx, dy);

                    let mut state = self.pointer_lock.lock().unwrap_or_else(|e| e.into_inner());

                    state.ignore_next_warp = true;
                    drop(state);

                    // SAFETY: the display and window live for the process.
                    unsafe {
                        (self.xlib.warp_pointer)(self.display, 0, self.window, 0, 0, 0, 0, cx, cy);
                        (self.xlib.flush)(self.display);
                    }
                }

                return;
            }
        }

        let (x, y) = (ev.x as f32, ev.y as f32);
        let state = self.input.lock().unwrap_or_else(|e| e.into_inner());
        let now = state.clock.elapsed().as_millis() as i64;
        let (buttons, down_time) = (state.buttons, state.down_time_ms);
        drop(state);
        // A held button makes this a drag (ACTION_MOVE, same down_time),
        // otherwise it is a hover.
        let action = if buttons != 0 { ACTION_MOVE } else { ACTION_HOVER_MOVE };
        deliver_mouse(handle, action, x, y, buttons, 0, now, down_time);
        // And the path the interface reads. Both are driven: AGDK's contract is
        // real and the engine consumes it, it is simply not what hit-tests the
        // Lua UI.
        pass_mouse_move(x, y);
    }

    /// Whether this KeyRelease is the first half of an unmarked auto-repeat.
    /// Only when detectable auto-repeat was refused, and only after `pending` has
    /// said another event is queued, so `XPeekEvent` cannot block.
    fn release_is_autorepeat(&self, buf: &XEventBuf) -> bool {
        if self.detectable_autorepeat {
            return false;
        }
        // SAFETY: `XPending` only reads the connection's own queue.
        if unsafe { (self.xlib.pending)(self.display) } <= 0 {
            return false;
        }
        let mut peek = XEventBuf::new();
        // SAFETY: an event is queued, so this returns at once; `peek` is
        // larger than every concrete event struct in the `XEvent` union.
        unsafe { (self.xlib.peek_event)(self.display, peek.as_mut_ptr()) };
        let (release, next) = (buf.input(), peek.input());
        is_autorepeat_pair((release.time, release.detail), Some((peek.kind(), next.time, next.detail)))
    }

    /// A key the editor window received that the engine must also hear. Returns
    /// whether it was consumed, so the editor does not act on it.
    ///
    /// The editor holds X focus while a box is focused. Escape (which reaches the
    /// engine's `hideKeyboard`) and F11 (this backend's own fullscreen) cannot
    /// wait for the box to blur; everything else stays with the widget, as
    /// Android's `EditText` consumes it.
    ///
    /// `keyval` is a keysym and `keycode` an X keycode, as GDK's X11 backend
    /// reports them; `state` has the modifier bits of an X event.
    pub fn forward_editor_key(&self, keyval: u32, keycode: u32, state: u32, down: bool) -> bool {
        let meta = android_meta_state(state);
        if keyval == 0xffc8 {
            if down {
                self.set_fullscreen(!self.is_fullscreen());
            }
            return true;
        }
        if keyval == 0xff1b {
            let now = self.now_ms();
            let handle = x11_text::active_handle();
            if let Some(android) = keysym_to_android(keyval as c_ulong)
                && handle != 0
            {
                deliver_key(handle, down, android, keycode as i32, meta, 0, 0, now, now);
            }
            pass_key_event(down, keycode as i32 - 8, meta);
        }
        false
    }

    fn dispatch_key(&self, handle: i64, buf: &mut XEventBuf, down: bool) {
        let mut keysym: c_ulong = 0;
        let mut text = [0u8; 8];
        // SAFETY: `buf` holds the XKeyEvent `XNextEvent` just filled, laid out as
        // `XInputEvent` (documented Xlib behaviour). A null compose-status
        // argument is documented to skip compose processing.
        let n = unsafe {
            (self.xlib.lookup_string)(
                buf.as_mut_ptr(),
                text.as_mut_ptr() as *mut c_char,
                text.len() as c_int,
                &mut keysym,
                std::ptr::null_mut(),
            )
        };
        let ev = buf.input();
        let fallback = keysym_text_fallback(n, ev.state, keysym);
        let mut fallback_buf = [0u8; 4];
        let typed_text: &str = match fallback {
            Some(ch) => ch.encode_utf8(&mut fallback_buf),
            None => std::str::from_utf8(&text[..n.max(0) as usize]).unwrap_or(""),
        };
        let unicode = match fallback {
            Some(ch) => ch as i32,
            None if n > 0 => text[0] as i32,
            None => 0,
        };
        let meta = android_meta_state(ev.state);
        let now = self.now_ms();

        // XK_F11. Like the Wayland game window, this backend is not the GTK
        // launcher and therefore cannot inherit its `win.fullscreen` action.
        if keysym == 0xffc8 {
            if down {
                self.set_fullscreen(!self.is_fullscreen());
            }
            return;
        }

        if input::trace_text() {
            // `text=` is a length unless `CORDIAL_TRACE_TEXT_SHOW_PASSWORDS=1`:
            // one character at a time is still a password, printed slowly.
            tracing::trace!(target: "input::text",
                "key {} keysym={keysym:#x} text={} keycode={:?} focus={:?}",
                if down { "down" } else { "up" },
                input::redacted(typed_text),
                keysym_to_android(keysym),
                cordial_native::game_activity::focused_textbox(),
            );
        }

        // Per-key downTime is not tracked: both fields are the current time.
        // `deliver_key` wants an Android keycode, which not every keysym has
        // (shifted symbols, non-Latin letters, numpad), and `pass_key_event`
        // only the evdev code, so every key reaches it. Neither may `return`, or
        // the text path below would drop the character.
        let x_keycode = ev.detail as i32;
        let mapped = keysym_to_android(keysym);
        if mapped.is_none() {
            trace(format_args!("unmapped X11 keysym {keysym:#x}"));
        }
        let (repeat, keycode) = {
            let mut input = self.input.lock().unwrap_or_else(|e| e.into_inner());
            let repeat = is_key_repeat(&input.held_keys, down, x_keycode);
            (repeat, track_held_key(&mut input.held_keys, down, x_keycode, mapped))
        };
        // A repeat of a key the engine already holds is not a second press.
        // See `is_key_repeat`; the text path below still runs for it.
        if !repeat {
            if let Some(keycode) = keycode {
                deliver_key(handle, down, keycode, x_keycode, meta, 0, unicode, now, now);
            }
            // The evdev code, not the Android keycode. X11 keycodes are evdev
            // offset by 8 -- XKB reserves the low 8 for historical reasons every
            // consumer has to undo. See `pass_key_event`.
            pass_key_event(down, x_keycode - 8, meta);
        }

        // The text path: Android text fields are edited by state, so the key
        // alone leaves the box empty. Key-down only, or the state goes twice.
        if down {
            // Only with a box focused (`showKeyboard`): text sent to handle 0 is
            // silently dropped.
            let Some(which) = cordial_native::game_activity::focused_textbox() else {
                return;
            };
            // The editor window owns the text while it holds the keyboard. A key
            // that arrives anyway must not also be inserted here, or every
            // character goes in twice.
            if x11_text::owns_keyboard() {
                return;
            }
            // Ctrl+V, before anything reads the character. No engine call is
            // involved: on Android the `EditText` handles paste and the engine
            // only sees text arrive, so this is an insert on the same path.
            if input::is_paste_shortcut(keysym, meta) {
                if let Err(e) = clipboard::paste_into_engine(handle) {
                    trace(format_args!("clipboard paste failed: {e}"));
                }
                return;
            }
            let typed = typed_text;
            // Editing keys, before text: an IME consumes these itself rather
            // than committing them, and `XLookupString` reports nothing for
            // them anyway. Keysyms from keysymdef.h.
            let edit = match keysym {
                0xff08 => Edit::Backspace,          // XK_BackSpace
                0xffff => Edit::Delete,             // XK_Delete
                0xff51 => Edit::Move(Caret::Left),  // XK_Left
                0xff53 => Edit::Move(Caret::Right), // XK_Right
                0xff50 => Edit::Move(Caret::Home),  // XK_Home
                0xff57 => Edit::Move(Caret::End),   // XK_End
                _ => Edit::Insert(typed),
            };
            if let Some((contents, caret)) = edit_text_buffer(edit) {
                // AGDK's GameTextInput path, and Roblox's own. Both are driven
                // for the same reason as the mouse: the first is the documented
                // contract, the second is what the interface reads.
                let _ = cordial_native::game_activity::text_input(handle, &contents, caret, caret);
                pass_text(which, &contents, caret);
                deliver_surface_redraw(handle);
            }
        }
    }

    /// Drain and deliver whatever X11 input is already queued, then return.
    /// See the module comment for why this never blocks.
    pub(super) fn pump_input_events(&self, handle: i64) {
        self.sync_pointer_lock();

        // GTK first: a keystroke in the editor arrives on GTK's connection and
        // becomes an edit here. Ahead of the early return so an idle pump runs it.
        x11_text::pump(handle);

        // Before draining input: if the engine has opened or closed an editor
        // since last time, acknowledge it. Cheap — an atomic load and a
        // comparison unless something actually changed.
        if input::keyboard_report_enabled() {
            let (gw, gh, _) = self.geometry();
            report_keyboard_state((gw, gh));
        }

        let mut pfd = PollFd { fd: self.conn_fd, events: POLLIN, revents: 0 };
        // SAFETY: `pfd` is a live array of length 1; a 0ms timeout makes this a
        // pure non-blocking check.
        let ready = unsafe { poll(&mut pfd as *mut PollFd as *mut c_void, 1, 0) };
        let queue_drain = x11_queue_drain_enabled();
        let queued = if ready <= 0 && queue_drain {
            // SAFETY: `self.display` is open and `pending` is a resolved
            // `XPending`; whether that can block on an empty queue is argued
            // in [`x11_pump_wakes`] (#167).
            unsafe { (self.xlib.pending)(self.display) }
        } else {
            0
        };
        if !x11_pump_wakes(ready, queued, queue_drain) {
            return;
        }

        // Bounded so a burst of queued motion events cannot turn one drain
        // call into unbounded work inside the render loop's own timing
        // budget.
        const MAX_EVENTS_PER_DRAIN: usize = 64;
        for _ in 0..MAX_EVENTS_PER_DRAIN {
            // SAFETY: `self.display` is open; reached only after `poll` above
            // found the connection readable (or a previous iteration left
            // events already queued client-side).
            if unsafe { (self.xlib.pending)(self.display) } <= 0 {
                break;
            }
            let mut buf = XEventBuf::new();
            // SAFETY: 256 bytes covers every concrete event struct in the
            // `XEvent` union on every platform Xlib ships for; `buf` is live
            // for the call.
            unsafe { (self.xlib.next_event)(self.display, buf.as_mut_ptr()) };
            let event_type = buf.kind();

            match event_type {
                BUTTON_PRESS | BUTTON_RELEASE => {
                    self.dispatch_button(handle, buf.input(), event_type == BUTTON_PRESS);
                }
                MOTION_NOTIFY => {
                    self.dispatch_motion(handle, buf.input());
                }
                KEY_PRESS | KEY_RELEASE => {
                    if event_type == KEY_RELEASE && self.release_is_autorepeat(&buf) {
                        continue;
                    }
                    self.dispatch_key(handle, &mut buf, event_type == KEY_PRESS);
                }
                FOCUS_OUT => {
                    // A media key must not drop the camera lock or a held button.
                    let pointer_stays = buf.is_keyboard_grab();
                    if !pointer_stays {
                        self.release_pointer_lock();
                    }

                    let stranded = {
                        let mut state = self.input.lock().unwrap_or_else(|e| e.into_inner());
                        if !pointer_stays {
                            state.buttons = 0;
                        }
                        std::mem::take(&mut state.held_keys)
                    };

                    // Release every key the engine still thinks is down: X sends
                    // keys only to the focused client, so a release elsewhere
                    // never arrives (#41). `INFERRED` that this is the whole of
                    // #41's second symptom; releasing a key that is up is
                    // harmless.
                    if !stranded.is_empty() {
                        let now = self.now_ms();
                        for (x_keycode, keycode) in stranded {
                            if let Some(keycode) = keycode {
                                deliver_key(handle, false, keycode, x_keycode, 0, 0, 0, now, now);
                            }
                            pass_key_event(false, x_keycode - 8, 0);
                        }
                        if input::trace_mouse() || input::trace_text() {
                            tracing::trace!(target: "input::text", "X11 focus out: released keys still held");
                        }
                    }
                }
                EXPOSE => {
                    if is_final_expose(buf.expose().count) {
                        deliver_surface_redraw(handle);
                    }
                }
                CONFIGURE_NOTIFY => {
                    let ev = buf.configure();
                    self.dispatch_configure(handle, ev.width, ev.height);
                }
                CLIENT_MESSAGE => {
                    // `WM_DELETE_WINDOW` arrives as a ClientMessage whose
                    // `message_type` is WM_PROTOCOLS and whose first data word
                    // is the delete atom.
                    let (message_type, protocol) = buf.client_message_head();
                    if message_type == self.wm_protocols && protocol == self.wm_delete_window {
                        // Recorded, not acted on: the pump reads it and
                        // `CORDIAL_NO_CLOSE_EXIT` decides whether it ends the
                        // run, the same as a Wayland close.
                        if !WINDOW_CLOSED.swap(true, Ordering::AcqRel) {
                            tracing::info!(target: "window", "X11: the window manager asked the window to close");
                        }
                    }
                }
                _ => {}
            }
        }

        self.sync_pointer_lock();
    }

    /// The window changed size. Returns early unless the size actually changed:
    /// X sends `ConfigureNotify` for moves too, and a resize drag streams them.
    ///
    /// `config::set_screen` is called so that `AConfiguration`'s dp size keeps
    /// agreeing with the surface (`docs/analysis/platform-identity.md`).
    /// `DisplayMetrics` still says 1280x720 at density 1.0: the engine reads it
    /// once, inside `initializeNativeCode`, before `set_display_size` reaches it
    /// (`docs/analysis/log-platform.md`). `INFERRED` that either contradiction
    /// affects the camera.
    fn dispatch_configure(&self, handle: i64, width: i32, height: i32) {
        if width <= 0 || height <= 0 {
            return;
        }
        let format = {
            let mut g = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
            if g.width == width && g.height == height {
                return;
            }
            g.width = width;
            g.height = height;
            g.format
        };
        set_screen_px(width, height);
        if let Err(e) = cordial_native::game_activity::surface_resized(handle, format, width, height) {
            trace(format_args!("surface resize failed: {e}"));
        }
    }
}

/// The character a key typed when `XLookupString`, which only produces Latin-1,
/// returned nothing (a Cyrillic layout, say). Never over bytes Xlib produced,
/// and never under Control or Alt, or Ctrl+A inserts an `a`.
pub(super) fn keysym_text_fallback(lookup_len: c_int, x11_state: c_uint, keysym: c_ulong) -> Option<char> {
    const CONTROL_MASK: c_uint = 1 << 2;
    const MOD1_MASK: c_uint = 1 << 3;
    if lookup_len > 0 || x11_state & (CONTROL_MASK | MOD1_MASK) != 0 {
        return None;
    }
    input::keysym_to_char(keysym).filter(|c| !c.is_control())
}
