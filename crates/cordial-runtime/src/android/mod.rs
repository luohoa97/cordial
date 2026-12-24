//! Cordial's implementation of the Android NDK APIs in `libandroid.so`.
//!
//! Thirty-two functions across four groups, all currently stubbed except assets:
//!
//! | Group | Functions | State |
//! |---|---|---|
//! | `AAsset*` | 6 | implemented — see [`asset`] |
//! | `ANativeWindow_*` | 10 | implemented over a host window — see [`window`]/[`wayland`] |
//! | `ALooper_*` | 7 | implemented over epoll — see [`looper`] |
//! | `AConfiguration_*` | 9 | implemented — see [`config`] |
//!
//! The order is not arbitrary: assets gate everything, because the engine cannot
//! load a shader or a font without them. See docs/design/path-to-a-frame.md.

pub mod accessibility;
pub mod asset;
pub mod bc_encode;
pub mod capture;
pub mod clipboard;
pub mod config;
pub mod editor_font;
pub mod etc_decode;
pub mod frame_pacing;
mod frame_spacing;
pub mod freeze_watch;
pub mod gamepad;
pub mod gl;
pub mod glcount;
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
// ADR-011: Wayland is the target; X11 (via `window.rs`, over Xwayland where
// there is no real X server) stays in the tree as a diagnosable fallback while
// the Wayland path proves itself, not as a second supported configuration. See
// that ADR for why — the short version is that a resize on Xwayland cannot be
// made atomic no matter how this code is written, because the protocol has no
// way to express "the new content is ready"; `xdg_toplevel`'s configure/ack/
// commit sequence exists for exactly that.
//
// The choice is made once, from the environment, and then fixed for the life
// of the process — `open_window` and `overrides()` have to agree on it, and a
// value that could change after the window is open would let them disagree.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Backend {
    X11,
    Wayland,
}

/// Which display backend this run uses. `WAYLAND_DISPLAY` set means a Wayland
/// compositor is available and is preferred; its absence means either a bare
/// Xorg session or an Xwayland-rootless host, and X11 is what both of those
/// actually offer a client. Reported unconditionally, the same way `window.rs`
/// always reports its window placement — "which backend Cordial picked" is
/// exactly the kind of fact a bug report needs and a trace flag would hide.
pub fn backend() -> Backend {
    static CHOSEN: OnceLock<Backend> = OnceLock::new();
    *CHOSEN.get_or_init(|| {
        // Prefer Wayland whenever a compositor is there (ADR-011). This matters beyond
        // preference: web views attach an `AdwDialog` to the GTK host window, which only
        // the Wayland backend creates, so on X11 every `openWindow` (Join, sign-in,
        // Robux) is dropped. `CORDIAL_X11=1` forces X11, so a Wayland regression can
        // still be reported from a working client.
        //
        // **"Is there a compositor" is `gamescope::wayland_usable_here`, not "is the
        // variable set".** gamescope exports `WAYLAND_DISPLAY=""` without
        // `--expose-wayland`, and with it the socket lacks `wl_subcompositor`, which the
        // engine's surface needs, so that is X11 too (ADR-058).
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

/// The open window, whichever backend it came from. Callers that only need
/// `geometry()` — which is all `bin/load/` wants from the return value of
/// [`open_window`] — can use this directly; callers that need the backend's
/// own native handles (EGL, Vulkan) go through [`window::current`] or
/// [`wayland::current`] instead, because those handles have different shapes
/// per backend and forcing them into one enum would just move the `match` from
/// here to there.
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

/// The canvas in pixels, whichever backend is open, and `(0, 0)` before there
/// is one.
///
/// `nativePassInput` takes the surface size as two of its six arguments, and a
/// scripted touch has no `wl_touch` event to read it off the way
/// `wayland/touch.rs`'s handlers do. Zero is what "there is no window" honestly looks
/// like: it is also a handle of 0, so nothing reaches the engine on that path
/// anyway and there is no wrong size to be believed.
pub fn canvas_size() -> (i32, i32) {
    let g = match backend() {
        Backend::Wayland => wayland::current().map(|w| w.geometry()),
        Backend::X11 => window::current().map(|w| w.geometry()),
    };
    g.map(|(w, h, _)| (w, h)).unwrap_or((0, 0))
}

/// Physical pixels per logical unit for the open window, or `1` when there is
/// no window or the backend is X11 (whose windows are sized in logical units by
/// Xwayland and upscaled by the compositor).
pub fn display_scale() -> f32 {
    match backend() {
        Backend::Wayland => wayland::current().map_or(1.0, |w| w.scale()),
        Backend::X11 => 1.0,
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

/// The density the engine is told, in physical pixels per density-independent
/// pixel: `CORDIAL_DPI_SCALE` if set, otherwise the scale of the output the
/// window opened on.
///
/// Settled by the first caller and never again, because the engine reads it
/// once too (docs/analysis/log-platform.md). Following the window to another output here would
/// give `AConfiguration` a dp size the engine's own density contradicts.
pub fn density_scale() -> f32 {
    static DENSITY: OnceLock<f32> = OnceLock::new();
    *DENSITY.get_or_init(|| scale_override("CORDIAL_DPI_SCALE", parse_scale).unwrap_or_else(display_scale))
}

/// A length in canvas pixels as `NativeInputInterface` wants it.
///
/// Its mouse and touch natives multiply positions by the density they were given at
/// launch, so pixels put the cursor of a 200% screen twice as far out as the hand,
/// and clicks missed. Mouse deltas they take as they are, and pixels turned the
/// camera twice as fast. By that density and not the window's scale, which can move on
/// (docs/analysis/log-platform.md). AGDK's `MotionEvent`s are pixels, as on Android.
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

/// Describe the display to every framework class that reports it. Has to run
/// before `initializeNativeCode`, the only time the engine reads its density.
///
/// The size is the monitor's rather than the window's, because that is what
/// `DisplayMetrics` means on Android; X11 has no such answer here and gives the
/// window's.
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

/// TEMPORARY INSTRUMENTATION -- not for commit.
/// The physical size of the display this window is on, in millimetres.
///
/// `None` when nothing knows: no window yet, no toplevel, an X11 backend that
/// does not track it, or a compositor reporting no physical size for the
/// output -- which is ordinary for virtual and remote ones. The caller passes
/// zeroes on, and the engine reads those as null, which is a branch it already
/// has a handler for. See `DeviceUtils` in `native/init_params.cpp`.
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

/// TEMPORARY INSTRUMENTATION -- not for commit.
pub fn backend_set_fullscreen(on: bool) {
    match backend() {
        Backend::Wayland => wayland::instr_set_fullscreen(on),
        // X11 too, and only because a Wayland surface cannot be photographed
        // on this desktop — see `window::HostWindow::set_fullscreen`. A
        // fullscreen transition that can be seen on one backend is worth more
        // than one that can only be counted on the other.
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

/// Whether the user has closed the engine's window, for the active backend.
///
/// The X11 backend observes the window manager's `WM_DELETE_WINDOW` message;
/// Wayland observes GTK's toplevel disappearing. Both feed the same graceful
/// lifecycle path in `looper::pump`.
pub fn window_closed() -> bool {
    match backend() {
        Backend::Wayland => wayland::window_closed(),
        Backend::X11 => window::window_closed(),
    }
}

/// Whether the engine's window currently has focus, for the active backend.
///
/// `None` means "this backend does not know", which is not the same answer as
/// `Some(false)` and must not be collapsed into one: the caller drives
/// `onWindowFocusChangedNative` off this, and telling the engine it has lost
/// focus because nothing was watching would throttle a window the user is
/// looking at. X11 answers `None`: `window.rs` does not report focus.
///
/// **Visibility is deliberately not folded in.** A window that is focused but
/// not visible is still reported focused; see the comment in the body.
pub fn backend_focused() -> Option<bool> {
    // `CORDIAL_REPORT_FOCUS=0` stops telling the engine about focus at all,
    // as a control for a report that switching away during a game load
    // leaves WASD dead (not reproduced by focus changes;
    // `docs/analysis/log-startup.md`).
    //
    // Returning `None` here is "not known", which the caller treats as
    // leave-the-last-state-alone.
    if !report_focus() {
        return None;
    }
    let focused = match backend() {
        Backend::Wayland => wayland::focused(),
        Backend::X11 => None,
    };
    // **Visibility does not answer the focus question, and conflating them
    // killed clients.** Focus is only reported on a *transition*, so a `false`
    // manufactured from a SUSPENDED that the compositor never clears can never
    // be taken back: the engine gets APP_CMD_LOST_FOCUS, stops drawing and
    // stays dead with the window plainly focused
    // (`docs/analysis/log-startup.md`, "Folding visibility into focus").
    //
    // So focus means focus. An occluded window may keep simulating, which
    // costs CPU. `backend_visible` is still available to the pump's own
    // throttle, which is where a visibility policy belongs.
    focused
}

/// Whether to tell the engine about focus changes at all. On by default.
///
/// Read once and cached: the answer cannot change within a run, and this sits
/// on the pump's per-tick path where a `getenv` would be paid millions of times
/// for a value that never moves.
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

/// Whether the engine's window is visible, for the active backend.
///
/// `None` means "not known", on the same footing and for the same reason as
/// [`backend_focused`]. X11 answers `None`: `window.rs` tracks no visibility
/// and a `_NET_WM_STATE_HIDDEN` reader would be a second implementation of
/// something ADR-011 makes the fallback.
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
    // Only the selected backend's ANativeWindow_*/EGL overrides are
    // registered — registering both would mean whichever one is NOT hosting
    // the window still answers `ANativeWindow_getWidth` and the rest with
    // whatever its own (unopened) window's defaults are, which is a wrong
    // answer that looks like a right one.
    v.extend(match backend() {
        Backend::Wayland => wayland::overrides(),
        Backend::X11 => window::overrides(),
    });
    if std::env::var_os("CORDIAL_COUNT_GL").is_some() {
        v.extend(glcount::overrides());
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
