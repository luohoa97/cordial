//! The native Wayland backend (ADR-011). `libwayland-client`, `libwayland-egl`
//! and `libxkbcommon` are `dlopen`ed, so tests run with no display.
//!
//! GTK owns the toplevel ([`cordial_window::host_window`]) and the engine's
//! `wl_surface` is a `wl_subsurface` over its content area. GTK's `wl_display`
//! is the *only* connection, because a subsurface cannot parent across
//! connections, and Mesa is handed the same pointer. The subsurface must be
//! `set_desync`, or its frames appear only when GTK repaints. `set_position` is
//! latched on the parent's commit. `wl_pointer` shares the seat with GDK, so
//! input is delivered only for the engine's surface.
//!
//! An `AdwDialog` draws inside GTK's surface, under the canvas, so the user would
//! see a blank window (a nested compositor screenshot does not show this; check
//! a real desktop). The canvas is lowered while a web dialog is open. **Never
//! leave it lowered**: with no dialog it is invisible.
//!
//! Protocol tables GTK does not export are hand-written in `protocol`. **A
//! signature wrong by one argument corrupts the wire**, so take them from
//! `wayland-scanner private-code` output. A table one event short of the bound
//! version puts the **whole display** into a permanent error, freezing every
//! client on it, with `errno` stale (`docs/analysis/log-window-graphics.md`).
//!
//! The text editor is a real `gtk::Text`, so GDK has its own
//! `zwp_text_input_v3`; Cordial's stays disabled while a box has focus
//! (`sync_ime_focus`). Two enabled objects on one seat would be a hard bug.
use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use super::{canvas_size, clipboard, editor_font, input, parse_scale, scale_override, set_screen_px, trace, x11};

mod drag_hold;
mod idle;
mod keyboard;
mod libs;
mod lock_state;
mod native_window;
mod open;
mod outputs;
mod placement;
mod pointer;
mod pointer_lock;
mod protocol;
mod pump;
mod relative;
mod text_input;
mod textbox;
mod touch;
pub use idle::hold_screen;
use keyboard::XkbState;
use libs::{WlClient, WlEgl};
pub use native_window::overrides;
pub use open::open;
use open::TouchStandIn;
pub use outputs::{canvas_outputs, on_canvas_outputs_changed};
pub(crate) use placement::present_canvas;
#[cfg(test)]
pub(crate) use placement::take_pending_title_bar;
pub use placement::{current_title_bar, set_title_bar};
use pointer::to_pixels;
pub(crate) use pointer_lock::pointer_lock_report;
use pointer_lock::LockRequest;
pub use pump::{
    has_pending_events, instr_close_window, instr_geometry, instr_set_fullscreen, pump_input_events, pump_window_only,
};
pub use relative::{current_pointer_acceleration, set_pointer_acceleration};
use text_input::ImeState;
pub(crate) use textbox::LAST_EDITOR_RECT;
use textbox::{LastPlacement, PolledTextBoxInfo};

// -------------------------------------------------------------------- state

struct Geometry {
    width: i32,
    height: i32,
    format: i32,
}

/// The GTK window the engine's surface hangs under. GTK refcounts are not atomic,
/// so only the thread that called `open` (the one `looper::pump` runs on) may
/// touch it. That is the whole justification for the `unsafe impl` below.
struct HostWindowCell(cordial_window::host_window::HostWindow);
// SAFETY: see above — main-thread-only by construction, and only reachable
// through `&WaylandWindow`, whose other users (Mesa's EGL/Vulkan paths, from
// the engine's render thread) never call the methods that go through here.
unsafe impl Send for HostWindowCell {}
// SAFETY: as `Send`.
unsafe impl Sync for HostWindowCell {}

/// What the editor overlay was last drawn from, to skip redrawing it unchanged.
type TextOverlayKey = (u32, u64, String, i32, cordial_native::game_activity::RawTextBoxInfo);

pub struct WaylandWindow {
    wl: WlClient,
    egl: Option<WlEgl>,
    display: *mut c_void,
    host: HostWindowCell,
    /// The `GdkSurface` the canvas answers to for GDK's touch handler. Held
    /// only so it lives as long as the canvas does; see
    /// `open::attach_touch_stand_in`.
    _touch_stand_in: TouchStandIn,
    // Read again after construction, in `set_engine_stacking`, for the opaque
    // region.
    compositor: *mut c_void,
    surface: *mut c_void,
    subsurface: *mut c_void,
    /// `wp_viewport` on the engine's surface, or null without `wp_viewporter`.
    viewport: *mut c_void,
    /// Destination size last sent through `viewport`.
    viewport_dest: Mutex<(i32, i32)>,
    /// GTK's own toplevel `wl_surface` — the subsurface's parent, and the
    /// surface `wl_keyboard`/`wl_pointer` report focus against for everything
    /// that is not the canvas.
    parent_surface: *mut c_void,
    /// The seat itself, kept because a device can still be asked for after
    /// `open` has returned -- see [`WaylandWindow::bind_touch`] and its
    /// siblings, which are what makes one plugged in mid-session work.
    seat: *mut c_void,
    /// The version 5 seat the frame-watching pointer comes from, or null off
    /// Hyprland. See [`WaylandWindow::bind_pointer`].
    watch_seat: *mut c_void,
    /// The version 8 seat the wheel-counting pointer comes from, or null where
    /// the compositor or libwayland is older.
    wheel_seat: *mut c_void,
    /// Cordial's own `wl_pointer`, and `wl_keyboard` below. Null while the seat
    /// has none, and atomics for the reason `touch` is one.
    pointer: AtomicPtr<c_void>,
    watch_pointer: AtomicPtr<c_void>,
    wheel_pointer: AtomicPtr<c_void>,
    keyboard: AtomicPtr<c_void>,
    /// The seat's `wl_touch`, or null. Atomic because `open::seat_capabilities`
    /// can bind it after `open`, when `WaylandWindow` is immutable. Pump thread
    /// only, so `Relaxed`.
    touch: AtomicPtr<c_void>,
    text_input: *mut c_void,
    /// `zwp_pointer_constraints_v1`, or null on a compositor that has none.
    /// Null is not an error: everything except pointer capture works without
    /// it, exactly as text entry works without `zwp_text_input_manager_v3`.
    pointer_constraints: *mut c_void,
    /// Kept so that a relative pointer can be made for a `wl_pointer` GDK gets
    /// after `open`. Null without the protocol.
    relative_pointer_manager: *mut c_void,
    /// The `zwp_relative_pointer_v1` for GDK's pointer, or null. It delivers
    /// motion whenever the pointer has focus, locked or not, and
    /// `dispatch_relative_motion` decides whether to act.
    relative_pointer: AtomicPtr<c_void>,
    /// `zwp_idle_inhibit_manager_v1`, or null on a compositor without it, and
    /// the inhibitor that is up, or null. Pump thread only ([`idle`]).
    idle_inhibit_manager: *mut c_void,
    idle_inhibitor: AtomicPtr<c_void>,
    /// The live `zwp_locked_pointer_v1`, or null when the pointer is free.
    /// Destroying this object *is* the release — there is no "unlock" request
    /// — so this being null and the pointer being free are the same statement.
    locked_pointer: Mutex<*mut c_void>,
    /// The lock asked for and not answered yet, so a compositor that silently
    /// declines can be reported once instead of leaving the camera dead with no
    /// explanation. `None` while no request is outstanding.
    lock_request: Mutex<Option<LockRequest>>,
    /// When the compositor last deactivated a lock Cordial still wants, or
    /// `None` while the lock is active. See [`WaylandWindow::sync_pointer_lock`]
    /// -- a deactivation that is never reversed is otherwise permanent.
    lock_inactive_since: Mutex<Option<std::time::Instant>>,
    conn_fd: c_int,

    buffers: Mutex<Geometry>,
    /// Physical pixels per surface-local unit, as `f32` bits. The engine works
    /// in physical pixels, GTK and `wl_pointer` in logical ones. Written by
    /// [`Self::apply_resize`] on the main thread and read from anywhere, because
    /// the engine's render thread may not ask GTK.
    scale: AtomicU32,
    /// Where the canvas sits in the parent, so `set_position` is sent only when
    /// it moves.
    placed_at: Mutex<(i32, i32)>,
    egl_window: Mutex<*mut c_void>,

    xkb: Mutex<Option<XkbState>>,
    /// Canvas-local pointer position. This is read on every motion and on
    /// each relative report while locked, so keep the two coordinates in one
    /// atomic word rather than taking a mutex on the hottest input path.
    pointer_pos: AtomicU64,
    pointer_buttons: AtomicI32,
    down_time_ms: AtomicI64,
    clock: std::time::Instant,

    ime: Mutex<ImeState>,

    /// The `GameActivity` handle last passed to `pump_input_events`, for listener
    /// callbacks that need it and have no parameter for it. `0` is none yet.
    active_handle: AtomicI64,

    /// Open web-view dialogs. The restack happens only on the 0-to-1 and 1-to-0
    /// edges ([`Self::webview_dialog_opened`]), so two dialogs cannot raise the
    /// canvas early.
    open_web_view_dialogs: AtomicI32,
    text_overlay_visible: AtomicBool,
    /// Whether the canvas may be lowered yet. See [`WaylandWindow::reconcile_stacking`].
    stacking_gate: Mutex<cordial_host_core::stacking_gate::Gate>,
    /// Whether the compositor has `wp_presentation`, so GDK's frame timings can
    /// say a frame reached the screen.
    presentation_reported: bool,
    text_overlay_cache: Mutex<Option<TextOverlayKey>>,
    /// What `nativeGetTextBoxInfo` last said and for which focus generation, so
    /// the editor does not flicker to the fallback between polls
    /// ([`WaylandWindow::polled_textbox_info`]).
    polled_textbox_info: Mutex<Option<PolledTextBoxInfo>>,
    /// See [`WaylandWindow::resolve_textbox_geometry`].
    last_placement: Mutex<Option<LastPlacement>>,
    /// The engine's last answer and when it was asked. `None` inside is "does not
    /// know". The control socket reads this, so it never calls into the engine.
    engine_lock_poll: Mutex<Option<(std::time::Instant, Option<bool>)>>,
    /// GTK's focus answer from the last pump, for the control socket's thread,
    /// which must not call GTK itself.
    focused_seen: Mutex<Option<bool>>,
}

// SAFETY: every raw pointer field is either a `libwayland-client` proxy (only
// touched from the input-pump thread) or a host library handle from a library
// this runtime never closes.
unsafe impl Send for WaylandWindow {}
// SAFETY: as `Send`.
unsafe impl Sync for WaylandWindow {}

static WINDOW: OnceLock<WaylandWindow> = OnceLock::new();

/// Extra geometry logging, off unless `CORDIAL_INSTR` is set.
fn instr_on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_INSTR").is_some())
}

impl WaylandWindow {
    pub fn geometry(&self) -> (i32, i32, i32) {
        let g = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
        (g.width, g.height, g.format)
    }

    /// Physical pixels per surface-local unit. See the field.
    pub fn scale(&self) -> f32 {
        f32::from_bits(self.scale.load(Ordering::Relaxed))
    }

    /// The size of the monitor the window is on, in the canvas's pixels.
    pub fn monitor_px(&self) -> Option<(i32, i32)> {
        let (w, h) = self.host.0.monitor_size()?;
        Some((to_pixels(w, self.scale()), to_pixels(h, self.scale())))
    }

    /// The window `HostWindowCell` wraps. Only for use on the thread that called
    /// `open`, so callers reach it from a `glib::MainContext` closure.
    pub fn window(&self) -> &gtk4::Window {
        self.host.0.window()
    }

    /// What a dialog is presented on, to open inside the window (ADR-103).
    pub fn dialog_parent(&self) -> &libadwaita::ToolbarView {
        self.host.0.toolbar()
    }

    pub fn connection_fd(&self) -> c_int {
        self.conn_fd
    }

    /// The pointer the engine's EGL calls need; see `egl_get_display` in
    /// [`overrides`] for why Mesa may not auto-connect.
    pub fn wl_display(&self) -> *mut c_void {
        self.display
    }

    pub fn wl_surface(&self) -> *mut c_void {
        self.surface
    }

    /// The `wl_egl_window*`, created on first use: `wl_egl_window_create` must
    /// run only once per `wl_surface`.
    fn egl_window(&self) -> Option<*mut c_void> {
        let mut slot = self.egl_window.lock().unwrap_or_else(|e| e.into_inner());
        if !slot.is_null() {
            return Some(*slot);
        }
        let egl = self.egl.as_ref()?;
        let (w, h, _) = self.geometry();
        // Sized in physical pixels, which is what Mesa allocates.
        // SAFETY: `self.surface` is a live `wl_surface` proxy on this
        // connection; `wl_egl_window_create` is documented to accept it
        // directly.
        let win = unsafe { (egl.create)(self.surface, w, h) };
        if win.is_null() {
            return None;
        }
        *slot = win;
        Some(win)
    }
}

pub fn current() -> Option<&'static WaylandWindow> {
    WINDOW.get()
}

/// Whether the compositor gives this window keyboard focus, or the engine would
/// render at full rate behind another window. From `GdkToplevelState::FOCUSED`
/// (`xdg_toplevel.configure`, like Android's `hasWindowFocus`), not this module's
/// `KEYBOARD_FOCUSED`. `None` until GTK has a toplevel.
pub fn focused() -> Option<bool> {
    current().and_then(|w| w.host.0.focused())
}

/// Whether the compositor considers this window visible. `None` is "not known
/// yet", not "not visible"; see
/// [`cordial_window::host_window::HostWindow::visible`].
pub fn visible() -> Option<bool> {
    current().and_then(|w| w.host.0.visible())
}

/// The physical size in millimetres of the monitor the window is on; see
/// [`cordial_window::host_window::HostWindow::monitor_physical_mm`].
pub fn display_physical_mm() -> Option<(i32, i32)> {
    current().and_then(|w| w.host.0.monitor_physical_mm())
}

/// The toplevel's whole state as a string, for the run that established what
/// [`visible`] can see. `CORDIAL_INSTR=1` prints it beside the geometry.
pub fn instr_toplevel_state() -> String {
    match current().and_then(|w| w.host.0.toplevel_state()) {
        Some(s) => format!("{s:?}"),
        None => "no-toplevel".to_string(),
    }
}

/// Minimise or restore from a scripted run. See
/// [`cordial_window::host_window::HostWindow::set_minimised`] for why this is
/// the only honest way to exercise the visibility path here.
pub fn instr_set_minimised(on: bool) {
    if let Some(w) = current() {
        w.host.0.set_minimised(on);
    }
}

/// Whether the window has been closed. **This is what makes closing the window
/// end the process**, or it runs headless holding the profile's `flock`.
///
/// GTK's default `close` handler destroys the `GdkSurface`, so no `wl_surface`
/// means no window. A minimised window stays realised in GTK4, which matters
/// because a false positive exits a session in use.
pub fn window_closed() -> bool {
    // Once true, always true. `wl_surface()` is read through GTK, and after
    // teardown has begun there is nothing to be gained from asking it again.
    if WINDOW_CLOSED.load(Ordering::Acquire) {
        return true;
    }
    let Some(w) = current() else { return false };
    if w.host.0.wl_surface().is_none() {
        WINDOW_CLOSED.store(true, Ordering::Release);
        // Say it plainly. A client that ends because its window closed and one
        // that ends because a timer expired look identical from outside, and
        // the difference is the whole of what was just fixed.
        tracing::info!(target: "wayland", "the window was closed; shutting the engine down");
        return true;
    }
    false
}

static WINDOW_CLOSED: AtomicBool = AtomicBool::new(false);
