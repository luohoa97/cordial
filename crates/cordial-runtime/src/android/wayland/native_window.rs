//! The `ANativeWindow_*` and EGL entry points the engine is given.

use std::ffi::{c_char, c_int, c_void};
use std::sync::atomic::Ordering;

use super::libs::dlsym;
use super::{current, WaylandWindow, WINDOW};

// ------------------------------------------------------------- ANativeWindow_*
//
// Identical shape to `window.rs`'s X11 implementation — see its comments for
// the reasoning behind each of these; nothing here differs except which
// backend's singleton is read.

fn handle_ptr() -> *mut c_void {
    WINDOW.get().map_or(std::ptr::null_mut(), |w| w as *const WaylandWindow as *mut c_void)
}

fn as_window(p: *mut c_void) -> Option<&'static WaylandWindow> {
    (!p.is_null()).then(|| WINDOW.get()).flatten()
}

extern "C" fn native_window_from_surface(_env: *mut c_void, _surface: *mut c_void) -> *mut c_void {
    let w = handle_ptr();
    super::trace(format_args!("wayland: ANativeWindow_fromSurface -> {w:?}"));
    w
}
extern "C" fn native_window_acquire(_window: *mut c_void) {}
extern "C" fn native_window_release(_window: *mut c_void) {}
extern "C" fn native_window_get_width(window: *mut c_void) -> i32 {
    as_window(window).map_or(0, |w| w.geometry().0)
}
extern "C" fn native_window_get_height(window: *mut c_void) -> i32 {
    as_window(window).map_or(0, |w| w.geometry().1)
}
extern "C" fn native_window_get_format(window: *mut c_void) -> i32 {
    as_window(window).map_or(0, |w| w.geometry().2)
}
extern "C" fn native_window_set_buffers_geometry(window: *mut c_void, width: i32, height: i32, format: i32) -> i32 {
    let Some(w) = as_window(window) else { return -22 }; // -EINVAL
    let mut g = w.buffers.lock().unwrap_or_else(|e| e.into_inner());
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
extern "C" fn native_window_lock(_window: *mut c_void, _buffer: *mut c_void, _dirty: *mut c_void) -> i32 {
    -38 // -ENOSYS — Roblox renders through GLES/Vulkan, never this path.
}
extern "C" fn native_window_unlock_and_post(_window: *mut c_void) -> i32 {
    -38
}

/// `eglCreateWindowSurface`, with the native window substituted for a real
/// `wl_egl_window*` — the Wayland equivalent of `window.rs`'s XID
/// substitution; see that function's doc for why the engine's own argument
/// is discarded rather than translated (there is exactly one window).
extern "C" fn egl_create_window_surface(
    dpy: *mut c_void,
    config: *mut c_void,
    _native_window: *mut c_void,
    attribs: *mut c_void,
) -> *mut c_void {
    crate::android::glcount::CREATE_WINDOW_SURFACE.fetch_add(1, Ordering::Relaxed);
    let name = c"eglCreateWindowSurface";
    // SAFETY: RTLD_DEFAULT; libEGL is in the global scope by the time the
    // engine reaches this call.
    let f = unsafe { dlsym(std::ptr::null_mut(), name.as_ptr()) };
    if f.is_null() {
        return std::ptr::null_mut();
    }
    type Fn_ = extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> *mut c_void;
    // SAFETY: resolved from the host for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    let Some(win) = current().and_then(|w| w.egl_window()) else {
        super::trace(format_args!(
            "wayland: eglCreateWindowSurface asked for a wl_egl_window that could not be created"
        ));
        return std::ptr::null_mut();
    };
    f(dpy, config, win, attribs)
}

/// `EGL_PLATFORM_WAYLAND_KHR`, from `EGL/eglext.h`.
const EGL_PLATFORM_WAYLAND_KHR: u32 = 0x31D8;

/// `eglGetDisplay`, redirected to `eglGetPlatformDisplay`/`...EXT` with
/// Cordial's own `wl_display` connection.
///
/// Roblox calls the plain, platform-agnostic `eglGetDisplay(EGL_DEFAULT_DISPLAY)`
/// — Android has no concept of Wayland, so there was never a reason for it to
/// call anything else. Left uninterposed, Mesa's own platform auto-detection
/// sees `$WAYLAND_DISPLAY` and calls `wl_display_connect(NULL)` *itself*,
/// opening a **second, independent connection** to the compositor. That is
/// silently wrong rather than loudly broken: Wayland object ids are scoped to
/// the connection that created them, so the `wl_buffer`s Mesa allocates on
/// its own connection could never be attached to the `wl_surface` this file
/// created on a different one. X11 has no equivalent hazard — resource ids
/// there are valid across any connection to the same server — which is
/// exactly the kind of Wayland-specific sharp edge ADR-011 means when it
/// calls the new backend "substantially more code... not... a second
/// supported configuration [for X11] worth keeping". Forcing the same
/// connection here is not an optimisation; without it, buffer attachment
/// would fail with a protocol error the first time the engine actually swaps.
extern "C" fn egl_get_display(native_display: *mut c_void) -> *mut c_void {
    let plain_get_display = || {
        let name = c"eglGetDisplay";
        // SAFETY: RTLD_DEFAULT; libEGL is in the global scope by this point.
        let f = unsafe { dlsym(std::ptr::null_mut(), name.as_ptr()) };
        if f.is_null() {
            return std::ptr::null_mut();
        }
        type Fn_ = extern "C" fn(*mut c_void) -> *mut c_void;
        // SAFETY: resolved from the host for exactly this name.
        let f: Fn_ = unsafe { std::mem::transmute(f) };
        f(native_display)
    };

    let Some(w) = current() else {
        // No window yet to bind to — behave exactly as the unpatched call
        // would have.
        return plain_get_display();
    };

    for name in [c"eglGetPlatformDisplay", c"eglGetPlatformDisplayEXT"] {
        // SAFETY: as above.
        let f = unsafe { dlsym(std::ptr::null_mut(), name.as_ptr()) };
        if f.is_null() {
            continue;
        }
        type Fn_ = extern "C" fn(u32, *mut c_void, *const c_void) -> *mut c_void;
        // SAFETY: resolved from the host for exactly this name.
        let f: Fn_ = unsafe { std::mem::transmute(f) };
        let d = f(EGL_PLATFORM_WAYLAND_KHR, w.wl_display(), std::ptr::null());
        if !d.is_null() {
            return d;
        }
    }
    super::trace(format_args!(
        "wayland: neither eglGetPlatformDisplay nor ...EXT resolved; falling back to eglGetDisplay, \
         buffer attachment will likely fail on swap"
    ));
    plain_get_display()
}

/// `eglSwapInterval`, forced to 0 — the same override the X11 backend applies,
/// for a worse reason.
///
/// With a non-zero interval Mesa's Wayland EGL will not return from
/// `eglSwapBuffers` until the compositor delivers a `wl_surface.frame`
/// callback. On X11 the equivalent wait was for a vblank source the host could
/// not supply and cost frame rate; here it costs everything, because the
/// callback is delivered on a Wayland event queue and a render thread blocked
/// inside `eglSwapBuffers` is not dispatching one. The first frame never
/// returns, no buffer is ever attached to the surface, and the compositor shows
/// a window with nothing in it — present in the dock and in alt-tab, blank on
/// screen, which is exactly what this looked like.
///
/// Forcing the interval Mesa actually receives to 0 makes `eglSwapBuffers`
/// return as soon as the frame is submitted. The engine still paces itself
/// through its own `RenderJob` timing, so this removes a broken throttle rather
/// than handing it a runaway framerate.
extern "C" fn egl_swap_interval(dpy: *mut c_void, _interval: c_int) -> u32 {
    extern "C" {
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    let name = std::ffi::CString::new("eglSwapInterval").unwrap_or_default();
    // SAFETY: RTLD_DEFAULT; libEGL is in the global scope by the time the
    // engine reaches this call.
    let f = unsafe { dlsym(std::ptr::null_mut(), name.as_ptr()) };
    if f.is_null() {
        return 0;
    }
    type Fn_ = extern "C" fn(*mut c_void, c_int) -> u32;
    // SAFETY: resolved from the host for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    f(dpy, 0)
}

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
        f!("eglGetDisplay", egl_get_display),
    ]
}
