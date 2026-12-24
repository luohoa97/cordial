//! The native Wayland backend.
//!
//! [ADR-011](../../../../docs/adr/ADR-011-wayland-and-libadwaita.md) makes
//! Wayland the target. Like `window.rs` with libX11, this module `dlopen`s
//! `libwayland-client.so.0`, `libwayland-egl.so.1` and `libxkbcommon.so.0`, so the
//! loader and asset tests still run with no display at all.
//!
//! ## Hand-written protocol tables
//!
//! `wl_proxy_marshal_flags` needs a `wl_interface` table for each request. The
//! core protocol's are exported by `libwayland-client.so`; `xdg_shell` is not
//! needed, because GTK owns the toplevel. The rest (text input, pointer
//! constraints, relative pointer, viewporter) are written out in `protocol`,
//! because GTK exports no tables to borrow and generating them would add a
//! build-time dependency on `wayland-protocols`.
//!
//! **A signature wrong by one argument corrupts the wire.** So take every
//! signature and count from `wayland-scanner private-code` output, not from the
//! protocol description; `pointer_capture_tables_match_wayland_scanner` in the
//! tests pins the pointer ones. Generate, rather than hand-write, anything more.
//!
//! ## The engine's surface is a subsurface, not a toplevel
//!
//! GTK owns the toplevel ([`cordial_window::host_window`], the definition the
//! shell uses), and the engine's `wl_surface` is a `wl_subsurface` of it over the
//! window's content area. Consequences:
//!
//! GTK's `wl_display` is the *only* connection in the process. Object ids are
//! scoped to a connection, so a subsurface cannot parent to a surface on another;
//! `open` takes GDK's display rather than calling `wl_display_connect`, and Mesa
//! is handed the same pointer (see `egl_get_display`).
//!
//! `wl_subsurface.set_desync` is not optional. A subsurface starts
//! *synchronised*, so the engine's frames would appear only when GTK happened to
//! repaint.
//!
//! `set_position` **is** latched on the parent's commit, so moving the canvas
//! needs GTK to repaint afterwards (`HostWindow::queue_commit`).
//!
//! Input is filtered by surface. Cordial's `wl_pointer` shares the seat with
//! GDK's, so it sees `enter` for the header bar too; `pointer_enter` records the
//! surface and nothing is delivered unless it is the engine's.
//!
//! ## A web-view dialog is invisible unless the canvas is lowered
//!
//! A new subsurface sits immediately above its parent, and an `AdwDialog` draws
//! inside GTK's own toplevel surface, so the engine's canvas covers it
//! completely. The user sees a blank window, because Roblox stops drawing once it
//! believes a web view covers it. A nested compositor screenshot does not show
//! this; check on a real desktop.
//!
//! So [`WaylandWindow::webview_dialog_opened`] and
//! [`WaylandWindow::webview_dialog_closed`] `place_below`/`place_above` the
//! subsurface against `parent_surface` while at least one dialog is open,
//! reference-counted so two dialogs cannot raise it early. **Never leave it
//! lowered**: it would be invisible with no dialog open. Reordering is latched on
//! the *parent's* commit, so `set_engine_stacking` commits `parent_surface`
//! itself as `sync_canvas_geometry` does; asking GTK to redraw is not the same as
//! GTK having redrawn (issue #7).
//!
//! ## `zwp_text_input_v3`: declare every event of the version bound
//!
//! The compositor sends whatever the bound version has, starting as soon as the
//! toplevel takes keyboard focus. A table one event short makes libwayland refuse
//! the event and put the **whole display** into a permanent error state, which
//! freezes every client on the connection, with `errno` left stale rather than
//! `EPROTO`. So `bind` takes its version from
//! `TEXT_INPUT_MANAGER_INTERFACE.version`, and `protocol` declares the complete
//! event set for it (`docs/analysis/log-window-graphics.md`).
//!
//! The text editor is a real `gtk::Text` over the focused box, so GDK has its own
//! `zwp_text_input_v3` then. Cordial's is left disabled while a box has focus
//! (`sync_ime_focus`): the widget holds the text, the caret rectangle and the
//! surrounding context. Two enabled objects on one seat would be a much harder
//! bug.
use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use super::{canvas_size, clipboard, editor_font, input, parse_scale, scale_override, set_screen_px, trace, window};

mod drag_hold;
mod keyboard;
mod libs;
mod lock_state;
mod native_window;
mod open;
mod placement;
mod pointer;
mod pointer_lock;
mod protocol;
mod pump;
mod relative;
mod text_input;
mod textbox;
mod touch;
use keyboard::XkbState;
use libs::{WlClient, WlEgl};
pub use native_window::overrides;
pub use open::open;
use open::TouchStandIn;
pub(crate) use placement::present_canvas;
#[cfg(test)]
pub(crate) use placement::take_pending_title_bar;
pub use placement::{current_title_bar, set_title_bar};
use pointer::to_pixels;
pub(crate) use pointer_lock::pointer_lock_report;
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

/// The GTK window the engine's surface hangs under.
///
/// GTK objects are `Rc`-refcounted, not atomically, so touching this from two
/// threads corrupts a refcount rather than failing a lock. Everything that
/// reaches it — `open`, `pump`, the geometry sync — runs on the thread that
/// called `open`, which is the same thread `looper::pump` runs on, which is
/// the thread Android calls the UI thread. Nothing else may touch it, and
/// that is the whole justification for the `unsafe impl` below.
struct HostWindowCell(cordial_window::host_window::HostWindow);
// SAFETY: see above — main-thread-only by construction, and only reachable
// through `&WaylandWindow`, whose other users (Mesa's EGL/Vulkan paths, from
// the engine's render thread) never call the methods that go through here.
unsafe impl Send for HostWindowCell {}
unsafe impl Sync for HostWindowCell {}

/// What the editor overlay was last drawn from, to skip redrawing it unchanged.
type TextOverlayKey = (u32, u64, String, i32, cordial_linker_sys::game_activity::RawTextBoxInfo);

pub struct WaylandWindow {
    wl: WlClient,
    egl: Option<WlEgl>,
    display: *mut c_void,
    host: HostWindowCell,
    /// The `GdkSurface` the canvas answers to for GDK's touch handler. Held
    /// only so it lives as long as the canvas does; see
    /// `open::attach_touch_stand_in`.
    _touch_stand_in: TouchStandIn,
    // Kept named and typed even though only `surface`/`subsurface`/`compositor`
    // are read again after construction — the rest are still owned proxies for
    // the life of this one-window-per-process runtime (the same scope
    // `window.rs`'s `HostWindow` has), and naming them documents the object
    // graph a future teardown or diagnostic would need, rather than letting
    // it go unrecorded because nothing currently reads it back.
    //
    // `compositor` itself is read again, in `set_engine_stacking`, to build
    // the opaque region sent in the same commit as the restack.
    compositor: *mut c_void,
    #[allow(dead_code)]
    subcompositor: *mut c_void,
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
    /// Cordial's own `wl_pointer`, and `wl_keyboard` below. Null while the seat
    /// has none, and atomics for the reason `touch` is one.
    pointer: AtomicPtr<c_void>,
    watch_pointer: AtomicPtr<c_void>,
    keyboard: AtomicPtr<c_void>,
    /// The seat's `wl_touch`, or null on a seat with no touchscreen.
    ///
    /// An atomic rather than a plain pointer, because a device can appear
    /// *after* `open` has finished: `open::seat_capabilities` binds it from a
    /// later `capabilities` event, by which time `WaylandWindow` is behind a
    /// `OnceLock` and immutable. Read only to answer "have we got one already",
    /// so `Relaxed` is enough -- every write happens on the pump thread, which
    /// is also the only reader.
    touch: AtomicPtr<c_void>,
    text_input: *mut c_void,
    /// `zwp_pointer_constraints_v1`, or null on a compositor that has none.
    /// Null is not an error: everything except pointer capture works without
    /// it, exactly as text entry works without `zwp_text_input_manager_v3`.
    pointer_constraints: *mut c_void,
    /// Kept so that a relative pointer can be made for a `wl_pointer` GDK gets
    /// after `open`. Null without the protocol.
    relative_pointer_manager: *mut c_void,
    /// The `zwp_relative_pointer_v1` for GDK's pointer, or null while there is no
    /// pointer to capture. It delivers `relative_motion` whenever the
    /// pointer has focus, lock or no lock; `dispatch_relative_motion` is what
    /// decides to act on it, so there is nothing to create and destroy per
    /// lock.
    relative_pointer: AtomicPtr<c_void>,
    /// The live `zwp_locked_pointer_v1`, or null when the pointer is free.
    /// Destroying this object *is* the release — there is no "unlock" request
    /// — so this being null and the pointer being free are the same statement.
    locked_pointer: Mutex<*mut c_void>,
    /// When the current lock was asked for, so a compositor that silently
    /// declines can be reported once instead of leaving the camera dead with no
    /// explanation. `None` while no request is outstanding.
    lock_requested_at: Mutex<Option<std::time::Instant>>,
    /// When the compositor last deactivated a lock Cordial still wants, or
    /// `None` while the lock is active. See [`WaylandWindow::sync_pointer_lock`]
    /// -- a deactivation that is never reversed is otherwise permanent.
    lock_inactive_since: Mutex<Option<std::time::Instant>>,
    conn_fd: c_int,

    buffers: Mutex<Geometry>,
    /// Physical pixels per surface-local unit, as `f32` bits.
    ///
    /// The engine's framebuffer and everything it says or is told about
    /// positions are physical; GTK's allocations and `wl_pointer` are logical.
    /// Written with `buffers` by [`Self::apply_resize`], on the main thread,
    /// and read from anywhere: asking GTK instead would be asking from the
    /// engine's render thread too.
    scale: AtomicU32,
    /// Where the canvas currently sits inside the parent surface. Compared
    /// against the content widget's allocation every pump so a resize or a
    /// header-bar height change moves the subsurface exactly once, rather than
    /// re-sending `set_position` on every tick.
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

    /// The `GameActivity` handle `pump_input_events` was last called with.
    /// AGDK callbacks (`surface_resized` in particular) need this, but they
    /// run from inside `wl_display_dispatch_pending`, invoked from listener
    /// callbacks that have no handle parameter of their own — the protocol's
    /// event signatures are fixed, not something this module can extend. `0` is
    /// "no handle observed yet", which is never a real `GameActivity` handle.
    active_handle: AtomicI64,

    /// How many web-view dialogs are currently open. `place_below`/
    /// `place_above` are only issued on the 0-to-1 and 1-to-0 edges (see
    /// [`Self::webview_dialog_opened`]) so a second dialog opening while the
    /// first is still up does not re-lower an already-lowered subsurface, and
    /// closing one of two leaves the engine correctly hidden until the last
    /// one goes.
    open_web_view_dialogs: AtomicI32,
    text_overlay_visible: AtomicBool,
    /// Whether the canvas may be lowered yet. See [`WaylandWindow::reconcile_stacking`].
    stacking_gate: Mutex<cordial_host_core::stacking_gate::Gate>,
    /// Whether the compositor has `wp_presentation`, so GDK's frame timings can
    /// say a frame reached the screen.
    presentation_reported: bool,
    text_overlay_cache: Mutex<Option<TextOverlayKey>>,
    /// What `nativeGetTextBoxInfo` last said, for the focus generation it said
    /// it about. See [`WaylandWindow::polled_textbox_info`] — this exists so
    /// the ticks between polls keep drawing the editor where the last poll put
    /// it, rather than dropping back to the fallback bar and flickering
    /// between the two at half the pump rate.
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
// ever touched from the single input-pump thread, matching the file-level
// "must never block" constraint `window.rs` documents for X11) or a host
// library handle from a library this runtime never closes.
unsafe impl Send for WaylandWindow {}
unsafe impl Sync for WaylandWindow {}

static WINDOW: OnceLock<WaylandWindow> = OnceLock::new();

/// TEMPORARY INSTRUMENTATION -- not for commit. `CORDIAL_INSTR=1`.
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

    /// The window `HostWindowCell` wraps.
    ///
    /// Two callers were both blocked on this and neither invented a second
    /// way to reach the window: `load.rs`'s `wire_refresh_rate` names it in
    /// its own doc comment as the one thing missing before
    /// `gdk::Display::monitor_at_surface` can say which output the window is
    /// actually on, and `cordial_runtime::webview`'s presenter (installed
    /// from `load.rs`, right after `webview::arm`) needs exactly this to
    /// attach an opened web window to. Reading it is safe under the same
    /// rule `HostWindowCell`'s own `unsafe impl Send`/`Sync` already states:
    /// everything that reaches this window runs on the thread that called
    /// `open`, and both callers above only ever do so from inside a
    /// `glib::MainContext` closure that main thread itself runs.
    pub fn window(&self) -> &gtk4::Window {
        self.host.0.window()
    }

    pub fn connection_fd(&self) -> c_int {
        self.conn_fd
    }

    /// The pointer `eglGetPlatformDisplay`/`eglCreateWindowSurface` need —
    /// see `egl_get_display`/`egl_create_window_surface` in [`overrides`] for
    /// why the engine's own plain `eglGetDisplay(EGL_DEFAULT_DISPLAY)` call
    /// cannot be left to Mesa's own auto-connect.
    pub fn wl_display(&self) -> *mut c_void {
        self.display
    }

    pub fn wl_surface(&self) -> *mut c_void {
        self.surface
    }

    /// The `wl_egl_window*` EGL surfaces are created against, creating it on
    /// first use (the engine may call `eglCreateWindowSurface` more than once
    /// across its lifetime in principle; `wl_egl_window_create` must only run
    /// once per `wl_surface`).
    fn egl_window(&self) -> Option<*mut c_void> {
        let mut slot = self.egl_window.lock().unwrap_or_else(|e| e.into_inner());
        if !slot.is_null() {
            return Some(*slot);
        }
        let egl = self.egl.as_ref()?;
        let (w, h, _) = self.geometry();
        // Physical pixels: this is the size of the buffer, and Mesa allocates
        // exactly what it is given whatever the surface's scale.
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

/// Whether the compositor currently gives this window keyboard focus, for the
/// pump to hand on to the engine, which otherwise believes it is always focused
/// and renders at full rate behind whatever the user switched to.
///
/// **`GdkToplevelState::FOCUSED`, not this module's own `KEYBOARD_FOCUSED`.** It
/// is what `xdg_toplevel.configure` said, which is what Android's
/// `hasWindowFocus` corresponds to, and it comes from the same place as
/// [`visible`]. It drops within one pump tick of a minimise, where `SUSPENDED`
/// takes about four seconds.
///
/// `None` until GTK has a toplevel; see [`visible`] for why that is not
/// `Some(false)`.
pub fn focused() -> Option<bool> {
    current().and_then(|w| w.host.0.focused())
}

/// Whether the compositor still considers this window visible, for the pump's
/// throttle policy.
///
/// `None` is "not known yet" and must not be read as "not visible" — see
/// [`cordial_window::host_window::HostWindow::visible`], which carries the
/// protocol detail and the note about what was measured rather than assumed.
pub fn visible() -> Option<bool> {
    current().and_then(|w| w.host.0.visible())
}

/// The physical size in millimetres of the monitor the window is on.
///
/// See [`cordial_window::host_window::HostWindow::monitor_physical_mm`], which
/// carries the reasoning about why it is the window's own monitor rather than
/// the first in the list.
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
/// end the process**; without it the client runs headless, holding the profile's
/// `flock`.
///
/// GTK owns the `xdg_toplevel`, so the compositor's `close` goes to GTK, whose
/// default handler destroys the window and drops its `GdkSurface`.
/// `HostWindow::wl_surface` reads that surface, so `None` means GTK no longer has
/// a window.
///
/// Deliberately not a minimise or hide check: GTK4 keeps a minimised window
/// realised. A false positive here exits a session somebody was using.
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
