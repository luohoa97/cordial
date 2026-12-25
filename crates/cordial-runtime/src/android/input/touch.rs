//! Fingers, and what the engine is told about a touchscreen.

use std::ffi::c_void;
use std::sync::atomic::Ordering;
use std::sync::{Mutex, OnceLock};

use super::trace::{no_agdk_touch, no_pass_input, trace_touch};
use super::{report_unregistered, ACTION_DOWN, ACTION_MOVE, ACTION_UP};

// --------------------------------------------------------- device identity
//
// **The engine discriminates input by which native is called, not by anything
// in a payload**: `nativePassInput` is a finger, the mouse natives a mouse,
// `nativePassKeyEvent` a keyboard, none carrying a source or tool type. The
// APK's Java routes by `MotionEvent.getSource()` on a phone, and Cordial
// replaces that Java. So there is no mode: the backends call the entry point for
// the device each event arrived on, and `PreferredInput` follows the last one.
// `TouchEnabled` is different, a capability latch that is never revoked
// (INFERRED that declaring a touchscreen sets it, see `report_touchscreen`).

/// The device claimed for scripted input (`script_click` and devctl's pointer
/// verbs), which has none behind it. The only thing `CORDIAL_INPUT_TOUCH` changes
/// besides [`report_touchscreen`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SyntheticDevice {
    Mouse,
    Finger,
}

/// `CORDIAL_INPUT_TOUCH`, an override of what [`synthetic_device`] answers (to
/// drive the touch path without a touchscreen) and of what
/// [`report_touchscreen`] tells the engine. A real mouse event is a mouse event
/// whatever it says.
///
/// Three states: `1` forces a touchscreen, `0` forces it off on a host that has
/// one (the hybrid-laptop request, Sober #1577), and unset lets the seat answer.
fn input_touch_override() -> Option<bool> {
    static OVERRIDE: OnceLock<Option<bool>> = OnceLock::new();
    *OVERRIDE.get_or_init(|| {
        let raw = std::env::var_os("CORDIAL_INPUT_TOUCH");
        parse_touch_override(raw.map(|v| v.to_string_lossy().into_owned()))
    })
}

/// Separated from the environment so the table is testable.
fn parse_touch_override(value: Option<String>) -> Option<bool> {
    let v = value?;
    let v = v.trim().to_ascii_lowercase();
    // Empty (a shell expanding to nothing) means unset, not `false`, which would
    // silently disable a real touchscreen.
    if v.is_empty() {
        return None;
    }
    Some(!matches!(v.as_str(), "0" | "false" | "no" | "off"))
}

/// `CORDIAL_TOUCHSCREEN`, the launcher's "Report touchscreen" switch (ADR-079).
/// Unlike `CORDIAL_INPUT_TOUCH` it never claims a screen the host has not got.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TouchscreenRule {
    /// Mention it unless the seat also has a keyboard and a pointer.
    Automatic,
    Always,
    Never,
}

/// Anything unrecognised is Automatic, which is also what absent means.
fn parse_touchscreen_rule(value: Option<&str>) -> TouchscreenRule {
    match value.map(|v| v.trim().to_ascii_lowercase()).as_deref() {
        Some("always") => TouchscreenRule::Always,
        Some("never") => TouchscreenRule::Never,
        _ => TouchscreenRule::Automatic,
    }
}

/// What the engine is told and why. Precedence: `CORDIAL_NO_TOUCH`, then
/// `CORDIAL_INPUT_TOUCH`, then the setting, then the seat. The off switch must
/// win because with it set no touch can ever arrive.
fn touchscreen_reported(
    seat_has_touch: bool,
    keyboard_and_pointer: bool,
    no_touch: bool,
    over: Option<bool>,
    rule: TouchscreenRule,
) -> (bool, &'static str) {
    if no_touch {
        return (false, "CORDIAL_NO_TOUCH=1");
    }
    if let Some(forced) = over {
        return (forced, "forced by CORDIAL_INPUT_TOUCH");
    }
    match rule {
        // Not "from the seat": the X11 backend has no seat and reports false
        // because that backend cannot carry a contact at all, whatever the
        // machine has plugged in.
        _ if !seat_has_touch => (false, "as the display backend found it"),
        TouchscreenRule::Never => (false, "there is one; the touchscreen setting is Never"),
        TouchscreenRule::Automatic if keyboard_and_pointer => {
            (false, "there is one, next to a keyboard and a pointer; the touchscreen setting is Automatic")
        }
        _ => (true, "as the display backend found it"),
    }
}

/// Which device scripted input claims to be. See [`input_touch_override`].
pub fn synthetic_device() -> SyntheticDevice {
    // `CORDIAL_NO_TOUCH=1` wins, and has to: it means nothing reaches either
    // touch native, so routing scripted input to them would drop it in silence
    // rather than deliver it as a finger.
    if no_touch() {
        return SyntheticDevice::Mouse;
    }
    match input_touch_override() {
        Some(true) => SyntheticDevice::Finger,
        _ => SyntheticDevice::Mouse,
    }
}

/// The contact id scripted touches use. `wl_touch` ids are `int32_t`, so
/// `i64::MIN` cannot collide with a real contact.
pub(super) const SYNTHETIC_CONTACT: i64 = i64::MIN;

/// Tell the engine whether this host has a touchscreen, before it asks. Called
/// from each backend's `open()` with what the seat advertised;
/// `PlatformParams.isTouchDevice` is the only peripheral flag the engine reads.
///
/// **A screen plugged in later works as input but is never declared**: the
/// engine reads the flag during `cordial_appbridge_init`, after `open()`, and no
/// native amends it. That matters, since some games keep the layout the declared
/// screen implies (#152, `docs/analysis/platform-identity.md` section 2g).
/// Hence the setting and its Automatic (ADR-079).
pub fn report_touchscreen(seat_has_touch: bool, keyboard_and_pointer: bool) {
    let rule = parse_touchscreen_rule(std::env::var("CORDIAL_TOUCHSCREEN").ok().as_deref());
    let (present, why) =
        touchscreen_reported(seat_has_touch, keyboard_and_pointer, no_touch(), input_touch_override(), rule);
    tracing::info!(target: "input", "touchscreen: {present} ({why}); PlatformParams.isTouchDevice follows");
    TOUCHSCREEN_REPORTED.store(present, Ordering::Release);
    cordial_linker_sys::game_activity::set_touchscreen_present(present);
}

/// What [`report_touchscreen`] told the engine, kept here (the native side has no
/// getter) so [`NewGameSeed`](super::throttle::NewGameSeed) can tell a
/// touch-only seat from one without a touchscreen.
pub(super) static TOUCHSCREEN_REPORTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

// --------------------------------------------------------------------- touch
//
// The one place a contact becomes an Android action, independent of the display
// server so it can be unit-tested with no touchscreen or engine. Only
// `wayland.rs` produces contacts today; `window.rs` has no touch.

/// `MotionEvent.ACTION_CANCEL` -- the gesture is over and did not mean
/// anything. Android's own answer to a contact that vanished rather than
/// lifted.
pub const ACTION_CANCEL: i32 = 3;
/// `MotionEvent.ACTION_POINTER_DOWN`/`_UP`, for any finger but the first down and
/// the last up. Both carry the pointer index in bits 8-15.
pub const ACTION_POINTER_DOWN: i32 = 5;
pub const ACTION_POINTER_UP: i32 = 6;
/// `AMOTION_EVENT_ACTION_POINTER_INDEX_SHIFT`, whose mask is `0xff00`.
const ACTION_POINTER_INDEX_SHIFT: u32 = 8;

/// `nativePassInput`'s own action values, **not** `MotionEvent`'s: mixing them up
/// delivers every drag as a release. Taken from mocktail (Apache-2.0), following
/// `Enum.UserInputState`. `INFERRED` until seen on a touchscreen;
/// `CORDIAL_NO_TOUCH=1` turns off a wrong mapping.
const TOUCH_DOWN: i32 = 0;
const TOUCH_MOVE: i32 = 1;
const TOUCH_UP: i32 = 2;

/// How many contacts are tracked. Android tops out at 16, and the cap stops a
/// compositor that loses an up from growing the list for ever.
const MAX_CONTACTS: usize = 16;

pub use cordial_linker_sys::game_activity::TouchContact;

/// `action | (index << 8)`, Android's packing for the two `_POINTER_` actions.
fn pack_pointer_action(action: i32, index: usize) -> i32 {
    action | ((index as i32) << ACTION_POINTER_INDEX_SHIFT)
}

/// The action for a contact arriving at pointer `index`. Index 0 must be a plain
/// `ACTION_DOWN`, or the engine would see a second finger where there was a
/// first.
fn contact_down_action(index: usize) -> i32 {
    if index == 0 {
        ACTION_DOWN
    } else {
        pack_pointer_action(ACTION_POINTER_DOWN, index)
    }
}

/// The action for a contact leaving from pointer `index`, given how many are
/// down *including this one*.
fn contact_up_action(index: usize, contacts: usize) -> i32 {
    if contacts <= 1 {
        ACTION_UP
    } else {
        pack_pointer_action(ACTION_POINTER_UP, index)
    }
}

/// One touch event resolved into what both natives need. Built under the
/// tracker's lock and delivered after it is dropped, so no mutex is held across a
/// JNI call.
#[derive(Debug, PartialEq)]
struct TouchDispatch {
    /// The packed `MotionEvent` action for the AGDK path.
    action: i32,
    /// Every contact in pointer-index order, including a lifting one: Android
    /// reports a departing pointer in the event that says it left.
    contacts: Vec<TouchContact>,
    /// When the first contact of this gesture went down.
    down_time_ms: i64,
    /// What `nativePassInput` is told, one call per entry: a contact and its own
    /// down/move/up action. One entry for an ordinary event, every contact for a
    /// cancel.
    pass: Vec<(TouchContact, i32)>,
}

/// The contacts on the glass, from platform id to an Android pointer id
/// allocated here, which must be stable for the contact's life and small enough
/// to index by. A compositor promises neither.
#[derive(Default)]
struct TouchContacts {
    /// `(platform id, contact)` in pointer-index order. The order is the whole
    /// contract with Android -- an entry's position *is* the pointer index the
    /// packed actions above refer to.
    contacts: Vec<(i64, TouchContact)>,
    down_time_ms: i64,
}

impl TouchContacts {
    fn index_of(&self, platform_id: i64) -> Option<usize> {
        self.contacts.iter().position(|(id, _)| *id == platform_id)
    }

    /// The lowest unused pointer id, as Android allocates. Without reuse an
    /// engine keeping a slot per id would gain one per contact.
    fn free_pointer_id(&self) -> i32 {
        let mut id = 0;
        while self.contacts.iter().any(|(_, c)| c.id == id) {
            id += 1;
        }
        id
    }

    fn snapshot(&self) -> Vec<TouchContact> {
        self.contacts.iter().map(|(_, c)| *c).collect()
    }

    fn down(&mut self, platform_id: i64, x: f32, y: f32, time_ms: i64) -> Option<TouchDispatch> {
        // A second down for a live contact would put one pointer id on two.
        if self.index_of(platform_id).is_some() || self.contacts.len() >= MAX_CONTACTS {
            return None;
        }
        if self.contacts.is_empty() {
            self.down_time_ms = time_ms;
        }
        let contact = TouchContact { id: self.free_pointer_id(), x, y };
        self.contacts.push((platform_id, contact));
        let index = self.contacts.len() - 1;
        Some(TouchDispatch {
            action: contact_down_action(index),
            contacts: self.snapshot(),
            down_time_ms: self.down_time_ms,
            pass: vec![(contact, TOUCH_DOWN)],
        })
    }

    fn motion(&mut self, platform_id: i64, x: f32, y: f32) -> Option<TouchDispatch> {
        let index = self.index_of(platform_id)?;
        self.contacts[index].1.x = x;
        self.contacts[index].1.y = y;
        let contact = self.contacts[index].1;
        Some(TouchDispatch {
            // `ACTION_MOVE` carries every contact and names none: which one
            // moved is read off the array, not out of the action.
            action: ACTION_MOVE,
            contacts: self.snapshot(),
            down_time_ms: self.down_time_ms,
            pass: vec![(contact, TOUCH_MOVE)],
        })
    }

    fn up(&mut self, platform_id: i64) -> Option<TouchDispatch> {
        let index = self.index_of(platform_id)?;
        let contact = self.contacts[index].1;
        let dispatch = TouchDispatch {
            action: contact_up_action(index, self.contacts.len()),
            // Snapshot before the removal, so the lifting contact is still in
            // the array the engine is handed. See the field's own comment.
            contacts: self.snapshot(),
            down_time_ms: self.down_time_ms,
            pass: vec![(contact, TOUCH_UP)],
        };
        self.contacts.remove(index);
        Some(dispatch)
    }

    fn cancel(&mut self) -> Option<TouchDispatch> {
        if self.contacts.is_empty() {
            return None;
        }
        let contacts = self.snapshot();
        let dispatch = TouchDispatch {
            action: ACTION_CANCEL,
            // `nativePassInput` has no known cancel, so each contact is reported
            // up rather than left held for ever.
            pass: contacts.iter().map(|c| (*c, TOUCH_UP)).collect(),
            contacts,
            down_time_ms: self.down_time_ms,
        };
        self.contacts.clear();
        Some(dispatch)
    }
}

static TOUCH: Mutex<Option<TouchContacts>> = Mutex::new(None);

/// `nativePassInput`, resolved by the loader like the mouse natives.
static PASS_INPUT: std::sync::atomic::AtomicPtr<c_void> = std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());

pub fn set_pass_input_native(native: *mut c_void) {
    PASS_INPUT.store(native, std::sync::atomic::Ordering::Relaxed);
}

/// One contact went down. `platform_id` is the compositor's id and `surface` the
/// canvas size in pixels, which `nativePassInput` takes per event.
pub fn touch_down(handle: i64, platform_id: i64, x: f32, y: f32, surface: (i32, i32), time_ms: i64) {
    if no_touch() {
        return;
    }
    let dispatch = {
        let mut state = TOUCH.lock().unwrap_or_else(|e| e.into_inner());
        state.get_or_insert_with(TouchContacts::default).down(platform_id, x, y, time_ms)
    };
    dispatch_touch(handle, dispatch, surface, time_ms, "down");
}

/// One contact moved.
pub fn touch_motion(handle: i64, platform_id: i64, x: f32, y: f32, surface: (i32, i32), time_ms: i64) {
    if no_touch() {
        return;
    }
    let dispatch = {
        let mut state = TOUCH.lock().unwrap_or_else(|e| e.into_inner());
        state.get_or_insert_with(TouchContacts::default).motion(platform_id, x, y)
    };
    dispatch_touch(handle, dispatch, surface, time_ms, "motion");
}

/// One contact left the glass.
pub fn touch_up(handle: i64, platform_id: i64, surface: (i32, i32), time_ms: i64) {
    if no_touch() {
        return;
    }
    let dispatch = {
        let mut state = TOUCH.lock().unwrap_or_else(|e| e.into_inner());
        state.get_or_insert_with(TouchContacts::default).up(platform_id)
    };
    dispatch_touch(handle, dispatch, surface, time_ms, "up");
}

/// Every contact is gone and the gesture meant nothing: `wl_touch.cancel` (the
/// compositor took the sequence) or lost touch focus. No up is coming, and the
/// engine would otherwise hold the fingers down for good.
pub fn touch_cancel(handle: i64, surface: (i32, i32), time_ms: i64) {
    if no_touch() {
        return;
    }
    let dispatch = {
        let mut state = TOUCH.lock().unwrap_or_else(|e| e.into_inner());
        state.get_or_insert_with(TouchContacts::default).cancel()
    };
    dispatch_touch(handle, dispatch, surface, time_ms, "cancel");
}

/// Send one resolved event down both pipes, as for the mouse. Which of the two
/// moves a finger is unmeasured; `CORDIAL_LOG=input::touch=trace` prints what
/// each was told and answered.
fn dispatch_touch(handle: i64, dispatch: Option<TouchDispatch>, surface: (i32, i32), time_ms: i64, what: &str) {
    let Some(d) = dispatch else {
        // The compositor and this side disagree about what is down; drop it.
        if trace_touch() {
            tracing::trace!(target: "input::touch", "touch {what} for an unknown contact; dropped");
        }
        return;
    };
    if handle != 0 && !no_agdk_touch() {
        if trace_touch() {
            tracing::trace!(target: "input::touch", "onTouchEventNative(action={:#x}) ...", d.action);
        }
        match cordial_linker_sys::game_activity::touch_multi(handle, d.action, &d.contacts, time_ms, d.down_time_ms) {
            Ok(Some(consumed)) => {
                if trace_touch() {
                    tracing::trace!(target: "input::touch",
                        "onTouchEventNative(action={:#x}, contacts={}) -> {consumed}",
                        d.action,
                        d.contacts.len()
                    );
                }
            }
            Ok(None) => report_unregistered("onTouchEventNative"),
            Err(e) => super::trace(format_args!("onTouchEventNative(touch) failed: {e}")),
        }
    }

    // Off switch for bisecting #36 (first touch kills the client with nothing
    // logged), beside `CORDIAL_NO_AGDK_TOUCH`.
    if no_pass_input() {
        return;
    }
    let f = PASS_INPUT.load(std::sync::atomic::Ordering::Relaxed);
    if f.is_null() {
        report_unregistered("nativePassInput");
        return;
    }
    let (w, h) = surface;
    for (contact, action) in d.pass {
        // Before the call as well as after it, so that a crash inside the
        // native still leaves the line that names it as the log's last.
        if trace_touch() {
            tracing::trace!(target: "input::touch", "nativePassInput(id={}, action={action}) ...", contact.id);
        }
        let [x, y] = [contact.x, contact.y].map(crate::android::px_to_dp);
        // SAFETY: `f` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
        let r = unsafe { cordial_linker_sys::game_activity::pass_input(f, contact.id, x, y, action, w, h) };
        if trace_touch() {
            tracing::trace!(target: "input::touch",
                "nativePassInput(id={}, x={x}, y={y}, action={action}, w={w}, h={h}) \
                 -> {r:?}",
                contact.id
            );
        }
    }
}

/// `CORDIAL_NO_TOUCH=1`: deliver no touch input at all, and take no `wl_touch`.
/// The control for this path, and a workaround for a touchscreen laptop stuck in
/// the mobile interface (Sober #1577).
pub fn no_touch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_NO_TOUCH").is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `0` must be able to contradict a seat with a touchscreen (Sober #1577).
    #[test]
    fn the_touch_override_can_say_no_and_not_only_yes() {
        assert_eq!(parse_touch_override(None), None, "unset lets the seat answer");
        assert_eq!(parse_touch_override(Some("1".into())), Some(true));
        assert_eq!(parse_touch_override(Some("0".into())), Some(false));
        assert_eq!(parse_touch_override(Some("off".into())), Some(false));
        assert_eq!(parse_touch_override(Some("true".into())), Some(true));
        // A value that survived a shell expanding to nothing is not a `false`.
        // Reading it as one would turn off a real touchscreen for somebody who
        // meant to say nothing.
        assert_eq!(parse_touch_override(Some("".into())), None);
        assert_eq!(parse_touch_override(Some("  ".into())), None);
    }

    /// The precedence table for `isTouchDevice`.
    #[test]
    fn what_the_engine_is_told_about_a_touchscreen_follows_the_setting_unless_overridden() {
        use TouchscreenRule::{Always, Automatic, Never};
        let told = |touch, desk, off, over, rule| touchscreen_reported(touch, desk, off, over, rule).0;
        // Automatic: a touchscreen on its own is mentioned, one next to a
        // keyboard and a pointer is not (#152).
        assert!(told(true, false, false, None, Automatic));
        assert!(!told(true, true, false, None, Automatic));
        // Always and Never do not look at the other devices, and Always still
        // cannot invent a screen.
        for desk in [true, false] {
            assert!(told(true, desk, false, None, Always));
            assert!(!told(true, desk, false, None, Never));
            for rule in [Automatic, Always, Never] {
                assert!(!told(false, desk, false, None, rule));
            }
        }
        for desk in [true, false] {
            for rule in [Automatic, Always, Never] {
                // The override contradicts the seat and the setting, both ways.
                assert!(told(false, desk, false, Some(true), rule));
                assert!(!told(true, desk, false, Some(false), rule));
                // `CORDIAL_NO_TOUCH` wins over all of it, and has to: with it
                // set nothing reaches either touch native, so claiming a
                // touchscreen would be a promise no code path can keep.
                assert!(!told(true, desk, true, Some(true), rule));
                assert!(!told(true, desk, true, None, rule));
            }
        }
        // The words the launcher sends, and what a typo or nothing means.
        assert_eq!(parse_touchscreen_rule(Some("always")), Always);
        assert_eq!(parse_touchscreen_rule(Some(" Never ")), Never);
        for other in [None, Some(""), Some("automatic"), Some("alwyas")] {
            assert_eq!(parse_touchscreen_rule(other), Automatic);
        }
    }

    /// Two-finger action bytes: `action | (index << 8)`, Android's public
    /// constants.
    #[test]
    fn a_second_finger_arrives_and_leaves_as_a_pointer_action() {
        let mut t = TouchContacts::default();

        let first = t.down(7, 10.0, 20.0, 1_000).expect("a first contact is accepted");
        assert_eq!(first.action, ACTION_DOWN, "the first contact is a plain down, not 0x0005");
        assert_eq!(first.contacts, vec![TouchContact { id: 0, x: 10.0, y: 20.0 }]);
        assert_eq!(first.down_time_ms, 1_000);

        let second = t.down(9, 30.0, 40.0, 1_050).expect("a second contact is accepted");
        assert_eq!(second.action, ACTION_POINTER_DOWN | (1 << 8));
        assert_eq!(second.contacts.len(), 2);
        assert_eq!(
            second.down_time_ms, 1_000,
            "down time is the gesture's, not this contact's -- Android measures a \
             long press from the first finger"
        );

        // The *first* finger lifts while the second stays. Its index is 0, and
        // the contact that is leaving must still be in the array.
        let up = t.up(7).expect("a tracked contact can lift");
        assert_eq!(up.action, ACTION_POINTER_UP);
        assert_eq!(up.contacts.len(), 2, "the departing pointer is reported in its own event");

        // The last one out is a plain up.
        let last = t.up(9).expect("the remaining contact can lift");
        assert_eq!(last.action, ACTION_UP);
        assert_eq!(last.contacts.len(), 1);
    }

    /// A freed pointer id is handed out again, or ids grow by one per contact.
    #[test]
    fn a_freed_pointer_id_is_reused_before_a_new_one_is_invented() {
        let mut t = TouchContacts::default();
        t.down(1, 0.0, 0.0, 0);
        t.down(2, 0.0, 0.0, 0);
        t.down(3, 0.0, 0.0, 0);
        assert_eq!(t.snapshot().iter().map(|c| c.id).collect::<Vec<_>>(), vec![0, 1, 2]);
        t.up(2);
        let next = t.down(4, 0.0, 0.0, 0).expect("a fourth contact is accepted");
        assert_eq!(next.pass[0].0.id, 1, "the middle id came free and is reused, not made 3");
        // The pointer *index* of that contact is 2, because it was appended --
        // which is exactly the case where index and id disagree.
        assert_eq!(next.action, ACTION_POINTER_DOWN | (2 << 8));
    }

    /// `wayland.rs` forwards only downs that landed on the canvas, so motion and
    /// up of a header-bar touch arrive here unmatched and this guard stops them.
    #[test]
    fn an_event_for_an_untracked_contact_produces_nothing() {
        let mut t = TouchContacts::default();
        assert_eq!(t.motion(5, 1.0, 1.0), None);
        assert_eq!(t.up(5), None);
        assert_eq!(t.cancel(), None, "a cancel with nothing on the glass is not an event");
        t.down(5, 1.0, 1.0, 0);
        assert_eq!(t.down(5, 2.0, 2.0, 0), None, "a second down for the same contact is dropped");
    }

    /// A cancel closes every contact on both paths.
    #[test]
    fn a_cancel_closes_every_contact() {
        let mut t = TouchContacts::default();
        t.down(1, 0.0, 0.0, 0);
        t.down(2, 0.0, 0.0, 0);
        let c = t.cancel().expect("two contacts are on the glass");
        assert_eq!(c.action, ACTION_CANCEL);
        assert_eq!(c.contacts.len(), 2);
        assert_eq!(c.pass.len(), 2);
        assert!(c.pass.iter().all(|(_, action)| *action == TOUCH_UP));
        assert_eq!(t.snapshot(), vec![], "nothing is left tracked");
    }
}
