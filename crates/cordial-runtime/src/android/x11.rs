//! A host window, and `ANativeWindow_*` over it: the ten entry points Roblox
//! imports, implemented against an X11 window. X11 is loaded with `dlopen`, so
//! machines with no display libraries can still run the loader and asset tests,
//! and "no window" is a runtime condition.

use std::ffi::{c_char, c_int, c_long, c_uint, c_ulong, c_void, CString};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

use crate::ffi_util::HostLibrary;

mod xlib;
mod placement;
mod pointer_lock;
mod events;
use xlib::{Xlib, Geometry, WINDOW, WINDOW_CLOSED, XEventBuf, _};
use placement::{placement, monitors, scale_from_xft_dpi, scaled_size, set_window_properties, map_and_place, set_compositor_bypass};
use pointer_lock::{PointerLockState, hide_host_cursor};
use events::{InputState, use_detectable_autorepeat};

/// Android pixel formats, from `android/native_window.h`.
pub const WINDOW_FORMAT_RGBA_8888: i32 = 1;

type Display = *mut c_void;
type Window = c_ulong;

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

/// The open display, so `window_origin` can query monitors on the same
/// connection rather than opening a second one for a single call.
static CURRENT_DISPLAY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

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

// ------------------------------------------------------------- input pump
//
// Mouse and keyboard, delivered through the AGDK `GameActivity` natives
// (`native/game_activity.cpp`). This must never block: it runs inside
// `looper::pump`, so the drain calls `XNextEvent` only after `XPending` has
// counted an event. See [`x11_pump_wakes`].

const CLIENT_MESSAGE: c_int = 33;

// Caps Lock
// Alt, on essentially every layout in practice

use super::input::{META_ALT_ON, META_CAPS_LOCK_ON, META_CTRL_ON, META_SHIFT_ON};

// Shared with the Wayland backend, keysym table included, since X11 and XKB
// keysyms use the same numbering.
use super::input::{
    deliver_key, deliver_mouse, deliver_mouse_button, deliver_surface_redraw, edit_text_buffer, keysym_to_android,
    pass_key_event, pass_mouse_button, pass_mouse_move, pass_text, report_keyboard_state, Caret, Edit,
    ACTION_HOVER_MOVE, ACTION_MOVE, BUTTON_BACK, BUTTON_FORWARD, BUTTON_PRIMARY, BUTTON_SECONDARY, BUTTON_TERTIARY,
};

// `*mut c_void` to match the `poll` declaration in `bionic`, or rustc warns
// `clashing_extern_declarations`.
unsafe extern "C" {
    fn poll(fds: *mut c_void, nfds: c_ulong, timeout_ms: c_int) -> c_int;
}
impl HostWindow {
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

#[cfg(test)]
mod tests;
