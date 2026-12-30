//! The X11 host window: opening it, and what it answers about itself. Xlib is
//! loaded with `dlopen`, so machines with no display libraries can still run the
//! loader and asset tests, and "no window" is a runtime condition.

use std::ffi::{c_int, c_long, c_ulong, c_void};
use std::sync::atomic::Ordering;
use std::sync::Mutex;

mod events;
mod native_window;
mod placement;
mod pointer_lock;
mod xlib;

use events::{use_detectable_autorepeat, InputState};
pub use native_window::overrides;
use placement::{
    map_and_place, monitors, placement, scale_from_xft_dpi, scaled_size, set_compositor_bypass, set_window_properties,
};
use pointer_lock::{hide_host_cursor, PointerLockState};
use xlib::{Geometry, XEventBuf, Xlib, WINDOW, WINDOW_CLOSED};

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
    /// Pixels per logical unit, read once at `open`. See [`scale_from_xft_dpi`].
    scale: f32,
    /// Whether the server reports auto-repeat as presses alone. If not, a
    /// repeat's release has to be recognised by its neighbour, see
    /// [`events::is_autorepeat_pair`].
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
    // Mesa and the engine's threads get this display too. libX11 1.8 can do this
    // by itself when it loads, but older ones do not.
    // SAFETY: takes nothing, and may be called again.
    if unsafe { (xlib.init_threads)() } == 0 {
        tracing::warn!(target: "window", "this libX11 has no locking, so two threads using the window may crash");
    }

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

    /// Whether the window is fullscreen now. Read from the server and not
    /// remembered: a window manager can end it by itself, as i3 does when another
    /// window takes the focus, and F11 would then do nothing the first time.
    pub fn is_fullscreen(&self) -> bool {
        const XA_ATOM: c_ulong = 4;
        let xlib = &self.xlib;
        // SAFETY: this struct's own live handles and valid out-pointers. Xlib
        // returns 32-bit items as an array of `c_ulong`, `n` long, to be freed.
        unsafe {
            let name = |s: &std::ffi::CStr| (xlib.intern_atom)(self.display, s.as_ptr(), 0);
            let (state, fs) = (name(c"_NET_WM_STATE"), name(c"_NET_WM_STATE_FULLSCREEN"));
            let (mut kind, mut format, mut n, mut left) = (0, 0, 0, 0);
            let mut data = std::ptr::null_mut();
            let rc = (xlib.get_window_property)(
                self.display,
                self.window,
                state,
                0,
                64,
                0,
                XA_ATOM,
                &mut kind,
                &mut format,
                &mut n,
                &mut left,
                &mut data,
            );
            if rc != 0 || data.is_null() {
                return false;
            }
            let found = format == 32 && std::slice::from_raw_parts(data as *const c_ulong, n as usize).contains(&fs);
            (xlib.free)(data);
            found
        }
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

/// `eglSwapInterval` clamped to 0. Honouring the engine's 1 on Xwayland blocks
/// every `eglSwapBuffers` for a second, a ~1 fps GLES fallback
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

#[cfg(test)]
mod tests;
