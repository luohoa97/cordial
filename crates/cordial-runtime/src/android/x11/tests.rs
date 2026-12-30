use super::events::{
    is_autorepeat_pair, is_final_expose, is_key_repeat, keysym_text_fallback, track_held_key, x11_button_to_android,
    x11_button_to_wheel, x11_pump_wakes, CLIENT_MESSAGE, FOCUS_OUT, KEY_PRESS, KEY_RELEASE, MOTION_NOTIFY, SHIFT_MASK,
};
use super::placement::INPUT_EVENT_MASK;
use super::pointer_lock::{pointer_lock_decision, LockStep};
use super::xlib::WM_RES_CLASS;
use super::*;
use crate::android::input::{BUTTON_BACK, BUTTON_FORWARD, BUTTON_PRIMARY, BUTTON_SECONDARY};
use std::ffi::c_uint;

#[test]
fn xft_dpi_is_a_scale_and_never_shrinks_the_interface() {
    assert_eq!(scale_from_xft_dpi("96"), Some(1.0));
    assert_eq!(scale_from_xft_dpi(" 192\n"), Some(2.0));
    assert_eq!(scale_from_xft_dpi("120.0"), Some(1.25));
    assert_eq!(scale_from_xft_dpi("75"), Some(1.0));
    for bad in ["", "0", "-96", "nan", "inf", "large"] {
        assert_eq!(scale_from_xft_dpi(bad), None, "{bad:?}");
    }
}

#[test]
fn a_scaled_window_keeps_its_logical_size_and_fits_the_monitor() {
    let hd = (1280, 720);
    assert_eq!(scaled_size(hd, 2.0, Some((3840, 2160))), (2560, 1440));
    // 1920x1080 at 150% is 1280x720 logical, so the panel allowance applies.
    assert_eq!(scaled_size(hd, 1.5, Some((1920, 1080))), (1776, 936));
    assert_eq!(scaled_size(hd, 2.0, None), (2560, 1440));
    // Unscaled is as it always was, even on a monitor too small for it.
    assert_eq!(scaled_size(hd, 1.0, Some((1024, 768))), (1280, 720));
}

#[test]
fn an_event_buffer_reads_back_what_xlib_lays_out() {
    // Offsets from Xlib.h on a 64-bit host, written as Xlib would.
    let mut e = XEventBuf::new();
    e.put(0, KEY_PRESS.to_ne_bytes());
    e.put(56, (5_000 as c_ulong).to_ne_bytes()); // time
    e.put(64, (-3 as c_int).to_ne_bytes()); // x
    e.put(80, SHIFT_MASK.to_ne_bytes()); // state
    e.put(84, (26 as c_uint).to_ne_bytes()); // keycode
    let ev = e.input();
    assert_eq!((e.kind(), ev.type_, ev.time, ev.x), (KEY_PRESS, KEY_PRESS, 5_000, -3));
    assert_eq!((ev.state, ev.detail), (SHIFT_MASK, 26));

    let mut e = XEventBuf::new();
    e.put(56, (7 as c_int).to_ne_bytes()); // XExposeEvent.count
    assert_eq!(e.expose().count, 7);

    let mut e = XEventBuf::new();
    e.put(56, (1280 as c_int).to_ne_bytes()); // XConfigureEvent.width
    e.put(60, (720 as c_int).to_ne_bytes());
    assert_eq!((e.configure().width, e.configure().height), (1280, 720));

    let e = XEventBuf::client_message(std::ptr::null_mut(), 9, 40, [41, 0, 0, 0, 0]);
    assert_eq!((e.kind(), e.client_message_head()), (CLIENT_MESSAGE, (40, 41)));
}

#[test]
fn held_keys_are_tracked_once_and_dropped_on_release() {
    let mut held = Vec::new();
    track_held_key(&mut held, true, 25, Some(51));
    track_held_key(&mut held, true, 25, Some(51)); // auto-repeat
    track_held_key(&mut held, true, 39, Some(47));
    assert_eq!(held, vec![(25, Some(51)), (39, Some(47))]);
    track_held_key(&mut held, false, 25, Some(51));
    assert_eq!(held, vec![(39, Some(47))], "only the key that came up is forgotten");
    track_held_key(&mut held, false, 99, None); // release for a key never seen
    assert_eq!(held, vec![(39, Some(47))]);
}

#[test]
fn a_keysym_that_changes_while_a_key_is_held_does_not_strand_it() {
    // 1 down, Shift down, 1 up: the release reads `!`, which has no Android
    // keycode, and still has to release what was pressed.
    let mut held = Vec::new();
    assert_eq!(track_held_key(&mut held, true, 10, Some(8)), Some(8));
    assert_eq!(track_held_key(&mut held, false, 10, None), Some(8));
    assert!(held.is_empty());
    // And the other way round: pressed as `!`, released as 1.
    assert_eq!(track_held_key(&mut held, true, 10, None), None);
    assert_eq!(held, vec![(10, None)], "an unmapped key is held too, for FOCUS_OUT");
    assert!(is_key_repeat(&held, true, 10));
    assert_eq!(track_held_key(&mut held, false, 10, Some(8)), None);
    assert!(held.is_empty());
}

#[test]
fn a_release_followed_by_its_own_press_is_an_autorepeat_not_a_release() {
    // #106: without detectable auto-repeat the server writes a held key as
    // a release and a press with one timestamp. Forwarding the release
    // restarts a hold-to-interact bar every repeat.
    assert!(is_autorepeat_pair((5_000, 26), Some((KEY_PRESS, 5_000, 26))));
    // A person tapping E twice cannot share a millisecond with themselves.
    assert!(!is_autorepeat_pair((5_000, 26), Some((KEY_PRESS, 5_090, 26))));
    // Another key pressed in the same millisecond is not this key repeating.
    assert!(!is_autorepeat_pair((5_000, 26), Some((KEY_PRESS, 5_000, 25))));
    // Something other than a press next, or nothing queued at all: real.
    assert!(!is_autorepeat_pair((5_000, 26), Some((KEY_RELEASE, 5_000, 26))));
    assert!(!is_autorepeat_pair((5_000, 26), Some((MOTION_NOTIFY, 5_000, 26))));
    assert!(!is_autorepeat_pair((5_000, 26), None));
}

#[test]
fn only_a_press_of_a_key_already_held_is_a_repeat() {
    let held = vec![(25, Some(51))];
    assert!(is_key_repeat(&held, true, 25), "the second press of a held key");
    assert!(!is_key_repeat(&held, true, 39), "a different key is a fresh press");
    assert!(!is_key_repeat(&held, false, 25), "a release is never a repeat");
    assert!(!is_key_repeat(&[], true, 25), "the first press is never a repeat");
}

#[test]
fn an_idle_socket_does_not_strand_queued_events() {
    // #167: `poll` reports nothing while events sit in libX11's
    // client-side queue; the pump must still drain for them.
    assert!(x11_pump_wakes(0, 3, true), "stranded events wake the pump");
    // EAGAIN counts as idle, the same as 0.
    assert!(x11_pump_wakes(-1, 1, true));
    // The off switch restores the old socket-only behaviour exactly.
    assert!(!x11_pump_wakes(0, 3, false), "CORDIAL_X11_DRAIN=0");
    // Nothing queued anywhere: return, as before.
    assert!(!x11_pump_wakes(0, 0, true));
    // A readable socket drains regardless of the count or the switch.
    assert!(x11_pump_wakes(1, 0, false));
    assert!(x11_pump_wakes(1, 0, true));
}

#[test]
fn a_keysym_only_supplies_text_that_xlib_could_not() {
    // Cyrillic_a on a Russian layout: no Latin-1 bytes, no modifiers.
    assert_eq!(keysym_text_fallback(0, 0, 0x06c1), Some('а'));
    // Shift is how capitals are typed and must not suppress them.
    assert_eq!(keysym_text_fallback(0, 1, 0x06e1), Some('А'));
    // Bytes from Xlib always win, including for a plain Latin letter.
    assert_eq!(keysym_text_fallback(1, 0, 0x0061), None);
    // Ctrl+A / Ctrl+C and Alt+letter: the keysym is the letter, but no
    // letter was typed.
    assert_eq!(keysym_text_fallback(0, 1 << 2, 0x0061), None);
    assert_eq!(keysym_text_fallback(0, 1 << 2, 0x0063), None);
    assert_eq!(keysym_text_fallback(0, 1 << 3, 0x06c1), None);
    // An editing key has no character to offer.
    assert_eq!(keysym_text_fallback(0, 0, 0xff08), None);
}

#[test]
fn pointer_lock_is_wanted_for_any_of_its_three_independent_reasons() {
    // Nothing asking: no lock. This is also how Escape lets go, once the
    // engine has opened its menu and dropped its own request.
    assert!(!pointer_lock_decision(false, 0, false, false));
    // The engine's own request, alone.
    assert!(pointer_lock_decision(true, 0, false, false));
    // A camera-button drag, alone -- and blocked by CORDIAL_NO_DRAG_LOCK.
    assert!(pointer_lock_decision(false, BUTTON_SECONDARY, false, false));
    assert!(!pointer_lock_decision(false, BUTTON_SECONDARY, true, false));
    // The primary button is not a camera button and must not arm the lock.
    assert!(!pointer_lock_decision(false, BUTTON_PRIMARY, false, false));
    // The forced override, alone.
    assert!(pointer_lock_decision(false, 0, false, true));
}

#[test]
fn only_a_keyboard_grab_leaves_the_pointer_alone() {
    // X.h: NotifyNormal 0, NotifyGrab 1, NotifyUngrab 2, NotifyWhileGrabbed 3.
    for (mode, stays) in [(0, false), (1, true), (2, true), (3, false)] {
        let mut e = XEventBuf::new();
        e.put(0, FOCUS_OUT.to_ne_bytes());
        e.put(32, (0x0012_3456 as c_ulong).to_ne_bytes());
        e.put(40, (mode as c_int).to_ne_bytes());
        e.put(44, (3 as c_int).to_ne_bytes()); // detail: NotifyNonlinear
        assert_eq!(e.is_keyboard_grab(), stays, "mode {mode}");
    }
}

#[test]
fn the_warp_echo_is_swallowed_and_real_motion_is_not() {
    // The synthetic MotionNotify this backend's own XWarpPointer produces
    // lands exactly on the capture centre and must be dropped, or every
    // recentring warp would report itself as a fresh delta.
    let mut state = engaged_lock();
    state.ignore_next_warp = true;
    assert_eq!(state.locked_motion((640, 360)), LockStep::Echo);
    // Ordinary motion away from centre, with no warp outstanding, is
    // never swallowed.
    assert_eq!(state.locked_motion((645, 358)), LockStep::Real(5, -2));
    // The same coincidence with no warp outstanding is just a move that
    // happened to end on the centre, and is reported as one.
    assert_eq!(state.locked_motion((640, 360)), LockStep::Real(-5, 2));
}

/// Feed `MotionNotify` positions through the locked path as
/// `dispatch_motion` does, and total the delta the camera got.
fn camera_total(state: &mut PointerLockState, events: &[(i32, i32)]) -> (i32, i32) {
    let mut total = (0, 0);
    for &pos in events {
        if let LockStep::Real(dx, dy) = state.locked_motion(pos) {
            total.0 += dx;
            total.1 += dy;
            if dx != 0 || dy != 0 {
                state.ignore_next_warp = true;
            }
        }
    }
    total
}

fn engaged_lock() -> PointerLockState {
    let mut state = PointerLockState::new();
    state.locked = true;
    state.centre = (640, 360);
    // The acquire-time warp has already echoed.
    state.ignore_next_warp = false;
    state.last = (640, 360);
    state
}

#[test]
fn a_backlog_of_motion_is_counted_once_not_once_per_event() {
    // #41: after a hitch, dozens of `MotionNotify` are already queued, all
    // from before the first one's recentring warp, so none sits near the
    // centre. Read as offsets from it, a 180 px flick came out as 1026 px.
    let mut state = engaged_lock();
    let mut events: Vec<(i32, i32)> = (1..=60).map(|i| (640 + 3 * i, 360)).collect();
    // The warp's own echo comes last, in server order.
    events.push((640, 360));
    let (dx, dy) = camera_total(&mut state, &events);
    assert_eq!((dx, dy), (180, 0), "the camera must turn by what the mouse moved");
    // And motion after the echo is relative to the centre again.
    assert_eq!(camera_total(&mut state, &[(644, 358)]), (4, -2));
}

#[test]
fn a_backlog_in_both_directions_cancels_out() {
    let mut state = engaged_lock();
    let mut events: Vec<(i32, i32)> = (1..=30).map(|i| (640 + 3 * i, 360)).collect();
    events.extend((0..30).rev().map(|i| (640 + 3 * i, 360 - 1)));
    events.push((640, 360));
    let (dx, dy) = camera_total(&mut state, &events);
    assert_eq!((dx, dy), (0, -1), "out 90 px and back 90 px, one pixel higher");
}

#[test]
fn only_the_last_expose_in_a_batch_triggers_a_redraw() {
    // A window manager delivering several damaged rectangles as one
    // repaint sets `count` to how many more follow; firing on every one
    // of them would mean N redraw requests for a single exposure.
    assert!(!is_final_expose(3));
    assert!(!is_final_expose(1));
    assert!(is_final_expose(0));
}

#[test]
fn the_wheel_pseudo_buttons_are_not_clicks() {
    // The wheel and button tables must stay disjoint, or a scroll arrives as
    // a click.
    for b in 4..=7 {
        assert!(x11_button_to_wheel(b).is_some(), "button {b} is the wheel");
        assert!(x11_button_to_android(b).is_none(), "button {b} must not also be a click");
    }
    for b in 1..=3 {
        assert!(x11_button_to_wheel(b).is_none(), "button {b} is a click, not the wheel");
    }
    assert_eq!(x11_button_to_android(8), Some(BUTTON_BACK));
    assert_eq!(x11_button_to_android(9), Some(BUTTON_FORWARD));
    // Up is positive, matching MotionEvent.AXIS_VSCROLL, and one X11
    // pseudo-button is exactly one detent — no conversion to get wrong.
    assert_eq!(x11_button_to_wheel(4), Some((0.0, 1.0)));
    assert_eq!(x11_button_to_wheel(5), Some((0.0, -1.0)));
    assert_eq!(x11_button_to_wheel(6), Some((-1.0, 0.0)));
    assert_eq!(x11_button_to_wheel(7), Some((1.0, 0.0)));
}

#[test]
fn input_event_mask_watches_for_expose() {
    // Without ExposureMask no `Expose` arrives, so
    // `onSurfaceRedrawNeededNative` never fires.
    const EXPOSURE_MASK: c_long = 0x8000;
    assert_eq!(INPUT_EVENT_MASK & EXPOSURE_MASK, EXPOSURE_MASK);
    // The previously-driven input classes stay watched too — this is an
    // addition, not a replacement.
    const KEY_BUTTON_MOTION_MASK: c_long = 0x1 | 0x2 | 0x4 | 0x8 | 0x40;
    assert_eq!(INPUT_EVENT_MASK & KEY_BUTTON_MOTION_MASK, KEY_BUTTON_MOTION_MASK);
}

#[test]
fn wm_class_matches_the_desktop_entry() {
    // ADR-009: a WM_CLASS that differs from StartupWMClass errors nowhere,
    // the window just shows up nameless and iconless.
    let desktop = include_str!("../../../../../packaging/io.github.luohoa97.Cordial.desktop");
    let declared =
        desktop.lines().find_map(|l| l.strip_prefix("StartupWMClass=")).expect("desktop entry declares StartupWMClass");
    assert_eq!(declared.trim(), WM_RES_CLASS);
}
