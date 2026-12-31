//! Counts the graphics calls Roblox makes, to tell an engine that is drawing
//! from a window the compositor paints by itself.
//!
//! The wrappers forward to the host's functions, which **must be resolved once,
//! not inside the wrapper body**: resolving allocates and takes glibc's linker
//! lock, so timings taken with the counters on would be timing the loader.

use super::hitch::{timed, Call};
use std::ffi::{c_void, CString};
use std::sync::atomic::{AtomicU64, Ordering};

macro_rules! counters {
    ($($name:ident => $sym:literal),* $(,)?) => {
        $(pub static $name: AtomicU64 = AtomicU64::new(0);)*

        /// Every counter, for reporting.
        pub fn report() -> Vec<(&'static str, u64)> {
            vec![$(($sym, $name.load(Ordering::Relaxed))),*]
        }
    };
}

counters! {
    CREATE_WINDOW_SURFACE => "eglCreateWindowSurface",
    MAKE_CURRENT          => "eglMakeCurrent",
    SWAP_BUFFERS          => "eglSwapBuffers",
    CLEAR                 => "glClear",
    DRAW_ELEMENTS         => "glDrawElements",
    DRAW_ARRAYS           => "glDrawArrays",
    COMPILE_SHADER        => "glCompileShader",
    TEX_IMAGE_2D          => "glTexImage2D",
    // Vulkan's counterpart to eglSwapBuffers. Without it the report reads all
    // zeros on a Vulkan session and looks exactly like "nothing rendered".
    QUEUE_PRESENT         => "vkQueuePresentKHR",
    // Whether the engine asks the host driver about mobile compressed formats,
    // and gets no support (ADR-042). Counted in
    // `vulkan::vk_get_physical_device_format_properties`.
    FORMAT_QUERY_ETC2        => "vkGetPhysicalDeviceFormatProperties(ETC2)",
    FORMAT_QUERY_ASTC        => "vkGetPhysicalDeviceFormatProperties(ASTC)",
    FORMAT_QUERY_BC          => "vkGetPhysicalDeviceFormatProperties(BC)",
    FORMAT_QUERY_OTHER       => "vkGetPhysicalDeviceFormatProperties(other)",
    FORMAT_QUERY_UNSUPPORTED => "  ...of which unsupported (both tiling feature masks zero)",
    CREATE_SHADER_MODULE     => "vkCreateShaderModule",
    ETC_IMAGE_EMULATED       => "vkCreateImage(ETC2/EAC, emulated)",
    ETC_REGION_DECODED       => "vkCmdCopyBufferToImage(ETC2/EAC regions decoded)",
    ETC_LATE_WRITE           => "  ...re-decoded at submit (source changed after recording)",
    ETC_UNHANDLED            => "ETC2/EAC emulation: unhandled calls (see trace)",
}

/// The host implementation behind `sym`. Called once per wrapped symbol, see
/// `forward!`.
fn host(sym: &str) -> *mut c_void {
    // libEGL and libGLESv2 are already loaded into the global scope by the
    // symbol table.
    CString::new(sym)
        .ok()
        .and_then(|c| crate::bionic::host_symbol(&c))
        .map_or(std::ptr::null_mut(), |p| p as *mut c_void)
}

/// Build a counting wrapper for `sym`, or `None` if the host lacks it. The
/// wrappers forward `*mut c_void` arguments, which works only for integer
/// register arguments, so `glClearColor` (floats) is not counted.
macro_rules! forward {
    ($counter:ident, $sym:literal, ($($a:ident),*)) => {{
        extern "C" fn wrapper($($a: *mut c_void),*) -> *mut c_void {
            $counter.fetch_add(1, Ordering::Relaxed);
            type Fn_ = extern "C" fn($(replace!($a)),*) -> *mut c_void;
            // One static per expansion, so one cache per wrapped function.
            // Relaxed is enough: racing threads store the same address and
            // nothing else is published with it.
            static CACHED: std::sync::atomic::AtomicPtr<c_void> =
                std::sync::atomic::AtomicPtr::new(std::ptr::null_mut());
            let mut target = CACHED.load(Ordering::Relaxed);
            if target.is_null() {
                target = host($sym);
                CACHED.store(target, Ordering::Relaxed);
            }
            if target.is_null() {
                return target;
            }
            // SAFETY: resolved from the host for exactly this name, and called
            // with the arguments the caller passed through unchanged.
            let f: Fn_ = unsafe { std::mem::transmute(target) };
            f($($a),*)
        }
        ($sym, wrapper as *const () as *mut c_void)
    }};
}
macro_rules! replace {
    ($a:ident) => { *mut c_void };
}

/// Counted, and kept apart from Cordial's own commits of the engine's surface.
extern "C" fn swap_buffers(a: *mut c_void, b: *mut c_void) -> *mut c_void {
    static HOST: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    SWAP_BUFFERS.fetch_add(1, Ordering::Relaxed);
    let f = *HOST.get_or_init(|| host("eglSwapBuffers") as usize);
    if f == 0 {
        return std::ptr::null_mut(); // EGL_FALSE
    }
    // SAFETY: resolved from the host for exactly this name; two pointers in,
    // one register out.
    let f = unsafe { std::mem::transmute::<usize, extern "C" fn(*mut c_void, *mut c_void) -> *mut c_void>(f) };
    super::zoom_pacing::wait();
    super::frame_pacing::record_present();
    timed(Call::Present, || super::wayland::present_canvas(|| f(a, b)))
}

// CORDIAL_SWAP_TIMES=1 prints a timestamp and how long each real
// eglSwapBuffers blocked, to stderr. lldb cannot break inside libroblox.so, so
// this is how swap pacing is seen.
static SWAP_TRACE_T0: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

extern "C" fn swap_buffers_timed(a: *mut c_void, b: *mut c_void) -> *mut c_void {
    let t0 = *SWAP_TRACE_T0.get_or_init(std::time::Instant::now);
    let before = t0.elapsed().as_secs_f64();
    let r = swap_buffers(a, b);
    let after = t0.elapsed().as_secs_f64();
    tracing::info!(target: "instr", "enter={before:.4}s return={after:.4}s blocked={:.4}s", after - before);
    r
}

pub fn overrides() -> Vec<(&'static str, *mut c_void)> {
    let mut v = vec![
        forward!(MAKE_CURRENT, "eglMakeCurrent", (a, b, c, d)),
        forward!(CLEAR, "glClear", (a)),
        forward!(DRAW_ELEMENTS, "glDrawElements", (a, b, c, d)),
        forward!(DRAW_ARRAYS, "glDrawArrays", (a, b, c)),
        forward!(COMPILE_SHADER, "glCompileShader", (a)),
        forward!(TEX_IMAGE_2D, "glTexImage2D", (a, b, c, d, e, f, g, h, i)),
    ];
    if std::env::var_os("CORDIAL_SWAP_TIMES").is_some() {
        v.push(("eglSwapBuffers", swap_buffers_timed as *const () as *mut c_void));
    } else {
        v.push(("eglSwapBuffers", swap_buffers as *const () as *mut c_void));
    }
    v
}
