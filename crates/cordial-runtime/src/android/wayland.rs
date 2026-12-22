//! The native Wayland backend.
//!
//! [ADR-011](../../../../docs/adr/ADR-011-wayland-and-libadwaita.md) makes
//! Wayland the target and X11 the diagnostic fallback. `window.rs` dlopens
//! libX11 rather than linking it, so the loader and asset tests still run
//! with no display at all; this module follows the same rule for
//! `libwayland-client.so.0`, `libwayland-egl.so.1` and `libxkbcommon.so.0`.
//!
//! ## One hand-written protocol table is left, and that is one too many
//!
//! `wl_proxy_marshal_flags` needs a `wl_interface` table to know how many
//! arguments a request takes and of what type, and the core protocol's tables
//! are compiled into `libwayland-client.so` and exported as data symbols —
//! `dlsym` reaches them the same way it reaches `XOpenDisplay` in `window.rs`.
//!
//! This module used to hand-write two protocols that nothing exports, because no
//! `wayland-protocols` XML was available to generate from. `xdg_shell` is now
//! gone: GTK owns the `xdg_toplevel`, and the subsurface role this module uses
//! instead is core protocol. `text-input-unstable-v3` is still hand-written,
//! and is the one interface, in `protocol`, whose event count is this module's assertion
//! rather than the library's — see the note on its live bug further down, and
//! notice that the failure mode it shows is precisely the failure mode a
//! hand-written table has.
//!
//! **Do not add another.** A signature that is wrong by one argument makes
//! `wl_proxy_marshal_flags` read the wrong number or type of variadic
//! arguments and corrupts the wire, and this module's comments record a crash of
//! exactly that family. If a further protocol is genuinely needed
//! here, generate it — or take it from GTK, which is in the process now.
//!
//! **Two more were added anyway, and this paragraph is the justification owed
//! for it.** `pointer-constraints-unstable-v1` and
//! `relative-pointer-unstable-v1` are what a locked pointer is made of, and
//! neither of the two escapes above was open. Taking them from GTK does not
//! work: `nm -D` on this host's `libgtk-4.so.1` exports no
//! `zwp_pointer_constraints_v1_interface`, and `strings` finds neither
//! interface name anywhere in the library, so GDK4 does not speak either
//! protocol and has no table to borrow. Generating them needs
//! `wayland-protocols`' XML, and this host has no `/usr/share/wayland-protocols`
//! at all — a build-time dependency on a package the developer does not have
//! installed is a worse trade than four small tables.
//!
//! So the mitigation is the one the failure above actually calls for. Every
//! signature in `protocol` was taken from `wayland-scanner private-code` run over the
//! upstream XML and copied from its output rather than written from the
//! protocol description, all four interfaces are version 1 with no `since`
//! prefixes to get wrong, and `pointer_constraints_tables_match_wayland_scanner`
//! in the tests pins each signature string and every count against what that
//! generator emitted. That is a weaker guarantee than generating at build time
//! and a much stronger one than reading the XML and typing what it seemed to
//! say.
//!
//! ## The engine's surface is a subsurface, not a toplevel
//!
//! This module used to give the engine an `xdg_toplevel` of its own, which made
//! the engine's canvas *the whole window*: no titlebar, no client-side
//! decorations, and nowhere to put anything of Cordial's beside the canvas.
//! ADR-011 already said the window is GTK4 + libadwaita and that the shell's
//! window and this one "are the same window"; a bare toplevel here was the
//! part that had not caught up.
//!
//! So GTK owns the toplevel now — [`cordial_window::host_window`], the same
//! definition the shell binary uses — and the engine's `wl_surface` is a
//! `wl_subsurface` of it, positioned over the window's content area.
//! Consequences worth knowing before changing anything here:
//!
//! GTK's `wl_display` is the *only* connection in the process. Wayland object
//! ids are scoped to the connection that made them, so a subsurface cannot
//! parent to a surface on another one; `open` takes GDK's display rather than
//! calling `wl_display_connect`, and Mesa is handed the same pointer (see
//! `egl_get_display`, whose comment on the second-connection hazard now
//! applies to GDK's connection rather than to one of this module's own).
//!
//! `wl_subsurface.set_desync` is not optional. A subsurface starts
//! *synchronised*, meaning its commits do not take effect until the parent
//! commits — the engine would present frames that appear only when GTK
//! happened to repaint, which for a static window is never.
//!
//! `set_position` is the mirror image: it *is* latched on the parent's commit,
//! so moving the canvas needs GTK to repaint afterwards
//! (`HostWindow::queue_commit`).
//!
//! Input is filtered by surface. Cordial's `wl_pointer` is a second pointer
//! object on the same seat as GDK's, so it sees `enter` for the header bar
//! too; forwarding those to the engine would have it react to clicks on the
//! window controls. `pointer_enter` records which surface the pointer is on
//! and nothing is delivered unless it is the engine's.
//!
//! ## A web-view dialog is invisible by default, and this is why
//!
//! **Reported as "opening the server browser turns the whole window
//! white/blank", and it is neither white nor blank.** A first pass at this
//! screenshotted a nested compositor and saw the real page, no engine canvas
//! in the way, and wrote up "does not reproduce" -- wrong, and wrong for a
//! reason worth naming: a nested compositor gives every one of
//! its clients its own fresh stacking order, so the bug this module has cannot
//! show up inside one. The tenth instrument fault of this kind recorded here;
//! see AGENTS.md and `docs/adr/ADR-011-wayland-and-libadwaita.md`'s own list.
//! Confirmed instead by the maintainer, on the real desktop, undialled.
//!
//! The actual mechanism is `wl_subsurface` stacking, and it is exactly what
//! this module already says about `get_subsurface`: the engine's canvas is
//! "positioned over the window's content area". A newly created subsurface's
//! default z position is immediately above its parent, and nothing in this
//! module ever moved it -- `grep` for `place_above`/`place_below` before this
//! change found neither. An `AdwDialog` is not a second `xdg_toplevel`; per
//! `cordial_window::webview`'s own module doc it "draws inside its parent's
//! own surface", meaning inside GTK's *toplevel* `wl_surface` -- the very
//! surface the engine's subsurface sits in front of by default. So the
//! moment a web-view dialog opens, it is painted correctly, into a surface
//! that is there, and then the engine's own canvas -- still compositing
//! above it every frame -- covers it completely. What the user sees is the
//! engine's ordinary rendering, blank because Roblox itself stops drawing
//! its own content once it believes a web view is covering it (the
//! maintainer's own diagnosis, and the reason "blank" rather than "white" is
//! the more precise word).
//!
//! The fix is [`WaylandWindow::webview_dialog_opened`] /
//! [`WaylandWindow::webview_dialog_closed`]: `place_below`/`place_above` the
//! engine's subsurface against `parent_surface` for exactly as long as at
//! least one dialog is open, reference-counted rather than a bare flag so a
//! second dialog opening while the first is still up cannot re-lower an
//! already-lowered canvas, and closing one of two cannot raise it back too
//! early. **Never leave it lowered permanently** -- it is above by default
//! for the ordinary case, which is Roblox running with no dialog open, and a
//! permanently-lowered canvas would be invisible then instead.
//!
//! Like `set_position`, `place_above`/`place_below` are requests on the
//! *subsurface* but are double-buffered on the *parent's* next commit (the
//! Wayland protocol XML says so explicitly for reordering requests, the same
//! paragraph that says it for `set_position`). `set_engine_stacking` follows
//! `sync_canvas_geometry`'s own fix for that -- `HostWindow::queue_commit`
//! plus an explicit `wl_surface.commit` on `parent_surface` right here,
//! because asking GTK to redraw is not the same as GTK having redrawn (see
//! `sync_canvas_geometry`'s "issue #7" comment for the full account of why
//! the direct commit is the one that is not optional).
//!
//! ## `zwp_text_input_v3` had a version-2 event table written to version 1
//!
//! **Correction to what this comment used to say.** It recorded `interface
//! 'zwp_text_input_v3' has no event 8` as a live bug and explained it as
//! "event 8 exists in `zwp_text_input_v2`", a different protocol. That is
//! wrong, and the real explanation is entirely inside this module.
//!
//! `zwp_text_input_v3` **version 2** — which is what GNOME 50's mutter
//! advertises, and what the `bind` in `open` has always asked for — adds three
//! events to the six version 1 has: `action` (6), `language` (7) and
//! `preedit_hint` (8). Event 8 is `preedit_hint`. The table here declared six.
//! An object's version on the wire is inherited from the object that created
//! it, and nothing about passing a smaller number to `wl_proxy_marshal_flags`
//! changes what the compositor believes it may send — so binding the manager
//! at 2 and describing the child at 1 asks for events this module then cannot
//! receive.
//!
//! Measured on the wire, `WAYLAND_DEBUG=1`, before the fix:
//!
//! ```text
//! wl_registry#107.global(26, "zwp_text_input_manager_v3", 2)
//!  -> wl_registry#107.bind(26, "zwp_text_input_manager_v3", 2, new id [unknown]#74)
//!  -> zwp_text_input_manager_v3#74.get_text_input(new id [unknown]#71, wl_seat#103)
//! zwp_text_input_v3#71.enter(wl_surface#47)
//! ```
//!
//! Note the last line: the compositor starts talking to this object as soon as
//! the toplevel takes keyboard focus, with no `enable` sent and no field
//! clicked. There is no window in a session where it is dormant.
//!
//! The failure that follows is *not* a protocol error and this is worth being
//! precise about, because a wrong errno sends the next person somewhere else.
//! Reproduced standalone against this same compositor, by binding `wl_seat` at
//! version 8 behind a deliberately one-event table:
//!
//! ```text
//! interface 'wl_seat' has no event 1
//! roundtrip=-1  wl_display_get_error=11 (Resource temporarily unavailable)
//! ```
//!
//! libwayland refuses the event, puts the *whole display* into a permanent
//! error state, and leaves `errno` at whatever it was — 11, not 71. Every
//! client on the connection stops, which is the freeze. A `wl_display.error`
//! sent by the compositor is the other thing, gives 71 (`EPROTO`), and prints
//! `<interface>#<id>: error <code>: <reason>` first.
//!
//! The rule this module already applied to `wl_pointer`/`wl_keyboard` is the fix,
//! plus its converse: declare the complete event set for the version bound, and
//! never bind above the version whose table is written in `protocol`. `bind` now takes
//! its version from `TEXT_INPUT_MANAGER_INTERFACE.version` so the two cannot
//! drift apart when wayland-protocols ships a version 3.
//!
//! One thing established earlier and still true, from `WAYLAND_DEBUG=1`:
//! bringing GTK into the process does not add a second text-input object.
//! There is exactly one `get_text_input` on the connection and it is this
//! module's, because GDK creates its own only when a GTK text widget takes
//! focus, and this window has none. That stops being true the moment anything
//! focusable-and-editable is added to the window — two `zwp_text_input_v3`
//! objects on one seat from one client would be a new and much harder bug, and
//! whoever adds an editor widget here has to resolve which of the two speaks
//! for Cordial before doing it.
//!
//! **That happened on 2026-08-25, and the answer is GTK's.** The overlay is now
//! a real `gtk::Text` placed on the focused box, so GDK does create a second
//! `zwp_text_input_v3`, and this module's is no longer enabled while a box has
//! focus -- see `sync_ime_focus`. The widget is the one holding the text, the
//! caret rectangle and the surrounding context, which is everything an input
//! method is given in order to do its job, so it is the one that should have
//! them. This module's object still exists and still receives `enter`; it is
//! simply dormant, and is kept rather than destroyed so that whether two of
//! them on one seat is tolerated stays a question this can answer by running.
use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

use super::{canvas_size, clipboard, editor_font, input, scale_override, set_screen_px, trace, window};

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
    /// `open` has returned -- see [`WaylandWindow::bind_touch`], which is what
    /// makes a touchscreen plugged in mid-session work.
    seat: *mut c_void,
    #[allow(dead_code)]
    pointer: *mut c_void,
    /// GDK's `wl_pointer`, borrowed for pointer constraints and relative
    /// motion. GDK owns and destroys it; Cordial must never attach its core
    /// pointer listener to this object or release it.
    capture_pointer: *mut c_void,
    #[allow(dead_code)]
    keyboard: *mut c_void,
    /// The seat's `wl_touch`, or null on a seat with no touchscreen.
    ///
    /// An atomic rather than a plain pointer like `pointer` and `keyboard`
    /// beside it, because this is the one device that can appear *after*
    /// `open` has finished: `open::seat_capabilities` binds it from a later
    /// `capabilities` event, by which time `WaylandWindow` is behind a
    /// `OnceLock` and immutable. Read only to answer "have we got one already",
    /// so `Relaxed` is enough -- every write happens on the pump thread, which
    /// is also the only reader.
    touch: std::sync::atomic::AtomicPtr<c_void>,
    text_input: *mut c_void,
    /// `zwp_pointer_constraints_v1`, or null on a compositor that has none.
    /// Null is not an error: everything except pointer capture works without
    /// it, exactly as text entry works without `zwp_text_input_manager_v3`.
    pointer_constraints: *mut c_void,
    /// The `zwp_relative_pointer_v1` for GDK's pointer, created once and kept
    /// for the process's life. It delivers `relative_motion` whenever the
    /// pointer has focus, lock or no lock; `dispatch_relative_motion` is what
    /// decides to act on it, so there is nothing to create and destroy per
    /// lock.
    relative_pointer: *mut c_void,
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
    text_overlay_cache: Mutex<Option<(u32, u64, String, i32, cordial_linker_sys::game_activity::RawTextBoxInfo)>>,
    /// What `nativeGetTextBoxInfo` last said, for the focus generation it said
    /// it about. See [`WaylandWindow::polled_textbox_info`] — this exists so
    /// the ticks between polls keep drawing the editor where the last poll put
    /// it, rather than dropping back to the fallback bar and flickering
    /// between the two at half the pump rate.
    polled_textbox_info: Mutex<Option<PolledTextBoxInfo>>,
    /// See [`WaylandWindow::resolve_textbox_geometry`].
    last_placement: Mutex<Option<LastPlacement>>,
    engine_lock_poll: Mutex<Option<(std::time::Instant, bool)>>,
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
/// pump to hand on to the engine.
///
/// The engine was never told. `onWindowFocusChangedNative` reached it exactly
/// twice in a session — `true` inline in `cordial_game_activity_start`, and
/// `false` in `looper::teardown` — so for the whole of the run in between,
/// Roblox believed it was the focused window whatever the user was actually
/// looking at, and kept rendering and simulating at full rate behind whatever
/// they had switched to. That is the "takes away your resources from your
/// other programs when you are unfocused" report.
///
/// **`GdkToplevelState::FOCUSED`, not this module's own `KEYBOARD_FOCUSED`.**
/// The first attempt used the latter and it reported `Some(true)` on every
/// tick of a run in which the window had been minimised twenty seconds
/// earlier: `reconcile_keyboard_focus` was re-asserting focus from a stale
/// `LAST_ENTERED_SURFACE`, which is a bug in its own right and is fixed at
/// `keyboard::keyboard_leave`. Even with that fixed the toplevel's state is the better
/// source — it is what `xdg_toplevel.configure` said, which is what Android's
/// `hasWindowFocus` corresponds to, and it comes from the same place as
/// [`visible`] rather than from a second seat object tracking a related but
/// different question. Measured against the `minimise` script action it drops
/// `FOCUSED` within one pump tick, where `SUSPENDED` takes about four seconds.
///
/// `None` until GTK has a toplevel — see [`visible`] for why that is not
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

/// Whether the window has been closed.
///
/// **This is what makes closing the window end the process**, and until it
/// existed nothing did. `cordial-run` had no run-until-the-window-closes mode
/// at all: `--run` was a hard timer, the shell passed it a day, and closing the
/// window left the client running headless for the rest of that day — holding
/// the profile's `flock` the whole time, so the launcher refused to start
/// anything and the only way out was `kill`. It was observed in the wild, on a
/// client reparented to systemd after its launcher quit, holding the
/// developer's real profile for half an hour.
///
/// The signal is GTK's `wl_surface` going away. GTK owns the `xdg_toplevel`
/// (see the module doc), so the compositor's `close` event is delivered to GTK,
/// not here; GTK's default handler destroys the window, which unrealizes it and
/// drops its `GdkSurface`. `HostWindow::wl_surface` reads that surface, so
/// `None` is "GTK no longer has a window", which is a stronger and simpler
/// statement than trying to intercept a protocol event that is not this module's
/// to receive.
///
/// Deliberately not a minimise or a hide check: GTK4 keeps a minimised window
/// realized, so this cannot fire for one. A false positive here exits a session
/// somebody was using, which is worse than the bug being fixed, so the
/// condition is the narrow one.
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
