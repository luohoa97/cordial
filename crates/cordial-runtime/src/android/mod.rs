//! Cordial's implementation of the Android NDK APIs in `libandroid.so`:
//! `AAsset*` in [`asset`], `ANativeWindow_*` over a host window in [`window`] and
//! [`wayland`], `ALooper_*` over epoll in [`looper`] and `AConfiguration_*` in
//! [`config`].
//!
//! Assets gate everything, because the engine cannot load a shader or a font
//! without them. See docs/design/path-to-a-frame.md.

pub mod accessibility;
pub mod asset;
pub mod bc_encode;
pub mod capture;
pub mod clipboard;
pub mod config;
pub mod editor_font;
pub mod etc_decode;
pub mod frame_pacing;
pub(crate) mod frame_spacing;
pub mod freeze_watch;
pub mod gamepad;
pub mod gl;
pub mod glcount;
pub mod gpu_choice;
pub mod image_reader;
pub mod input;
pub mod looper;
pub mod surface_params;
pub mod system;
pub mod text_geometry;
pub mod vulkan;
pub mod vulkan_etc;
pub mod wayland;
pub mod window;
pub mod wl_dmabuf;
pub mod x11_text;
// VR only: it mirrors the guest engine's OpenXR left eye into the window.
#[cfg(feature = "vr")]
pub mod xr_mirror;
mod zoom_pacing;

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

static TRACE: AtomicBool = AtomicBool::new(false);

/// Log every Android API call. AGDK's `initializeNativeCode` returns a bare 0 on
/// failure with nothing logged, so the only way to find where it stopped is to
/// watch which of these it reached.
pub fn set_trace(on: bool) {
    TRACE.store(on, Ordering::Relaxed);
}

pub(crate) fn tracing() -> bool {
    TRACE.load(Ordering::Relaxed)
}

pub(crate) fn trace(args: std::fmt::Arguments<'_>) {
    if TRACE.load(Ordering::Relaxed) {
        tracing::info!(target: "instr", "{args}");
    }
}

// ------------------------------------------------------------ display backend
//
// ADR-011: Wayland is the target, and X11 (`window.rs`, over Xwayland) is a
// diagnosable fallback. The choice is made once from the environment and fixed
// for the life of the process, because `open_window` and `overrides()` must
// agree on it.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Backend {
    X11,
    Wayland,
}

/// Which display backend this run uses, always logged because a bug report
/// needs it.
pub fn backend() -> Backend {
    static CHOSEN: OnceLock<Backend> = OnceLock::new();
    *CHOSEN.get_or_init(|| {
        // Prefer Wayland (ADR-011). Web views attach to the GTK host window,
        // which only the Wayland backend creates, so on X11 every `openWindow`
        // (Join, sign-in, Robux) is dropped. `CORDIAL_X11=1` forces X11.
        //
        // "Is there a compositor" is `gamescope::wayland_usable_here`, not "is
        // `WAYLAND_DISPLAY` set": gamescope without `--expose-wayland` sets it
        // empty, and with it the socket lacks `wl_subcompositor`, which the
        // engine's surface needs (ADR-058).
        let forced = std::env::var_os("CORDIAL_X11").is_some();
        let b = if forced {
            Backend::X11
        } else if cordial_host_core::gamescope::wayland_usable_here() {
            Backend::Wayland
        } else {
            Backend::X11
        };
        match b {
            Backend::Wayland => {
                tracing::info!(target: "display", "display backend: Wayland (set CORDIAL_X11=1 to force X11)")
            }
            Backend::X11 if forced => {
                tracing::info!(target: "display", "display backend: X11 (forced by CORDIAL_X11; web views cannot be attached on this backend)")
            }
            Backend::X11 if cordial_host_core::gamescope::inside_here() => tracing::info!(
                target: "display",
                "display backend: X11 (inside gamescope, whose Wayland server cannot host the engine's surface; web views cannot be attached on this backend)"
            ),
            Backend::X11 => tracing::info!(
                target: "display",
                "display backend: X11 (no WAYLAND_DISPLAY; web views cannot be attached on this backend)"
            ),
        }
        b
    })
}

/// The open window, whichever backend it came from. For native handles (EGL,
/// Vulkan) go through [`window::current`] or [`wayland::current`], whose shapes
/// differ.
pub enum WindowHandle {
    X11(&'static window::HostWindow),
    Wayland(&'static wayland::WaylandWindow),
}

impl WindowHandle {
    pub fn geometry(&self) -> (i32, i32, i32) {
        match self {
            WindowHandle::X11(w) => w.geometry(),
            WindowHandle::Wayland(w) => w.geometry(),
        }
    }
}

/// Open the host window on whichever backend [`backend()`] selected.
pub fn open_window(width: u32, height: u32, title: &str) -> Result<WindowHandle, String> {
    match backend() {
        Backend::Wayland => wayland::open(width, height, title).map(WindowHandle::Wayland),
        Backend::X11 => window::open(width, height, title).map(WindowHandle::X11),
    }
}

/// The canvas in pixels, and `(0, 0)` before there is a window. For callers like
/// a scripted touch, which has no `wl_touch` event to read the size from.
pub fn canvas_size() -> (i32, i32) {
    let g = match backend() {
        Backend::Wayland => wayland::current().map(|w| w.geometry()),
        Backend::X11 => window::current().map(|w| w.geometry()),
    };
    g.map(|(w, h, _)| (w, h)).unwrap_or((0, 0))
}

/// Physical pixels per logical unit for the open window, or `1` when there is
/// no window. On X11 it is the desktop's `Xft.dpi`, so it stays `1` where a
/// compositor upscales Xwayland windows itself and publishes 96.
pub fn display_scale() -> f32 {
    match backend() {
        Backend::Wayland => wayland::current().map_or(1.0, |w| w.scale()),
        Backend::X11 => window::current().map_or(1.0, |w| w.scale()),
    }
}

/// A scale from an environment variable, or `None` when it is unset or unusable.
fn scale_override<T>(name: &str, parse: fn(&str) -> Option<T>) -> Option<T> {
    let value = std::env::var(name).ok()?;
    let scale = parse(&value);
    if scale.is_none() && !value.trim().is_empty() {
        tracing::warn!(target: "display", "{name}={value} is not a scale above 0 and up to 8; ignoring it");
    }
    scale
}

fn parse_scale(value: &str) -> Option<f32> {
    value.trim().parse::<f32>().ok().filter(|s| *s > 0.0 && *s <= 8.0)
}

/// The density the engine is told, in physical pixels per dp:
/// `CORDIAL_DPI_SCALE`, else the scale of the output the window opened on.
/// Settled by the first caller, because the engine reads it only once: following
/// the window to another output would make `AConfiguration` disagree with the
/// engine's own density (docs/analysis/log-platform.md).
pub fn density_scale() -> f32 {
    static DENSITY: OnceLock<f32> = OnceLock::new();
    *DENSITY.get_or_init(|| scale_override("CORDIAL_DPI_SCALE", parse_scale).unwrap_or_else(display_scale))
}

/// Canvas pixels as `NativeInputInterface` wants them. Its mouse and touch
/// natives multiply positions by the density given at launch, but take mouse
/// deltas as they are. Divide by that density, not the window's current scale
/// (docs/analysis/log-platform.md). AGDK's `MotionEvent`s are in pixels.
pub fn px_to_dp(px: f32) -> f32 {
    px / density_scale()
}

/// The rectangle and font size the engine gives a text box, in canvas pixels. It
/// answers in the same units [`px_to_dp`] sends it.
pub fn textbox_in_px(
    mut info: cordial_linker_sys::game_activity::RawTextBoxInfo,
) -> cordial_linker_sys::game_activity::RawTextBoxInfo {
    for v in [&mut info.x, &mut info.y, &mut info.width, &mut info.height, &mut info.font_size] {
        *v *= density_scale();
    }
    info
}

/// Give `AConfiguration` a screen size in dp from one in pixels.
pub fn set_screen_px(width: i32, height: i32) {
    let dp = |px: i32| (px as f32 / density_scale()).round() as i32;
    config::set_screen(dp(width), dp(height));
}

/// Describe the display to every framework class that reports it. Must run
/// before `initializeNativeCode`, the only time the engine reads its density.
/// The size is the monitor's, as `DisplayMetrics` means on Android, except on
/// X11, which gives the window's.
pub fn describe_display(window: &WindowHandle) {
    let (width, height, _) = window.geometry();
    let (screen_w, screen_h) = match window {
        WindowHandle::Wayland(w) => w.monitor_px(),
        WindowHandle::X11(_) => None,
    }
    .unwrap_or((width, height));
    let density = density_scale();
    cordial_linker_sys::game_activity::set_display_scale(density);
    cordial_linker_sys::game_activity::set_display_size(screen_w, screen_h);
    set_screen_px(width, height);
    tracing::info!(
        target: "display",
        "window {width}x{height} px on a {screen_w}x{screen_h} px screen, scale {}, density {density}",
        display_scale()
    );
}

/// The active backend's input connection descriptor, for the looper to watch
/// alongside the engine's own fds. `None` before a window has been opened.
pub fn connection_fd() -> Option<c_int> {
    match backend() {
        Backend::Wayland => wayland::current().map(|w| w.connection_fd()),
        Backend::X11 => window::current().map(|w| w.connection_fd()),
    }
}

/// The physical size in millimetres of the display this window is on, or `None`
/// when nothing knows (no window, X11, virtual and remote outputs). The caller
/// then passes zeroes, which the engine reads as null and handles. See
/// `DeviceUtils` in `native/init_params.cpp`.
pub fn display_physical_mm() -> Option<(i32, i32)> {
    match backend() {
        Backend::Wayland => wayland::display_physical_mm(),
        Backend::X11 => None,
    }
}

pub fn backend_instr_geometry() -> String {
    match backend() {
        Backend::Wayland => wayland::instr_geometry(),
        Backend::X11 => "x11".to_string(),
    }
}

/// Fullscreen on demand, for the development control socket and script actions.
pub fn backend_set_fullscreen(on: bool) {
    match backend() {
        Backend::Wayland => wayland::instr_set_fullscreen(on),
        Backend::X11 => {
            if let Some(w) = window::current() {
                w.set_fullscreen(on);
            }
        }
    }
}

/// Close the window as the close button would, from a scripted run. See
/// [`wayland::instr_close_window`] for why this is a fair test of the real
/// close path and not a shortcut past it.
pub fn backend_close_window() {
    if let Backend::Wayland = backend() {
        wayland::instr_close_window();
    }
}

/// Whether the user has closed the engine's window (`WM_DELETE_WINDOW` on X11,
/// the GTK toplevel going away on Wayland).
pub fn window_closed() -> bool {
    match backend() {
        Backend::Wayland => wayland::window_closed(),
        Backend::X11 => window::window_closed(),
    }
}

/// Whether the engine's window has focus. `None` means this backend does not
/// know (X11), and must not be collapsed into `Some(false)`: that would tell the
/// engine it lost focus and throttle a window the user is looking at. Visibility
/// is deliberately not folded in.
pub fn backend_focused() -> Option<bool> {
    // `CORDIAL_REPORT_FOCUS=0` stops telling the engine about focus, as a
    // control for dead WASD after switching away during a game load
    // (docs/analysis/log-startup.md). `None` leaves the last state alone.
    if !report_focus() {
        return None;
    }
    let focused = match backend() {
        Backend::Wayland => wayland::focused(),
        Backend::X11 => None,
    };
    // Focus means focus, not visibility. Focus is only reported on a
    // transition, so a `false` made from a SUSPENDED the compositor never clears
    // cannot be taken back, and the engine stops drawing with the window
    // focused (docs/analysis/log-startup.md, "Folding visibility into focus").
    // A visibility policy belongs in the pump's throttle (`backend_visible`).
    focused
}

/// Whether to tell the engine about focus changes (default on). Cached because
/// this is on the pump's per-tick path.
fn report_focus() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let off = matches!(std::env::var("CORDIAL_REPORT_FOCUS").as_deref(), Ok("0") | Ok("off"));
        if off {
            tracing::info!(
                target: "window",
                "CORDIAL_REPORT_FOCUS=0: the engine will never be told the window lost \
                 focus. It will keep simulating at full rate while you are switched away, which \
                 is what this costs. Set to compare against the default when movement keys stop \
                 working after alt-tabbing during a load."
            );
        }
        !off
    })
}

/// Whether the engine's window is visible. `None` means not known, as for
/// [`backend_focused`], and is what X11 answers.
pub fn backend_visible() -> Option<bool> {
    match backend() {
        Backend::Wayland => wayland::visible(),
        Backend::X11 => None,
    }
}

/// Whether the active display backend is Wayland.
pub fn backend_is_wayland() -> bool {
    matches!(backend(), Backend::Wayland)
}

/// Whether the active display backend already has undispatched events sitting
/// in its userspace queue.
pub fn backend_has_pending_events() -> bool {
    match backend() {
        Backend::Wayland => wayland::has_pending_events(),
        Backend::X11 => false,
    }
}

/// Drain and deliver whatever host input is queued, for the active backend.
pub fn pump_input_events(handle: i64) {
    match backend() {
        Backend::Wayland => wayland::pump_input_events(handle),
        Backend::X11 => window::pump_input_events(handle),
    }
}

/// Keep the window itself alive when there is no GameActivity to feed, as
/// under `--app-bridge`. Wayland only: the X11 window has no toolkit loop of
/// its own to starve.
pub fn pump_window_only() {
    if let Backend::Wayland = backend() {
        wayland::pump_window_only();
    }
}

/// Everything the Android layer implements so far.
pub fn overrides() -> Vec<(&'static str, *mut c_void)> {
    let mut v = asset::overrides();
    v.extend(config::overrides());
    v.extend(looper::overrides());
    v.extend(image_reader::overrides());
    // Only the selected backend's overrides: the other one's
    // `ANativeWindow_getWidth` and the rest would answer with an unopened
    // window's defaults, which look right and are not.
    v.extend(match backend() {
        Backend::Wayland => wayland::overrides(),
        Backend::X11 => window::overrides(),
    });
    // The counting wrapper paces too, so there is one `eglSwapBuffers` either way.
    if std::env::var_os("CORDIAL_COUNT_GL").is_some() {
        v.extend(glcount::overrides());
    } else {
        v.extend(zoom_pacing::overrides());
    }
    v
}

#[cfg(test)]
mod scale_tests {
    use super::parse_scale;

    #[test]
    fn an_unusable_scale_is_ignored_rather_than_read_as_one() {
        assert_eq!(parse_scale(" 1.75 "), Some(1.75));
        assert_eq!(parse_scale("0.5"), Some(0.5));
        for bad in ["", "0", "-1", "9", "2x", "NaN", "inf"] {
            assert_eq!(parse_scale(bad), None, "{bad:?}");
        }
    }
}
