//! A host window, and `ANativeWindow_*` over it: the ten entry points Roblox
//! imports, implemented against an X11 window. X11 is loaded with `dlopen`, so
//! machines with no display libraries can still run the loader and asset tests,
//! and "no window" is a runtime condition.

use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::ffi_util::HostLibrary;

/// Android pixel formats, from `android/native_window.h`.
pub const WINDOW_FORMAT_RGBA_8888: i32 = 1;

/// KeyPressMask | KeyReleaseMask | ButtonPressMask | ButtonReleaseMask |
/// PointerMotionMask | ExposureMask | StructureNotifyMask | FocusChangeMask,
/// from X.h. ExposureMask produces the `Expose` that becomes
/// `onSurfaceRedrawNeededNative`, and StructureNotifyMask (0x20000) the
/// `ConfigureNotify` on resize, without which every resize flashes black.
/// Module-level so a test can check it without a live X server.
const INPUT_EVENT_MASK: c_long = 0x1 | 0x2 | 0x4 | 0x8 | 0x40 | 0x8000 | 0x20000 | 0x200000;

/// `PointerMotionMask`, from X.h.
const POINTER_MOTION_MASK: c_long = 0x40;

type Display = *mut c_void;
type Window = c_ulong;

struct Xlib {
    open_display: unsafe extern "C" fn(*const c_char) -> Display,
    default_root_window: unsafe extern "C" fn(Display) -> Window,
    create_simple_window:
        unsafe extern "C" fn(Display, Window, c_int, c_int, u32, u32, u32, c_ulong, c_ulong) -> Window,
    map_window: unsafe extern "C" fn(Display, Window) -> c_int,
    set_wm_normal_hints: unsafe extern "C" fn(Display, Window, *mut XSizeHints),
    set_class_hint: unsafe extern "C" fn(Display, Window, *mut XClassHint) -> c_int,
    set_wm_hints: unsafe extern "C" fn(Display, Window, *mut XWMHints) -> c_int,
    move_window: unsafe extern "C" fn(Display, Window, c_int, c_int) -> c_int,
    intern_atom: unsafe extern "C" fn(Display, *const c_char, c_int) -> c_ulong,
    set_wm_protocols: unsafe extern "C" fn(Display, Window, *mut c_ulong, c_int) -> c_int,
    change_property: unsafe extern "C" fn(Display, Window, c_ulong, c_ulong, c_int, c_int, *const u8, c_int) -> c_int,
    send_event: unsafe extern "C" fn(Display, Window, c_int, c_long, *mut c_void) -> c_int,
    sync: unsafe extern "C" fn(Display, c_int) -> c_int,
    store_name: unsafe extern "C" fn(Display, Window, *const c_char) -> c_int,
    /// A value from the server's resource database. Xlib owns the string.
    get_default: unsafe extern "C" fn(Display, *const c_char, *const c_char) -> *const c_char,
    flush: unsafe extern "C" fn(Display) -> c_int,
    destroy_window: unsafe extern "C" fn(Display, Window) -> c_int,
    // ---- input, added for keyboard/mouse delivery ----
    select_input: unsafe extern "C" fn(Display, Window, c_long),
    connection_number: unsafe extern "C" fn(Display) -> c_int,
    pending: unsafe extern "C" fn(Display) -> c_int,
    next_event: unsafe extern "C" fn(Display, *mut c_void) -> c_int,
    /// `XPeekEvent`, only ever called after `pending` has said an event is
    /// queued, so it cannot block. It is how a server-generated auto-repeat is
    /// told apart from a person tapping a key twice; see [`is_autorepeat_pair`].
    peek_event: unsafe extern "C" fn(Display, *mut c_void) -> c_int,
    /// `XCheckMaskEvent`: removes one queued event matching a mask without
    /// blocking. Used once, to throw away the motion that was already queued
    /// when the pointer lock engaged; see [`HostWindow::lock_pointer`].
    check_mask_event: unsafe extern "C" fn(Display, c_long, *mut c_void) -> c_int,
    /// `XkbSetDetectableAutoRepeat`, which libX11 exports from the XKB part of
    /// itself. Optional because a missing symbol must fall back to pairing
    /// rather than stop the window opening.
    detectable_autorepeat: Option<unsafe extern "C" fn(Display, c_int, *mut c_int) -> c_int>,

    grab_pointer: unsafe extern "C" fn(Display, Window, c_int, c_uint, c_int, c_int, Window, c_ulong, c_ulong) -> c_int,
    ungrab_pointer: unsafe extern "C" fn(Display, c_ulong) -> c_int,
    warp_pointer: unsafe extern "C" fn(Display, Window, Window, c_int, c_int, c_uint, c_uint, c_int, c_int) -> c_int,
    query_pointer: unsafe extern "C" fn(
        Display,
        Window,
        *mut Window,
        *mut Window,
        *mut c_int,
        *mut c_int,
        *mut c_int,
        *mut c_int,
        *mut c_uint,
    ) -> c_int,

    /// Keysym and Latin-1 text lookup in one, taking the event's `state` into
    /// account, unlike `XKeycodeToKeysym`.
    lookup_string: unsafe extern "C" fn(*mut c_void, *mut c_char, c_int, *mut c_ulong, *mut c_void) -> c_int,
    // ---- cursor, so the host pointer does not double the engine's own ----
    create_bitmap_from_data: unsafe extern "C" fn(Display, Window, *const c_char, c_uint, c_uint) -> c_ulong,
    create_pixmap_cursor:
        unsafe extern "C" fn(Display, c_ulong, c_ulong, *mut XColor, *mut XColor, c_uint, c_uint) -> c_ulong,
    define_cursor: unsafe extern "C" fn(Display, Window, c_ulong) -> c_int,
    free_pixmap: unsafe extern "C" fn(Display, c_ulong) -> c_int,
}

/// `XColor`. Only the pixel/RGB prefix is read by `XCreatePixmapCursor`, but the
/// whole struct has to be the right size because Xlib writes through the pointer.
#[repr(C)]
struct XColor {
    pixel: c_ulong,
    red: u16,
    green: u16,
    blue: u16,
    flags: c_char,
    pad: c_char,
}

impl Xlib {
    fn load() -> Result<Self, String> {
        // SAFETY: libX11, and each name below is one of its documented exports,
        // declared on the struct above with its Xlib signature.
        unsafe {
            let lib = HostLibrary::open(c"libX11.so.6")?;
            Ok(Xlib {
                open_display: lib.function(c"XOpenDisplay")?,
                default_root_window: lib.function(c"XDefaultRootWindow")?,
                create_simple_window: lib.function(c"XCreateSimpleWindow")?,
                map_window: lib.function(c"XMapWindow")?,
                store_name: lib.function(c"XStoreName")?,
                get_default: lib.function(c"XGetDefault")?,
                flush: lib.function(c"XFlush")?,
                destroy_window: lib.function(c"XDestroyWindow")?,
                select_input: lib.function(c"XSelectInput")?,
                set_wm_normal_hints: lib.function(c"XSetWMNormalHints")?,
                set_class_hint: lib.function(c"XSetClassHint")?,
                set_wm_hints: lib.function(c"XSetWMHints")?,
                move_window: lib.function(c"XMoveWindow")?,
                intern_atom: lib.function(c"XInternAtom")?,
                set_wm_protocols: lib.function(c"XSetWMProtocols")?,
                change_property: lib.function(c"XChangeProperty")?,
                send_event: lib.function(c"XSendEvent")?,
                sync: lib.function(c"XSync")?,
                connection_number: lib.function(c"XConnectionNumber")?,
                pending: lib.function(c"XPending")?,
                next_event: lib.function(c"XNextEvent")?,
                peek_event: lib.function(c"XPeekEvent")?,
                check_mask_event: lib.function(c"XCheckMaskEvent")?,
                detectable_autorepeat: lib.function(c"XkbSetDetectableAutoRepeat").ok(),
                grab_pointer: lib.function(c"XGrabPointer")?,
                ungrab_pointer: lib.function(c"XUngrabPointer")?,
                warp_pointer: lib.function(c"XWarpPointer")?,
                query_pointer: lib.function(c"XQueryPointer")?,
                lookup_string: lib.function(c"XLookupString")?,
                create_bitmap_from_data: lib.function(c"XCreateBitmapFromData")?,
                create_pixmap_cursor: lib.function(c"XCreatePixmapCursor")?,
                define_cursor: lib.function(c"XDefineCursor")?,
                free_pixmap: lib.function(c"XFreePixmap")?,
            })
        }
    }
}

/// A mapped host window and the Android-side state the engine queries about it.
pub struct HostWindow {
    xlib: Xlib,
    display: Display,
    window: Window,
    /// `XConnectionNumber(display)`, polled with a zero timeout so that input
    /// delivery need not call into Xlib, and cannot block the render loop.
    conn_fd: c_int,
    /// The two atoms a window manager's close request is spelled in, kept so
    /// the event pump can recognise one without a round trip to the server.
    wm_protocols: c_ulong,
    wm_delete_window: c_ulong,
    /// Dimensions set by `ANativeWindow_setBuffersGeometry`, which override the
    /// window's own size in every query, as on Android.
    buffers: Mutex<Geometry>,
    input: Mutex<InputState>,
    pointer_lock: Mutex<PointerLockState>,
    fullscreen: AtomicBool,
    /// Pixels per logical unit, read once at `open`. See [`scale_from_xft_dpi`].
    scale: f32,
    /// Whether the server reports auto-repeat as presses alone. If not, a
    /// repeat's release has to be recognised by its neighbour, see
    /// [`is_autorepeat_pair`].
    detectable_autorepeat: bool,
}

/// Buttons and timing carried across calls to `pump_input_events`, the way a
/// real `InputDevice` accumulates gesture state between individual X11 events.
struct InputState {
    /// Android `MotionEvent.BUTTON_*` bits currently held down.
    buttons: i32,
    /// `uptimeMillis()` of the button that started the current gesture, like
    /// Android's `downTime`: constant until all buttons are up.
    down_time_ms: i64,
    clock: std::time::Instant,
    /// Keys the engine has been told are down and not yet told are up, as
    /// (X keycode, Android keycode it was pressed as, if it has one). See the
    /// `FOCUS_OUT` arm.
    held_keys: Vec<(i32, Option<i32>)>,
}

/// Record that the key at `x_keycode` went down or up, so a focus loss can
/// release what is still down. A held key is not held twice, and it is
/// identified by the physical keycode, because its keysym changes under a
/// modifier or layout switch. Returns the Android keycode it was pressed as,
/// which its release must name, or `android` for a key not already held.
fn track_held_key(held: &mut Vec<(i32, Option<i32>)>, down: bool, x_keycode: i32, android: Option<i32>) -> Option<i32> {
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
fn is_autorepeat_pair(release: (c_ulong, c_uint), next: Option<(c_int, c_ulong, c_uint)>) -> bool {
    matches!(next, Some((KEY_PRESS, time, key)) if time == release.0 && key == release.1)
}

/// Whether this press is a repeat of a key the engine already holds, which is
/// not forwarded as a second press (Wayland only ever sends one). The text path
/// still sees every repeat, so holding a letter types it again.
fn is_key_repeat(held: &[(i32, Option<i32>)], down: bool, x_keycode: i32) -> bool {
    down && held.iter().any(|k| k.0 == x_keycode)
}

/// X11 pointer capture state.
///
/// X11 has no Wayland relative-pointer protocol in this backend, so the first
/// implementation uses XGrabPointer + XWarpPointer and derives dx/dy from
/// MotionNotify events around a fixed centre.
struct PointerLockState {
    locked: bool,
    ignore_next_warp: bool,
    /// Where the last locked `MotionNotify` put the pointer. Deltas are taken
    /// from this and not from the centre: see
    /// [`PointerLockState::locked_motion`].
    last: (i32, i32),
    centre: (i32, i32),
    saved_root: Option<(i32, i32)>,
}

/// What one locked `MotionNotify` turned out to be. See
/// [`PointerLockState::locked_motion`].
#[derive(Debug, PartialEq, Eq)]
enum LockStep {
    /// The recentring warp landing back on the centre: not motion.
    Echo,
    /// The camera is owed this much.
    Real(i32, i32),
}

impl PointerLockState {
    /// Decide what one locked `MotionNotify` means, and what the camera is owed.
    ///
    /// **Deltas are from the previous event's position, not the centre.** The
    /// recentring warp is only a request, and events already queued carry the
    /// pre-warp path, so measuring them from the centre counts movement again in
    /// each one (the camera snap in #41). The warp's echo, landing on the
    /// centre, is the one event that is not motion. Motion from before the lock
    /// is purged from the queue by `lock_pointer`.
    fn locked_motion(&mut self, pos: (i32, i32)) -> LockStep {
        if pos == self.centre && self.ignore_next_warp {
            self.ignore_next_warp = false;
            self.last = self.centre;
            return LockStep::Echo;
        }
        let last = std::mem::replace(&mut self.last, pos);
        LockStep::Real(pos.0 - last.0, pos.1 - last.1)
    }

    fn new() -> Self {
        Self { locked: false, ignore_next_warp: false, last: (0, 0), centre: (0, 0), saved_root: None }
    }
}

#[derive(Clone, Copy)]
struct Geometry {
    width: i32,
    height: i32,
    format: i32,
}

// The window lives for the process and X11 calls are serialised by the caller.
unsafe impl Send for HostWindow {}
unsafe impl Sync for HostWindow {}

static WINDOW: OnceLock<HostWindow> = OnceLock::new();

/// Set on `WM_DELETE_WINDOW`, and read through `android::window_closed` by
/// `looper::asked_to_stop`. A flag rather than a call into the pump, so
/// `CORDIAL_NO_CLOSE_EXIT` gates X11 and Wayland closes alike.
static WINDOW_CLOSED: AtomicBool = AtomicBool::new(false);

/// `XSizeHints`. Only the leading fields matter here, but the struct has to be
/// the full size Xlib expects or `XSetWMNormalHints` reads past the end.
#[repr(C)]
struct XSizeHints {
    flags: c_long,
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    min_width: c_int,
    min_height: c_int,
    max_width: c_int,
    max_height: c_int,
    width_inc: c_int,
    height_inc: c_int,
    min_aspect_x: c_int,
    min_aspect_y: c_int,
    max_aspect_x: c_int,
    max_aspect_y: c_int,
    base_width: c_int,
    base_height: c_int,
    win_gravity: c_int,
}

/// `WM_CLASS`, whose second element must match `StartupWMClass` in
/// `packaging/io.github.luohoa97.Cordial.desktop`, or the window is unnamed in
/// capture pickers and a second taskbar entry (ADR-009).
const WM_RES_NAME: &str = "cordial";
const WM_RES_CLASS: &str = "Cordial";

#[repr(C)]
struct XClassHint {
    res_name: *mut c_char,
    res_class: *mut c_char,
}

#[repr(C)]
struct XWMHints {
    flags: c_long,
    input: c_int,
    initial_state: c_int,
    icon_pixmap: c_ulong,
    icon_window: Window,
    icon_x: c_int,
    icon_y: c_int,
    icon_mask: c_ulong,
    window_group: c_ulong,
}

/// Where to put the window, in root coordinates. `CORDIAL_MONITOR=<n>` centres
/// it on the nth Xinerama monitor (0 is the first) and
/// `CORDIAL_WINDOW_POS=<x>,<y>` gives the top left, winning if both are set.
/// (0, 0) when neither is set or the query fails.
struct Placement {
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    fullscreen: bool,
    /// Which monitor was asked for, for `_NET_WM_FULLSCREEN_MONITORS`, since a
    /// window manager need not agree about where the window is.
    monitor: Option<c_long>,
}

fn placement(win_w: c_int, win_h: c_int) -> Placement {
    let fullscreen = std::env::var_os("CORDIAL_FULLSCREEN").is_some();
    let mut p = Placement { x: 0, y: 0, width: win_w, height: win_h, fullscreen, monitor: None };

    if let Ok(pos) = std::env::var("CORDIAL_WINDOW_POS") {
        let mut parts = pos.split(',').map(str::trim);
        if let (Some(Ok(x)), Some(Ok(y))) =
            (parts.next().map(str::parse::<c_int>), parts.next().map(str::parse::<c_int>))
        {
            p.x = x;
            p.y = y;
            return p;
        }
        tracing::warn!(target: "window", "CORDIAL_WINDOW_POS={pos:?} is not <x>,<y>; ignoring");
    }

    let Ok(want) = std::env::var("CORDIAL_MONITOR") else {
        return p;
    };
    let Ok(want) = want.trim().parse::<usize>() else {
        tracing::warn!(target: "window", "CORDIAL_MONITOR must be a number; ignoring");
        return p;
    };

    let list = match monitors() {
        Ok(list) if !list.is_empty() => list,
        Ok(_) => return p,
        Err(e) => {
            tracing::warn!(target: "window", "CORDIAL_MONITOR ignored: {e}");
            return p;
        }
    };
    let want = if want < list.len() {
        want
    } else {
        tracing::warn!(
            target: "window",
            "CORDIAL_MONITOR={want} but only {} monitor(s); using the first", list.len()
        );
        0
    };
    let m = &list[want];
    p.monitor = Some(want as c_long);
    if p.fullscreen {
        // Cover the monitor exactly, which pins fullscreen to it.
        p.x = m.x_org as c_int;
        p.y = m.y_org as c_int;
        p.width = m.width as c_int;
        p.height = m.height as c_int;
    } else {
        // Clamped at the origin so an oversized window still starts
        // on-screen rather than off the top-left of its monitor.
        p.x = m.x_org as c_int + ((m.width as c_int - win_w) / 2).max(0);
        p.y = m.y_org as c_int + ((m.height as c_int - win_h) / 2).max(0);
    }
    p
}

#[repr(C)]
#[derive(Clone, Copy)]
struct XineramaScreenInfo {
    screen_number: c_int,
    x_org: i16,
    y_org: i16,
    width: i16,
    height: i16,
}

/// Every monitor, on the display `open` holds. Empty when Xinerama is off.
fn monitors() -> Result<Vec<XineramaScreenInfo>, String> {
    let d = CURRENT_DISPLAY.load(std::sync::atomic::Ordering::Relaxed);
    if d == 0 {
        return Ok(Vec::new());
    }
    // SAFETY: libXinerama and its one query, declared with its `Xinerama.h`
    // signature, on a display that is never closed. The array is read before
    // anything else can touch it, and Xlib's allocation is left to the process:
    // this runs once or twice, at startup.
    unsafe {
        let lib = HostLibrary::open(c"libXinerama.so.1")?;
        type Query = unsafe extern "C" fn(Display, *mut c_int) -> *mut XineramaScreenInfo;
        let query = lib.function::<Query>(c"XineramaQueryScreens")?;
        let mut n: c_int = 0;
        let screens = query(d as Display, &mut n);
        if screens.is_null() || n <= 0 {
            return Ok(Vec::new());
        }
        Ok(std::slice::from_raw_parts(screens, n as usize).to_vec())
    }
}

/// The desktop's scale from `Xft.dpi`, which is where X11 desktops publish it and
/// what Qt, Chromium and Firefox read: 96 is 100%. X11 has no scale per monitor.
///
/// Never below 1: a low value is a font preference or a monitor's true dpi, not
/// a request for a smaller interface.
fn scale_from_xft_dpi(value: &str) -> Option<f32> {
    let dpi = value.trim().parse::<f32>().ok().filter(|d| d.is_finite() && *d > 0.0)?;
    Some((dpi / 96.0).clamp(1.0, 8.0))
}

/// The pixel size for a window asked for in logical units, kept within
/// `monitor` (pixels). The window has to grow with the density: alone, a higher
/// density lays Roblox out on a fraction of the window and everything is huge.
/// At scale 1 the size is the caller's, untouched.
fn scaled_size(logical: (u32, u32), scale: f32, monitor: Option<(i32, i32)>) -> (c_int, c_int) {
    let logical = (logical.0 as i32, logical.1 as i32);
    if scale == 1.0 {
        return logical;
    }
    let to = |v: i32, by: f32| (v as f32 * by).round() as i32;
    let (w, h) = match monitor {
        Some((mw, mh)) => cordial_window_policy::fit_within(logical, (to(mw, 1.0 / scale), to(mh, 1.0 / scale))),
        None => logical,
    };
    (to(w, scale), to(h, scale))
}

/// The open display, so `window_origin` can query monitors on the same
/// connection rather than opening a second one for a single call.
static CURRENT_DISPLAY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether the server now reports a held key as presses alone.
///
/// # Safety
/// `display` is open.
unsafe fn use_detectable_autorepeat(xlib: &Xlib, display: Display) -> bool {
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

/// Name, size hints, keyboard focus, the close protocol and `WM_CLASS`. Returns
/// the `WM_PROTOCOLS` and `WM_DELETE_WINDOW` atoms.
///
/// # Safety
/// `display` is open and `w` is a window on it.
unsafe fn set_window_properties(
    xlib: &Xlib,
    display: Display,
    w: Window,
    title: &str,
    place: &Placement,
) -> (c_ulong, c_ulong) {
    let (ox, oy, width, height) = (place.x, place.y, place.width as u32, place.height as u32);
    // SAFETY: `display` and `w` as this function requires; every pointer
    // handed to Xlib is to a local that outlives the call, which copies it.
    unsafe {
        // XStoreName sets WM_NAME, which is XA_STRING — Latin-1, not UTF-8.
        // An em dash here renders as mojibake, so the title is kept ASCII
        // rather than encoded twice for a window caption.
        let ascii: String = title.chars().map(|c| if c.is_ascii() { c } else { '-' }).collect();
        let name = CString::new(ascii).unwrap_or_default();
        (xlib.store_name)(display, w, name.as_ptr());

        // Without WM hints a window manager may place this anywhere and refuse
        // it keyboard focus (mouse events still arrive, keys do not).
        // USPosition is honoured where PPosition is routinely overridden.
        let mut hints = XSizeHints {
            flags: 1 << 0, // USPosition
            x: ox,
            y: oy,
            width: width as c_int,
            height: height as c_int,
            min_width: 0,
            min_height: 0,
            max_width: 0,
            max_height: 0,
            width_inc: 0,
            height_inc: 0,
            min_aspect_x: 0,
            min_aspect_y: 0,
            max_aspect_x: 0,
            max_aspect_y: 0,
            base_width: 0,
            base_height: 0,
            win_gravity: 0,
        };
        (xlib.set_wm_normal_hints)(display, w, &mut hints);

        // InputHint | StateHint, asking to be given the keyboard.
        let mut wm = XWMHints {
            flags: (1 << 0) | (1 << 1),
            input: 1,
            initial_state: 1, // NormalState
            icon_pixmap: 0,
            icon_window: 0,
            icon_x: 0,
            icon_y: 0,
            icon_mask: 0,
            window_group: 0,
        };
        (xlib.set_wm_hints)(display, w, &mut wm);

        // Without `WM_DELETE_WINDOW` a close button kills the connection and
        // Xlib exits with status 1, skipping the lifecycle teardown.
        let wm_protocols = (xlib.intern_atom)(display, c"WM_PROTOCOLS".as_ptr(), 0);
        let wm_delete_window = (xlib.intern_atom)(display, c"WM_DELETE_WINDOW".as_ptr(), 0);
        if wm_protocols != 0 && wm_delete_window != 0 {
            let mut protocol = wm_delete_window;
            (xlib.set_wm_protocols)(display, w, &mut protocol, 1);
        }

        // WM_CLASS, for window rules, capture tools and the desktop entry
        // (ADR-009); a test holds it equal to the .desktop file.
        let res_name = CString::new(WM_RES_NAME).unwrap_or_default();
        let res_class = CString::new(WM_RES_CLASS).unwrap_or_default();
        let mut class =
            XClassHint { res_name: res_name.as_ptr() as *mut c_char, res_class: res_class.as_ptr() as *mut c_char };
        (xlib.set_class_hint)(display, w, &mut class);
        (wm_protocols, wm_delete_window)
    }
}

/// # Safety
/// `display` is open and `w` is a window on it.
unsafe fn hide_host_cursor(xlib: &Xlib, display: Display, w: Window) {
    // SAFETY: `display` and `w` as this function requires; the bitmap and
    // colour are locals Xlib only reads during the call.
    unsafe {
        // Hide the host pointer over this window, since Roblox draws its own.
        // `XDefineCursor` is scoped to this window: never use a session-wide
        // route (`XFixesHideCursor`, a grab) here. `CORDIAL_SHOW_CURSOR=1` puts
        // it back.
        if std::env::var_os("CORDIAL_SHOW_CURSOR").is_none() {
            // A 1x1 all-zero bitmap used as both source and mask: no pixels are
            // drawn and none are opaque, which is the portable "no cursor".
            let blank: [c_char; 1] = [0];
            let pixmap = (xlib.create_bitmap_from_data)(display, w, blank.as_ptr(), 1, 1);
            if pixmap != 0 {
                let mut black = XColor { pixel: 0, red: 0, green: 0, blue: 0, flags: 0, pad: 0 };
                let cursor = (xlib.create_pixmap_cursor)(display, pixmap, pixmap, &mut black, &mut black, 0, 0);
                if cursor != 0 {
                    (xlib.define_cursor)(display, w, cursor);
                    tracing::debug!(target: "window", "host cursor hidden over the client window");
                } else {
                    tracing::warn!(target: "window", "could not create a blank cursor; host pointer stays visible");
                }
                // The cursor holds its own reference to the pixmap contents, so
                // the pixmap is freed now rather than leaked for the process.
                (xlib.free_pixmap)(display, pixmap);
            }
        }
    }
}

/// Map the window, then argue with the window manager about where it goes.
///
/// # Safety
/// `display` is open and `w` is a window on it.
unsafe fn map_and_place(xlib: &Xlib, display: Display, w: Window, place: &Placement) {
    let (ox, oy) = (place.x, place.y);
    // SAFETY: `display` and `w` as this function requires.
    unsafe {
        (xlib.select_input)(display, w, INPUT_EVENT_MASK);
        (xlib.map_window)(display, w);
        // Let the window manager finish its own placement first: a move made
        // before it has acted is overridden.
        (xlib.sync)(display, 0);

        let root = (xlib.default_root_window)(display);
        const SUBSTRUCTURE_REDIRECT: c_long = 1 << 20;
        const SUBSTRUCTURE_NOTIFY: c_long = 1 << 19;
        let atom = |n: &str| -> c_ulong {
            let c = CString::new(n).unwrap_or_default();
            (xlib.intern_atom)(display, c.as_ptr(), 0)
        };

        let send = |message_type: c_ulong, data: [c_long; 5]| {
            let mut msg = XEventBuf::client_message(display, w, message_type, data);
            (xlib.send_event)(display, root, 0, SUBSTRUCTURE_REDIRECT | SUBSTRUCTURE_NOTIFY, msg.as_mut_ptr());
        };

        if place.fullscreen {
            set_compositor_bypass(xlib, display, w, true);
            // Name the monitor outright. `_NET_WM_STATE_FULLSCREEN` alone
            // fullscreens onto whichever monitor the window manager believes
            // the window occupies, which is the thing that was wrong.
            if let Some(m) = place.monitor {
                let a = atom("_NET_WM_FULLSCREEN_MONITORS");
                if a != 0 {
                    send(a, [m, m, m, m, 1]);
                }
            }
            let state = atom("_NET_WM_STATE");
            let fs = atom("_NET_WM_STATE_FULLSCREEN");
            if state != 0 && fs != 0 {
                const ADD: c_long = 1;
                send(state, [ADD, fs as c_long, 0, 1, 0]);
            }
        } else if (ox, oy) != (0, 0) {
            (xlib.move_window)(display, w, ox, oy);
        }
        (xlib.flush)(display);
        (xlib.sync)(display, 0);
    }
}

/// Open a window. Fails cleanly when there is no display, which is a normal
/// condition rather than an error — the loader and asset paths do not need one.
pub fn open(width: u32, height: u32, title: &str) -> Result<&'static HostWindow, String> {
    if let Some(w) = WINDOW.get() {
        return Ok(w);
    }
    let xlib = Xlib::load()?;

    // SAFETY: a null display name means $DISPLAY, per Xlib's contract.
    let display = unsafe { (xlib.open_display)(std::ptr::null()) };
    if display.is_null() {
        return Err("no X display (is DISPLAY set?)".into());
    }

    // SAFETY: `display` was just opened.
    let detectable_autorepeat = unsafe { use_detectable_autorepeat(&xlib, display) };

    CURRENT_DISPLAY.store(display as usize, std::sync::atomic::Ordering::Relaxed);
    // SAFETY: `display` is open, and the names are NUL-terminated. The string is
    // Xlib's and is copied before anything else can call into it.
    let xft_dpi = unsafe {
        let v = (xlib.get_default)(display, c"Xft".as_ptr(), c"dpi".as_ptr());
        (!v.is_null()).then(|| std::ffi::CStr::from_ptr(v).to_string_lossy().into_owned())
    };
    let scale = xft_dpi.as_deref().and_then(scale_from_xft_dpi).unwrap_or(1.0);
    let sizes: Vec<_> = monitors().unwrap_or_default().iter().map(|m| (m.width as i32, m.height as i32)).collect();
    let (width, height) = scaled_size((width, height), scale, cordial_window_policy::smallest_monitor(&sizes));
    let place = placement(width, height);
    // Always logged: it tells a wrong computation from a window manager that
    // ignored the position.
    tracing::debug!(
        target: "window",
        "window placement: {}x{} at {},{}{}",
        place.width, place.height, place.x, place.y,
        if place.fullscreen { " (fullscreen)" } else { "" }
    );
    // The surface is resized with the window: the engine sizes its framebuffers
    // from `geometry()`.
    let (width, height) = (place.width as u32, place.height as u32);

    // SAFETY: `display` is open and `w` is the window made on it here; the
    // geometry and border/background pixels are plain values.
    let (window, conn_fd, wm_protocols, wm_delete_window) = unsafe {
        let root = (xlib.default_root_window)(display);
        let w = (xlib.create_simple_window)(display, root, place.x, place.y, width, height, 0, 0, 0);
        let (wm_protocols, wm_delete_window) = set_window_properties(&xlib, display, w, title, &place);
        hide_host_cursor(&xlib, display, w);
        map_and_place(&xlib, display, w, &place);
        (w, (xlib.connection_number)(display), wm_protocols, wm_delete_window)
    };

    let host = HostWindow {
        xlib,
        display,
        window,
        conn_fd,
        wm_protocols,
        wm_delete_window,
        buffers: Mutex::new(Geometry { width: width as i32, height: height as i32, format: WINDOW_FORMAT_RGBA_8888 }),
        input: Mutex::new(InputState {
            buttons: 0,
            down_time_ms: 0,
            clock: std::time::Instant::now(),
            held_keys: Vec::new(),
        }),
        pointer_lock: Mutex::new(PointerLockState::new()),
        fullscreen: AtomicBool::new(place.fullscreen),
        scale,
        detectable_autorepeat,
    };
    // X11 core input has no touch and nothing here binds XInput2's, so no
    // touchscreen can reach this backend. `CORDIAL_INPUT_TOUCH=1` overrides.
    super::input::report_touchscreen(false, true);
    let host = WINDOW.get_or_init(|| host);
    // The editor is a GTK window over the focused box, so GTK has to be up on
    // this display. A failure leaves the backend on the buffer path, which is
    // what it was before there was an editor at all.
    super::x11_text::init(host.window);
    Ok(host)
}

/// Whether the pointer lock should be held, given one pump's inputs, taken as
/// values so it can be tested without an X server.
///
/// Escape is not an input: it reaches the engine as any key does, Roblox opens
/// its menu, drops its request, and the lock follows.
fn pointer_lock_decision(engine_wants: bool, buttons: i32, no_drag_lock: bool, force: bool) -> bool {
    const CAMERA_BUTTONS: i32 = super::input::BUTTON_SECONDARY | super::input::BUTTON_TERTIARY;
    let dragging = !no_drag_lock && (buttons & CAMERA_BUTTONS) != 0;
    engine_wants || dragging || force
}

impl HostWindow {
    /// The X11 `Window`, which is what `eglCreateWindowSurface` takes as its
    /// native window on this platform.
    pub fn egl_native_window(&self) -> c_ulong {
        self.window
    }

    pub fn egl_native_display(&self) -> Display {
        self.display
    }

    /// The X connection's descriptor, so the looper can wait on input rather
    /// than poll for it.
    pub fn connection_fd(&self) -> c_int {
        self.conn_fd
    }

    /// Pixels per logical unit, from the desktop's `Xft.dpi`.
    pub fn scale(&self) -> f32 {
        self.scale
    }

    pub fn geometry(&self) -> (i32, i32, i32) {
        let g = *self.buffers.lock().unwrap_or_else(|e| e.into_inner());
        (g.width, g.height, g.format)
    }

    /// Ask the window manager to add or remove `_NET_WM_STATE_FULLSCREEN`, the
    /// message `open` sends for `--fullscreen`. Not the same code path as
    /// Wayland's, so a result here says nothing about `sync_canvas_geometry`.
    pub fn set_fullscreen(&self, on: bool) {
        let xlib = &self.xlib;
        // SAFETY: `display`/`window` are this struct's own live handles, and
        // `msg` is a whole event that outlives the call.
        unsafe {
            let root = (xlib.default_root_window)(self.display);
            let name = |s: &std::ffi::CStr| (xlib.intern_atom)(self.display, s.as_ptr(), 0);
            let (state, fs) = (name(c"_NET_WM_STATE"), name(c"_NET_WM_STATE_FULLSCREEN"));
            if state == 0 || fs == 0 {
                return;
            }
            const REMOVE: c_long = 0;
            const ADD: c_long = 1;
            const SUBSTRUCTURE_REDIRECT: c_long = 1 << 20;
            const SUBSTRUCTURE_NOTIFY: c_long = 1 << 19;
            let data = [if on { ADD } else { REMOVE }, fs as c_long, 0, 1, 0];
            let mut msg = XEventBuf::client_message(self.display, self.window, state, data);
            (xlib.send_event)(self.display, root, 0, SUBSTRUCTURE_REDIRECT | SUBSTRUCTURE_NOTIFY, msg.as_mut_ptr());
            (xlib.flush)(self.display);
            set_compositor_bypass(xlib, self.display, self.window, on);
        }
        self.fullscreen.store(on, Ordering::Relaxed);
    }

    /// Take or release the pointer to match what the engine and mouse ask for.
    /// Called at both ends of `pump_input_events`, so a release mid-drain
    /// ungrabs before the next frame.
    ///
    /// It duplicates Wayland's `sync_pointer_lock`, against ADR-024, because this
    /// backend computes deltas differently (warp and filter). ADR-028 plans to
    /// use `XI_RawMotion` and share the logic, keeping the warp path for servers
    /// that refuse `XIQueryVersion`, so `pointer_lock_decision` and
    /// `PointerLockState::locked_motion` are not where that work goes.
    fn sync_pointer_lock(&self) {
        let engine_wants = super::input::engine_wants_pointer_lock() == Some(true);

        let buttons = self.input.lock().unwrap_or_else(|e| e.into_inner()).buttons;

        // Read once: this runs twice per input pump, and `var_os` scans the
        // whole environment under its lock each time. `wayland/pointer_lock.rs`
        // caches the same three.
        static SWITCHES: std::sync::OnceLock<(bool, bool, bool)> = std::sync::OnceLock::new();
        let &(no_drag_lock, force, no_pointer_lock) = SWITCHES.get_or_init(|| {
            let on = |name| std::env::var_os(name).is_some();
            (on("CORDIAL_NO_DRAG_LOCK"), on("CORDIAL_FORCE_POINTER_LOCK"), on("CORDIAL_NO_POINTER_LOCK"))
        });

        if no_pointer_lock {
            self.release_pointer_lock();
            return;
        }

        let want = pointer_lock_decision(engine_wants, buttons, no_drag_lock, force);
        let held = self.pointer_lock.lock().unwrap_or_else(|e| e.into_inner()).locked;

        if want && !held {
            self.lock_pointer();
        } else if !want && held {
            self.release_pointer_lock();
        }
    }

    fn lock_pointer(&self) {
        let (width, height, _) = self.geometry();

        if width <= 0 || height <= 0 {
            return;
        }

        let centre = (width / 2, height / 2);
        let root = unsafe { (self.xlib.default_root_window)(self.display) };

        let mut root_return = 0;
        let mut child_return = 0;
        let mut root_x = 0;
        let mut root_y = 0;
        let mut win_x = 0;
        let mut win_y = 0;
        let mut mask = 0;

        let queried = unsafe {
            (self.xlib.query_pointer)(
                self.display,
                root,
                &mut root_return,
                &mut child_return,
                &mut root_x,
                &mut root_y,
                &mut win_x,
                &mut win_y,
                &mut mask,
            )
        };

        let saved_root = if queried != 0 { Some((root_x, root_y)) } else { None };

        // X11 CurrentTime is 0.
        // owner_events = True
        // pointer_mode = GrabModeAsync
        // keyboard_mode = GrabModeAsync
        let result = unsafe {
            (self.xlib.grab_pointer)(self.display, self.window, 1, 0x4 | 0x8 | 0x40, 1, 1, self.window, 0, 0)
        };

        if result != 0 {
            // Logged whatever `trace_mouse()` says: a refused grab is a real
            // failure of the lock the user asked for.
            tracing::warn!(target: "window", "X11 pointer lock was refused (XGrabPointer={result})");
            return;
        }

        {
            let mut state = self.pointer_lock.lock().unwrap_or_else(|e| e.into_inner());

            state.locked = true;
            state.ignore_next_warp = true;
            state.last = centre;
            state.centre = centre;
            state.saved_root = saved_root;
        }

        unsafe {
            (self.xlib.warp_pointer)(self.display, 0, self.window, 0, 0, 0, 0, centre.0, centre.1);
            (self.xlib.flush)(self.display);
            // Discard all motion queued before the warp took effect: it cannot
            // be told from real movement by position (#41). `XSync` puts it all
            // in our queue; discarding a fixed number leaked longer backlogs.
            (self.xlib.sync)(self.display, 0);
            let mut scratch = XEventBuf::new();
            let mut purged = 0u32;
            while (self.xlib.check_mask_event)(self.display, POINTER_MOTION_MASK, scratch.as_mut_ptr()) != 0 {
                purged += 1;
            }
            // The echo, if there was one, went with them.
            let mut state = self.pointer_lock.lock().unwrap_or_else(|e| e.into_inner());
            state.ignore_next_warp = false;
            if super::input::trace_mouse() {
                tracing::trace!(target: "input::mouse", "X11 pointer lock: discarded {purged} motion event(s) queued before the grab");
            }
        }

        super::input::MOUSE_MOTION.reset();

        if super::input::trace_mouse() {
            tracing::trace!(target: "input::mouse",
                "X11 pointer lock acquired at ({}, {})",
                centre.0,
                centre.1
            );
        }
    }

    fn release_pointer_lock(&self) {
        let (was_locked, saved_root) = {
            let mut state = self.pointer_lock.lock().unwrap_or_else(|e| e.into_inner());

            let was_locked = state.locked;
            let saved_root = state.saved_root.take();

            state.locked = false;
            state.ignore_next_warp = false;
            state.centre = (0, 0);

            (was_locked, saved_root)
        };

        if !was_locked {
            return;
        }

        unsafe {
            // X11 CurrentTime is 0.
            (self.xlib.ungrab_pointer)(self.display, 0);

            if let Some((x, y)) = saved_root {
                let root = (self.xlib.default_root_window)(self.display);

                (self.xlib.warp_pointer)(self.display, root, root, 0, 0, 0, 0, x, y);
            }

            (self.xlib.flush)(self.display);
        }

        super::input::MOUSE_MOTION.reset();
        // See the matching call in `lock_pointer` for why this is here too.

        if super::input::trace_mouse() {
            tracing::trace!(target: "input::mouse", "X11 pointer lock released");
        }
    }

    pub fn close(&self) {
        super::x11_text::close();
        // SAFETY: both handles came from this struct's own creation calls.
        unsafe {
            (self.xlib.destroy_window)(self.display, self.window);
            (self.xlib.flush)(self.display);
        }
    }
}

pub fn current() -> Option<&'static HostWindow> {
    WINDOW.get()
}

/// Whether the window manager has asked this window to close.
pub fn window_closed() -> bool {
    WINDOW_CLOSED.load(Ordering::Acquire)
}

/// `_NET_WM_BYPASS_COMPOSITOR`, only with `CORDIAL_COMPOSITOR_BYPASS=1`, because
/// its effect is unmeasured. Cleared on leaving fullscreen, so a compositor that
/// caches it does not keep treating a window as a scanout candidate.
///
/// SAFETY: `display` and `window` must be live handles from `xlib`.
unsafe fn set_compositor_bypass(xlib: &Xlib, display: Display, window: Window, on: bool) {
    static OPTED_IN: OnceLock<bool> = OnceLock::new();
    if !*OPTED_IN.get_or_init(|| std::env::var("CORDIAL_COMPOSITOR_BYPASS").as_deref() == Ok("1")) {
        return;
    }
    // SAFETY: `display` and `window` are live handles per this function's own
    // contract, stated above; the rest are ordinary xlib calls on them.
    unsafe {
        let property = (xlib.intern_atom)(display, c"_NET_WM_BYPASS_COMPOSITOR".as_ptr(), 0);
        let cardinal = (xlib.intern_atom)(display, c"CARDINAL".as_ptr(), 0);
        if property == 0 || cardinal == 0 {
            return;
        }
        // Format 32 takes a C `long` per item, whatever the platform's width.
        let value: c_ulong = on as c_ulong;
        (xlib.change_property)(
            display,
            window,
            property,
            cardinal,
            32,
            0, // PropModeReplace
            (&value as *const c_ulong).cast(),
            1,
        );
        (xlib.flush)(display);
    }
}

// ------------------------------------------------------------- input pump
//
// Mouse and keyboard, delivered through the AGDK `GameActivity` natives
// (`native/game_activity.cpp`). This must never block: it runs inside
// `looper::pump`, so the drain calls `XNextEvent` only after `XPending` has
// counted an event. See [`x11_pump_wakes`].

/// The common prefix of `XKeyEvent`, `XButtonEvent` and `XMotionEvent`, which
/// Xlib documents as identical. `detail` is keycode, button or is_hint according
/// to `type_`.
#[repr(C)]
struct XInputEvent {
    type_: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut c_void,
    window: c_ulong,
    root: c_ulong,
    subwindow: c_ulong,
    time: c_ulong,
    x: c_int,
    y: c_int,
    x_root: c_int,
    y_root: c_int,
    state: c_uint,
    detail: c_uint,
    same_screen: c_int,
}

// X11 event `type` values, from X.h.
const KEY_PRESS: c_int = 2;
const KEY_RELEASE: c_int = 3;
const MOTION_NOTIFY: c_int = 6;
const FOCUS_OUT: c_int = 10;
/// `XFocusChangeEvent.mode` when another client grabs the keyboard and when it
/// lets go, as a desktop does for a media key.
const NOTIFY_GRAB: c_int = 1;
const NOTIFY_UNGRAB: c_int = 2;
const BUTTON_PRESS: c_int = 4;
const BUTTON_RELEASE: c_int = 5;
const EXPOSE: c_int = 12;
const CONFIGURE_NOTIFY: c_int = 22;
const CLIENT_MESSAGE: c_int = 33;

/// Whether the X11 pump should drain the queue this tick. An idle socket does
/// not mean an empty queue (#167, ADR-028): libX11 batch-reads it, and Mesa's
/// Vulkan WSI reads it through xcb, so events sit client-side. `XPending` counts
/// them, `XQLength` does not. `CORDIAL_X11_DRAIN=0` restores the socket check.
fn x11_pump_wakes(ready: c_int, queued: c_int, queue_drain: bool) -> bool {
    ready > 0 || (queue_drain && queued > 0)
}

/// Whether the pump may count libX11's client-side queue when `poll` says the
/// connection is idle. Read once, like the switches in `input`. See
/// [`x11_pump_wakes`].
fn x11_queue_drain_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| !std::env::var_os("CORDIAL_X11_DRAIN").is_some_and(|v| v == "0"))
}

/// `XConfigureEvent`. Another distinct layout: it carries the window's new
/// geometry rather than a damaged rectangle.
#[repr(C)]
struct XConfigureEvent {
    type_: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut c_void,
    event: c_ulong,
    window: c_ulong,
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    border_width: c_int,
    above: c_ulong,
    override_redirect: c_int,
}

/// `XExposeEvent`, whose layout differs from `XInputEvent`.
#[repr(C)]
struct XExposeEvent {
    type_: c_int,
    serial: c_ulong,
    send_event: c_int,
    display: *mut c_void,
    window: c_ulong,
    x: c_int,
    y: c_int,
    width: c_int,
    height: c_int,
    /// How many more `Expose` events follow for the same repaint;
    /// `onSurfaceRedrawNeededNative` fires only at 0.
    count: c_int,
}

/// Storage for one `XEvent`, larger than any member of Xlib's union. Aligned to
/// 8, because members hold pointers and longs, and both Xlib's writes and our
/// `&XInputEvent` reads need it.
///
/// The accessors do not check the event type: every member is integers and a raw
/// pointer, so the wrong one reads nonsense, not memory that is not there.
#[repr(C, align(8))]
struct XEventBuf([u8; 256]);

const _: () = {
    use std::mem::{align_of, size_of};
    assert!(size_of::<XInputEvent>() <= size_of::<XEventBuf>());
    assert!(size_of::<XExposeEvent>() <= size_of::<XEventBuf>());
    assert!(size_of::<XConfigureEvent>() <= size_of::<XEventBuf>());
    assert!(align_of::<XInputEvent>() <= align_of::<XEventBuf>());
    assert!(align_of::<XExposeEvent>() <= align_of::<XEventBuf>());
    assert!(align_of::<XConfigureEvent>() <= align_of::<XEventBuf>());
};

impl XEventBuf {
    fn new() -> Self {
        Self([0; 256])
    }

    /// An `XClientMessageEvent` of format 32, laid out by hand: Xlib's union
    /// is large and only these fields matter.
    fn client_message(display: *mut c_void, window: Window, message_type: c_ulong, data: [c_long; 5]) -> Self {
        let mut e = Self::new();
        e.put(0, CLIENT_MESSAGE.to_ne_bytes());
        e.put(8, (1 as c_ulong).to_ne_bytes()); // serial
        e.put(16, (1 as c_int).to_ne_bytes()); // send_event
        e.put(24, (display as usize).to_ne_bytes());
        e.put(32, window.to_ne_bytes());
        e.put(40, message_type.to_ne_bytes());
        e.put(48, (32 as c_int).to_ne_bytes()); // format
        for (i, v) in data.iter().enumerate() {
            e.put(56 + i * 8, v.to_ne_bytes());
        }
        e
    }

    fn put<const N: usize>(&mut self, at: usize, bytes: [u8; N]) {
        self.0[at..at + N].copy_from_slice(&bytes);
    }

    fn as_mut_ptr(&mut self) -> *mut c_void {
        self.0.as_mut_ptr().cast()
    }

    /// The `type` every member starts with.
    fn kind(&self) -> c_int {
        let b = &self.0;
        c_int::from_ne_bytes([b[0], b[1], b[2], b[3]])
    }

    fn input(&self) -> &XInputEvent {
        // SAFETY: in bounds and aligned, asserted above; initialised by `new`;
        // and any bytes are a valid `XInputEvent`.
        unsafe { &*self.0.as_ptr().cast() }
    }

    fn expose(&self) -> &XExposeEvent {
        // SAFETY: as `input`.
        unsafe { &*self.0.as_ptr().cast() }
    }

    fn configure(&self) -> &XConfigureEvent {
        // SAFETY: as `input`.
        unsafe { &*self.0.as_ptr().cast() }
    }

    /// Whether an `XFocusChangeEvent` only says that another client grabbed the
    /// keyboard or let go of it. The focus itself has not moved: a change made
    /// during a grab has another mode. Letting go sends a `FocusOut` too, to the
    /// window under the pointer.
    fn is_keyboard_grab(&self) -> bool {
        // `mode` follows the window at 32.
        let mode = c_int::from_ne_bytes(std::array::from_fn(|i| self.0[40 + i]));
        matches!(mode, NOTIFY_GRAB | NOTIFY_UNGRAB)
    }

    /// `message_type` and the first data word of an `XClientMessageEvent`.
    fn client_message_head(&self) -> (c_ulong, c_ulong) {
        let word = |at: usize| c_ulong::from_ne_bytes(std::array::from_fn(|i| self.0[at + i]));
        (word(40), word(56))
    }
}

// X11 modifier bits (X.h) actually consulted below.
const SHIFT_MASK: c_uint = 1 << 0;
const LOCK_MASK: c_uint = 1 << 1; // Caps Lock
const CONTROL_MASK: c_uint = 1 << 2;
const MOD1_MASK: c_uint = 1 << 3; // Alt, on essentially every layout in practice

use super::input::{META_ALT_ON, META_CAPS_LOCK_ON, META_CTRL_ON, META_SHIFT_ON};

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

// Shared with the Wayland backend, keysym table included, since X11 and XKB
// keysyms use the same numbering.
use super::input::{
    deliver_key, deliver_mouse, deliver_mouse_button, deliver_surface_redraw, edit_text_buffer, keysym_to_android,
    pass_key_event, pass_mouse_button, pass_mouse_move, pass_text, report_keyboard_state, Caret, Edit,
    ACTION_HOVER_MOVE, ACTION_MOVE, BUTTON_BACK, BUTTON_FORWARD, BUTTON_PRIMARY, BUTTON_SECONDARY, BUTTON_TERTIARY,
};

/// X11 numbers buttons 1/2/3 left/middle/right, but Android puts secondary
/// (right) before tertiary. 8/9 are back/forward. 4-7 are the wheel, handled by
/// [`x11_button_to_wheel`], and must not fall through to here.
fn x11_button_to_android(button: c_uint) -> Option<i32> {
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
/// unit [`super::input::wheel`] takes.
fn x11_button_to_wheel(button: c_uint) -> Option<(f32, f32)> {
    match button {
        4 => Some((0.0, 1.0)),
        5 => Some((0.0, -1.0)),
        6 => Some((-1.0, 0.0)),
        7 => Some((1.0, 0.0)),
        _ => None,
    }
}

// `*mut c_void` to match the `poll` declaration in `bionic`, or rustc warns
// `clashing_extern_declarations`.
unsafe extern "C" {
    fn poll(fds: *mut c_void, nfds: c_ulong, timeout_ms: c_int) -> c_int;
}
#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}
const POLLIN: i16 = 0x001;

/// Whether an `Expose` is the last of its batch (`count` is how many follow).
fn is_final_expose(count: c_int) -> bool {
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
                super::input::wheel(handle, ev.x as f32, ev.y as f32, hscroll, vscroll, now);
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

                    if super::input::trace_mouse() {
                        tracing::trace!(target: "input::mouse",
                            "X11 pointer lock: motion at ({}, {}) -> delta ({dx}, {dy}), re-warping to ({cx}, {cy})",
                            ev.x, ev.y
                        );
                    }

                    // A pixel here is about one count of the mouse whatever the
                    // desktop's scale, unlike Wayland's motion, which grows with
                    // it. Undo the division by density on the way out, or the
                    // camera turns half as fast at 200%.
                    let [dx, dy] = [dx, dy].map(|v| v as f32 * super::density_scale());
                    super::input::pass_mouse_move_delta(cx as f32, cy as f32, dx, dy);

                    let mut state = self.pointer_lock.lock().unwrap_or_else(|e| e.into_inner());

                    state.ignore_next_warp = true;
                    drop(state);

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
                self.set_fullscreen(!self.fullscreen.load(Ordering::Relaxed));
            }
            return true;
        }
        if keyval == 0xff1b {
            let now = self.now_ms();
            let handle = super::x11_text::active_handle();
            if let Some(android) = keysym_to_android(keyval as c_ulong) {
                if handle != 0 {
                    deliver_key(handle, down, android, keycode as i32, meta, 0, 0, now, now);
                }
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
                self.set_fullscreen(!self.fullscreen.load(Ordering::Relaxed));
            }
            return;
        }

        if super::input::trace_text() {
            // `text=` is a length unless `CORDIAL_TRACE_TEXT_SHOW_PASSWORDS=1`:
            // one character at a time is still a password, printed slowly.
            tracing::trace!(target: "input::text",
                "key {} keysym={keysym:#x} text={} keycode={:?} focus={:?}",
                if down { "down" } else { "up" },
                super::input::redacted(typed_text),
                keysym_to_android(keysym),
                cordial_linker_sys::game_activity::focused_textbox(),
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
            super::trace(format_args!("unmapped X11 keysym {keysym:#x}"));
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
            let Some(which) = cordial_linker_sys::game_activity::focused_textbox() else {
                return;
            };
            // The editor window owns the text while it holds the keyboard. A key
            // that arrives anyway must not also be inserted here, or every
            // character goes in twice.
            if super::x11_text::owns_keyboard() {
                return;
            }
            // Ctrl+V, before anything reads the character. No engine call is
            // involved: on Android the `EditText` handles paste and the engine
            // only sees text arrive, so this is an insert on the same path.
            if super::input::is_paste_shortcut(keysym, meta) {
                if let Err(e) = super::clipboard::paste_into_engine(handle) {
                    super::trace(format_args!("clipboard paste failed: {e}"));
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
                let _ = cordial_linker_sys::game_activity::text_input(handle, &contents, caret, caret);
                pass_text(which, &contents, caret);
                deliver_surface_redraw(handle);
            }
        }
    }

    /// Drain and deliver whatever X11 input is already queued, then return.
    /// See the module-level comment above for why this never blocks.
    fn pump_input_events(&self, handle: i64) {
        self.sync_pointer_lock();

        // GTK first: a keystroke in the editor arrives on GTK's connection and
        // becomes an edit here. Ahead of the early return so an idle pump runs it.
        super::x11_text::pump(handle);

        // Before draining input: if the engine has opened or closed an editor
        // since last time, acknowledge it. Cheap — an atomic load and a
        // comparison unless something actually changed.
        if super::input::keyboard_report_enabled() {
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
                        if super::input::trace_mouse() || super::input::trace_text() {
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
        super::set_screen_px(width, height);
        if let Err(e) = cordial_linker_sys::game_activity::surface_resized(handle, format, width, height) {
            super::trace(format_args!("surface resize failed: {e}"));
        }
    }
}

/// Drain and deliver whatever host input is queued, for the current window (if
/// one is open — the loader/asset-only paths that never call `open()` make
/// this a no-op).
pub fn pump_input_events(handle: i64) {
    super::input::note_pump_tick();
    if let Some(w) = current() {
        let started = std::time::Instant::now();
        w.pump_input_events(handle);
        // No GTK main loop is iterated on this path, so none of it is GTK's.
        super::input::note_pump_phases(0, started.elapsed().as_millis() as u64);
    }
}

// ------------------------------------------------------- ANativeWindow_*

/// The `ANativeWindow*` handed to the engine: there is one window, so it is the
/// `HostWindow` itself, and `acquire`/`release` are no-ops.
fn handle() -> *mut c_void {
    WINDOW.get().map_or(std::ptr::null_mut(), |w| w as *const HostWindow as *mut c_void)
}

fn as_window(p: *mut c_void) -> Option<&'static HostWindow> {
    (!p.is_null()).then(|| WINDOW.get()).flatten()
}

extern "C" fn native_window_from_surface(_env: *mut c_void, _surface: *mut c_void) -> *mut c_void {
    // The Java `Surface` has no state, so the single window is the answer.
    let w = handle();
    // The pointer is traced: a null here makes later steps fail for reasons that
    // look unrelated.
    super::trace(format_args!("ANativeWindow_fromSurface -> {w:?}"));
    w
}

extern "C" fn native_window_acquire(window: *mut c_void) {
    let _ = window;
}

extern "C" fn native_window_release(window: *mut c_void) {
    let _ = window;
}

extern "C" fn native_window_get_width(window: *mut c_void) -> i32 {
    as_window(window).map_or(0, |w| w.geometry().0)
}

extern "C" fn native_window_get_height(window: *mut c_void) -> i32 {
    as_window(window).map_or(0, |w| w.geometry().1)
}

extern "C" fn native_window_get_format(window: *mut c_void) -> i32 {
    as_window(window).map_or(0, |w| w.geometry().2)
}

/// The buffer size and format the engine wants. They are only recorded and
/// reported back, since the EGL surface is sized by the X window.
extern "C" fn native_window_set_buffers_geometry(window: *mut c_void, width: i32, height: i32, format: i32) -> i32 {
    let Some(w) = as_window(window) else {
        return -22; // -EINVAL
    };
    let mut g = w.buffers.lock().unwrap_or_else(|e| e.into_inner());
    // Zero means "whatever the window is", per the API.
    if width > 0 {
        g.width = width;
    }
    if height > 0 {
        g.height = height;
    }
    if format > 0 {
        g.format = format;
    }
    0
}

/// Software access to the window's pixels, not on Roblox's GLES path. It fails
/// rather than hand out a buffer whose writes would be silently discarded.
extern "C" fn native_window_lock(_window: *mut c_void, _buffer: *mut c_void, _dirty: *mut c_void) -> i32 {
    -38 // -ENOSYS
}

extern "C" fn native_window_unlock_and_post(_window: *mut c_void) -> i32 {
    -38 // -ENOSYS
}

/// `eglCreateWindowSurface` with the native window translated: Android's EGL
/// takes an `ANativeWindow*`, the host's a `Window` XID, and passing the pointer
/// gives `EGL_BAD_ALLOC`. There is one window, so it is replaced unconditionally.
extern "C" fn egl_create_window_surface(
    dpy: *mut c_void,
    config: *mut c_void,
    _native_window: *mut c_void,
    attribs: *mut c_void,
) -> *mut c_void {
    crate::android::glcount::CREATE_WINDOW_SURFACE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    type Fn_ = extern "C" fn(*mut c_void, *mut c_void, c_ulong, *mut c_void) -> *mut c_void;
    // SAFETY: EGL's signature for this name. libEGL is in the global scope by the
    // time the engine reaches this call.
    let Some(f) = (unsafe { crate::bionic::host_fn::<Fn_>(c"eglCreateWindowSurface") }) else {
        return std::ptr::null_mut();
    };
    let win = current().map(|w| w.egl_native_window()).unwrap_or(0);
    f(dpy, config, win, attribs)
}

/// `eglSwapInterval` clamped to 0. Honouring the engine's 1 on Xwayland blocked
/// every `eglSwapBuffers` for a second, the ~1 fps GLES fallback
/// (`docs/analysis/log-window-graphics.md`). Done here rather than with
/// `vblank_mode=0`, which would affect every GL user in the process; the engine
/// still paces itself.
///
/// On Wayland the wait is for a `wl_surface.frame` callback that the blocked
/// render thread never dispatches, and the window stays blank for ever.
pub(super) extern "C" fn egl_swap_interval(dpy: *mut c_void, _interval: c_int) -> u32 {
    type Fn_ = extern "C" fn(*mut c_void, c_int) -> u32;
    // SAFETY: EGL's signature for this name. libEGL is in the global scope by the
    // time the engine reaches this call.
    let Some(f) = (unsafe { crate::bionic::host_fn::<Fn_>(c"eglSwapInterval") }) else { return 0 };
    f(dpy, 0)
}

// The `NativeInputInterface` natives, the text-entry state machine, and
// `set_input_natives` itself have all moved to `input` — see its module
// doc. `dispatch_key`, above, calls back into them by name.

pub fn overrides() -> Vec<(&'static str, *mut c_void)> {
    macro_rules! f {
        ($name:literal, $fn:expr) => {
            ($name, $fn as *const () as *mut c_void)
        };
    }
    vec![
        f!("ANativeWindow_fromSurface", native_window_from_surface),
        f!("ANativeWindow_acquire", native_window_acquire),
        f!("ANativeWindow_release", native_window_release),
        f!("ANativeWindow_getWidth", native_window_get_width),
        f!("ANativeWindow_getHeight", native_window_get_height),
        f!("ANativeWindow_getFormat", native_window_get_format),
        f!("ANativeWindow_setBuffersGeometry", native_window_set_buffers_geometry),
        f!("ANativeWindow_lock", native_window_lock),
        f!("ANativeWindow_unlockAndPost", native_window_unlock_and_post),
        f!("eglCreateWindowSurface", egl_create_window_surface),
        f!("eglSwapInterval", egl_swap_interval),
    ]
}

/// The character a key typed when `XLookupString`, which only produces Latin-1,
/// returned nothing (a Cyrillic layout, say). Never over bytes Xlib produced,
/// and never under Control or Alt, or Ctrl+A inserts an `a`.
fn keysym_text_fallback(lookup_len: c_int, x11_state: c_uint, keysym: c_ulong) -> Option<char> {
    const CONTROL_MASK: c_uint = 1 << 2;
    const MOD1_MASK: c_uint = 1 << 3;
    if lookup_len > 0 || x11_state & (CONTROL_MASK | MOD1_MASK) != 0 {
        return None;
    }
    super::input::keysym_to_char(keysym).filter(|c| !c.is_control())
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let desktop = include_str!("../../../../packaging/io.github.luohoa97.Cordial.desktop");
        let declared = desktop
            .lines()
            .find_map(|l| l.strip_prefix("StartupWMClass="))
            .expect("desktop entry declares StartupWMClass");
        assert_eq!(declared.trim(), WM_RES_CLASS);
    }
}
