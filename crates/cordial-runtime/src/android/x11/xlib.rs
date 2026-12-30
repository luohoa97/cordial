//! Xlib as it is loaded at run time, and its structs.

use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void};
use std::sync::atomic::AtomicBool;
use std::sync::OnceLock;

use super::events::CLIENT_MESSAGE;
use super::{Display, HostWindow, Window};
use crate::ffi_util::HostLibrary;

pub(super) struct Xlib {
    pub(super) init_threads: unsafe extern "C" fn() -> c_int,
    pub(super) open_display: unsafe extern "C" fn(*const c_char) -> Display,
    pub(super) default_root_window: unsafe extern "C" fn(Display) -> Window,
    pub(super) create_simple_window:
        unsafe extern "C" fn(Display, Window, c_int, c_int, u32, u32, u32, c_ulong, c_ulong) -> Window,
    pub(super) map_window: unsafe extern "C" fn(Display, Window) -> c_int,
    pub(super) set_wm_normal_hints: unsafe extern "C" fn(Display, Window, *mut XSizeHints),
    pub(super) set_class_hint: unsafe extern "C" fn(Display, Window, *mut XClassHint) -> c_int,
    #[allow(clippy::type_complexity)]
    pub(super) get_window_property: unsafe extern "C" fn(
        Display,
        Window,
        c_ulong,
        c_long,
        c_long,
        c_int,
        c_ulong,
        *mut c_ulong,
        *mut c_int,
        *mut c_ulong,
        *mut c_ulong,
        *mut *mut c_void,
    ) -> c_int,
    pub(super) free: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(super) set_wm_hints: unsafe extern "C" fn(Display, Window, *mut XWMHints) -> c_int,
    pub(super) move_window: unsafe extern "C" fn(Display, Window, c_int, c_int) -> c_int,
    pub(super) intern_atom: unsafe extern "C" fn(Display, *const c_char, c_int) -> c_ulong,
    pub(super) set_wm_protocols: unsafe extern "C" fn(Display, Window, *mut c_ulong, c_int) -> c_int,
    pub(super) change_property:
        unsafe extern "C" fn(Display, Window, c_ulong, c_ulong, c_int, c_int, *const u8, c_int) -> c_int,
    pub(super) send_event: unsafe extern "C" fn(Display, Window, c_int, c_long, *mut c_void) -> c_int,
    pub(super) sync: unsafe extern "C" fn(Display, c_int) -> c_int,
    pub(super) store_name: unsafe extern "C" fn(Display, Window, *const c_char) -> c_int,
    /// A value from the server's resource database. Xlib owns the string.
    pub(super) get_default: unsafe extern "C" fn(Display, *const c_char, *const c_char) -> *const c_char,
    pub(super) flush: unsafe extern "C" fn(Display) -> c_int,
    pub(super) destroy_window: unsafe extern "C" fn(Display, Window) -> c_int,
    // ---- input, added for keyboard/mouse delivery ----
    pub(super) select_input: unsafe extern "C" fn(Display, Window, c_long),
    pub(super) connection_number: unsafe extern "C" fn(Display) -> c_int,
    pub(super) pending: unsafe extern "C" fn(Display) -> c_int,
    pub(super) next_event: unsafe extern "C" fn(Display, *mut c_void) -> c_int,
    /// `XPeekEvent`, only ever called after `pending` has said an event is
    /// queued, so it cannot block. It is how a server-generated auto-repeat is
    /// told apart from a person tapping a key twice; see [`super::events::is_autorepeat_pair`].
    pub(super) peek_event: unsafe extern "C" fn(Display, *mut c_void) -> c_int,
    /// `XCheckMaskEvent`: removes one queued event matching a mask without
    /// blocking. Used once, to throw away the motion that was already queued
    /// when the pointer lock engaged; see [`HostWindow::lock_pointer`].
    pub(super) check_mask_event: unsafe extern "C" fn(Display, c_long, *mut c_void) -> c_int,
    /// `XkbSetDetectableAutoRepeat`, which libX11 exports from the XKB part of
    /// itself. Optional because a missing symbol must fall back to pairing
    /// rather than stop the window opening.
    pub(super) detectable_autorepeat: Option<unsafe extern "C" fn(Display, c_int, *mut c_int) -> c_int>,

    pub(super) grab_pointer:
        unsafe extern "C" fn(Display, Window, c_int, c_uint, c_int, c_int, Window, c_ulong, c_ulong) -> c_int,
    pub(super) ungrab_pointer: unsafe extern "C" fn(Display, c_ulong) -> c_int,
    pub(super) warp_pointer:
        unsafe extern "C" fn(Display, Window, Window, c_int, c_int, c_uint, c_uint, c_int, c_int) -> c_int,
    pub(super) query_pointer: unsafe extern "C" fn(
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
    pub(super) lookup_string: unsafe extern "C" fn(*mut c_void, *mut c_char, c_int, *mut c_ulong, *mut c_void) -> c_int,
    // ---- cursor, so the host pointer does not double the engine's own ----
    pub(super) create_bitmap_from_data: unsafe extern "C" fn(Display, Window, *const c_char, c_uint, c_uint) -> c_ulong,
    pub(super) create_pixmap_cursor:
        unsafe extern "C" fn(Display, c_ulong, c_ulong, *mut XColor, *mut XColor, c_uint, c_uint) -> c_ulong,
    pub(super) define_cursor: unsafe extern "C" fn(Display, Window, c_ulong) -> c_int,
    pub(super) free_pixmap: unsafe extern "C" fn(Display, c_ulong) -> c_int,
}

/// `XColor`. Only the pixel/RGB prefix is read by `XCreatePixmapCursor`, but the
/// whole struct has to be the right size because Xlib writes through the pointer.
#[repr(C)]
pub(super) struct XColor {
    pub(super) pixel: c_ulong,
    pub(super) red: u16,
    pub(super) green: u16,
    pub(super) blue: u16,
    pub(super) flags: c_char,
    pub(super) pad: c_char,
}

impl Xlib {
    pub(super) fn load() -> Result<Self, String> {
        // SAFETY: libX11, and each name below is one of its documented exports,
        // declared on the struct above with its Xlib signature.
        unsafe {
            let lib = HostLibrary::open(c"libX11.so.6")?;
            Ok(Xlib {
                init_threads: lib.function(c"XInitThreads")?,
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
                get_window_property: lib.function(c"XGetWindowProperty")?,
                free: lib.function(c"XFree")?,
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

#[derive(Clone, Copy)]
pub(super) struct Geometry {
    pub(super) width: i32,
    pub(super) height: i32,
    pub(super) format: i32,
}

// SAFETY: the window and display live for the process, and `open` calls `XInitThreads`
// first, so Xlib locks the display for each call. A libX11 built without locking is only
// warned about.
unsafe impl Send for HostWindow {}

// SAFETY: as `Send`.
unsafe impl Sync for HostWindow {}

pub(super) static WINDOW: OnceLock<HostWindow> = OnceLock::new();

/// Set on `WM_DELETE_WINDOW`, and read through `android::window_closed` by
/// `looper::asked_to_stop`. A flag rather than a call into the pump, so
/// `CORDIAL_NO_CLOSE_EXIT` gates X11 and Wayland closes alike.
pub(super) static WINDOW_CLOSED: AtomicBool = AtomicBool::new(false);

/// `XSizeHints`. Only the leading fields matter here, but the struct has to be
/// the full size Xlib expects or `XSetWMNormalHints` reads past the end.
#[repr(C)]
pub(super) struct XSizeHints {
    pub(super) flags: c_long,
    pub(super) x: c_int,
    pub(super) y: c_int,
    pub(super) width: c_int,
    pub(super) height: c_int,
    pub(super) min_width: c_int,
    pub(super) min_height: c_int,
    pub(super) max_width: c_int,
    pub(super) max_height: c_int,
    pub(super) width_inc: c_int,
    pub(super) height_inc: c_int,
    pub(super) min_aspect_x: c_int,
    pub(super) min_aspect_y: c_int,
    pub(super) max_aspect_x: c_int,
    pub(super) max_aspect_y: c_int,
    pub(super) base_width: c_int,
    pub(super) base_height: c_int,
    pub(super) win_gravity: c_int,
}

/// `WM_CLASS`, whose second element must match `StartupWMClass` in
/// `packaging/io.github.luohoa97.Cordial.desktop`, or the window is unnamed in
/// capture pickers and a second taskbar entry (ADR-009).
pub(super) const WM_RES_NAME: &str = "cordial";

pub(super) const WM_RES_CLASS: &str = "Cordial";

#[repr(C)]
pub(super) struct XClassHint {
    pub(super) res_name: *mut c_char,
    pub(super) res_class: *mut c_char,
}

#[repr(C)]
pub(super) struct XWMHints {
    pub(super) flags: c_long,
    pub(super) input: c_int,
    pub(super) initial_state: c_int,
    pub(super) icon_pixmap: c_ulong,
    pub(super) icon_window: Window,
    pub(super) icon_x: c_int,
    pub(super) icon_y: c_int,
    pub(super) icon_mask: c_ulong,
    pub(super) window_group: c_ulong,
}

/// The common prefix of `XKeyEvent`, `XButtonEvent` and `XMotionEvent`, which
/// Xlib documents as identical. `detail` is keycode, button or is_hint according
/// to `type_`.
#[repr(C)]
pub(super) struct XInputEvent {
    pub(super) type_: c_int,
    pub(super) serial: c_ulong,
    pub(super) send_event: c_int,
    pub(super) display: *mut c_void,
    pub(super) window: c_ulong,
    pub(super) root: c_ulong,
    pub(super) subwindow: c_ulong,
    pub(super) time: c_ulong,
    pub(super) x: c_int,
    pub(super) y: c_int,
    pub(super) x_root: c_int,
    pub(super) y_root: c_int,
    pub(super) state: c_uint,
    pub(super) detail: c_uint,
    pub(super) same_screen: c_int,
}

/// `XFocusChangeEvent.mode` when another client grabs the keyboard and when it
/// lets go, as a desktop does for a media key.
const NOTIFY_GRAB: c_int = 1;

const NOTIFY_UNGRAB: c_int = 2;

/// `XConfigureEvent`. Another distinct layout: it carries the window's new
/// geometry rather than a damaged rectangle.
#[repr(C)]
pub(super) struct XConfigureEvent {
    pub(super) type_: c_int,
    pub(super) serial: c_ulong,
    pub(super) send_event: c_int,
    pub(super) display: *mut c_void,
    pub(super) event: c_ulong,
    pub(super) window: c_ulong,
    pub(super) x: c_int,
    pub(super) y: c_int,
    pub(super) width: c_int,
    pub(super) height: c_int,
    pub(super) border_width: c_int,
    pub(super) above: c_ulong,
    pub(super) override_redirect: c_int,
}

/// `XExposeEvent`, whose layout differs from `XInputEvent`.
#[repr(C)]
pub(super) struct XExposeEvent {
    pub(super) type_: c_int,
    pub(super) serial: c_ulong,
    pub(super) send_event: c_int,
    pub(super) display: *mut c_void,
    pub(super) window: c_ulong,
    pub(super) x: c_int,
    pub(super) y: c_int,
    pub(super) width: c_int,
    pub(super) height: c_int,
    /// How many more `Expose` events follow for the same repaint;
    /// `onSurfaceRedrawNeededNative` fires only at 0.
    pub(super) count: c_int,
}

/// Storage for one `XEvent`, larger than any member of Xlib's union. Aligned to
/// 8, because members hold pointers and longs, and both Xlib's writes and our
/// `&XInputEvent` reads need it.
///
/// The accessors do not check the event type: every member is integers and a raw
/// pointer, so the wrong one reads nonsense, not memory that is not there.
#[repr(C, align(8))]
pub(super) struct XEventBuf([u8; 256]);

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
    pub(super) fn new() -> Self {
        Self([0; 256])
    }

    /// An `XClientMessageEvent` of format 32, laid out by hand: Xlib's union
    /// is large and only these fields matter.
    pub(super) fn client_message(
        display: *mut c_void,
        window: Window,
        message_type: c_ulong,
        data: [c_long; 5],
    ) -> Self {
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

    pub(super) fn put<const N: usize>(&mut self, at: usize, bytes: [u8; N]) {
        self.0[at..at + N].copy_from_slice(&bytes);
    }

    pub(super) fn as_mut_ptr(&mut self) -> *mut c_void {
        self.0.as_mut_ptr().cast()
    }

    /// The `type` every member starts with.
    pub(super) fn kind(&self) -> c_int {
        let b = &self.0;
        c_int::from_ne_bytes([b[0], b[1], b[2], b[3]])
    }

    pub(super) fn input(&self) -> &XInputEvent {
        // SAFETY: in bounds and aligned, asserted above; initialised by `new`;
        // and any bytes are a valid `XInputEvent`.
        unsafe { &*self.0.as_ptr().cast() }
    }

    pub(super) fn expose(&self) -> &XExposeEvent {
        // SAFETY: as `input`.
        unsafe { &*self.0.as_ptr().cast() }
    }

    pub(super) fn configure(&self) -> &XConfigureEvent {
        // SAFETY: as `input`.
        unsafe { &*self.0.as_ptr().cast() }
    }

    /// Whether an `XFocusChangeEvent` only says that another client grabbed the
    /// keyboard or let go of it. The focus itself has not moved: a change made
    /// during a grab has another mode. Letting go sends a `FocusOut` too, to the
    /// window under the pointer.
    pub(super) fn is_keyboard_grab(&self) -> bool {
        // `mode` follows the window at 32.
        let mode = c_int::from_ne_bytes(std::array::from_fn(|i| self.0[40 + i]));
        matches!(mode, NOTIFY_GRAB | NOTIFY_UNGRAB)
    }

    /// `message_type` and the first data word of an `XClientMessageEvent`.
    pub(super) fn client_message_head(&self) -> (c_ulong, c_ulong) {
        let word = |at: usize| c_ulong::from_ne_bytes(std::array::from_fn(|i| self.0[at + i]));
        (word(40), word(56))
    }
}
