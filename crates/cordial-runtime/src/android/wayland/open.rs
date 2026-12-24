//! Creating the window: the registry, the seat's capabilities and `open`.

use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

use super::libs::{WlClient, WlEgl};
use super::pointer::{canvas_scale, pack_pointer_position, to_pixels};
use super::pointer_lock::{drag_lock_allowed, no_drag_lock, no_pointer_lock, on_hyprland};
use super::protocol::{
    no_canvas_clamp, RegistryListener, SeatListener, TextInputListener, TouchListener, WlInterface,
    POINTER_CONSTRAINTS_INTERFACE, RELATIVE_POINTER_MANAGER_INTERFACE, TEXT_INPUT_INTERFACE,
    TEXT_INPUT_MANAGER_GET_TEXT_INPUT, TEXT_INPUT_MANAGER_INTERFACE, VIEWPORTER_GET_VIEWPORT, VIEWPORTER_INTERFACE,
    VIEWPORT_INTERFACE, VIEWPORT_SET_DESTINATION, WL_COMPOSITOR_CREATE_SURFACE, WL_DISPLAY_GET_REGISTRY,
    WL_REGISTRY_BIND, WL_SEAT_CAPABILITY_KEYBOARD, WL_SEAT_CAPABILITY_POINTER, WL_SEAT_CAPABILITY_TOUCH,
    WL_SEAT_GET_TOUCH, WL_SUBCOMPOSITOR_GET_SUBSURFACE, WL_SUBSURFACE_SET_DESYNC, WL_SUBSURFACE_SET_POSITION,
    WL_SURFACE_COMMIT,
};
use super::text_input::{ImeState, PendingImeGroup, TEXT_INPUT_LISTENER};
use super::touch::TOUCH_LISTENER;
use super::{current, Geometry, HostWindowCell, WaylandWindow, WINDOW};

/// What the seat said it has, filled in by [`seat_capabilities`] before any
/// device is asked for.
static SEAT_CAPS: AtomicU32 = AtomicU32::new(0);

/// `wl_seat.capabilities`, which arrives once during `open`'s roundtrip and
/// again whenever the seat's set of devices changes.
///
/// **The later ones are the point.** This used to store and stop, and `open`
/// read the atomic exactly once to decide which devices to ask for -- so a
/// device plugged in after startup updated a number nothing looked at again,
/// and was silently ignored for the life of the session. Touch was picked up
/// first; a keyboard or mouse that arrived late stayed dead, on sway in every
/// run, while GTK's own widgets went on hearing it.
///
/// A device can also go and come back, which is what a wireless keyboard does
/// when it is the only one on the seat. The compositor may retire the old
/// object when that happens and wlroots does, so a keyboard or pointer whose
/// capability is withdrawn is dropped here and asked for afresh next time.
unsafe extern "C" fn seat_capabilities(_data: *mut c_void, seat: *mut c_void, caps: u32) {
    let previous = SEAT_CAPS.swap(caps, Ordering::SeqCst);
    if previous == caps {
        return;
    }
    // `current()` is `None` for the first of these events, which arrives inside
    // `open`'s own roundtrip before the window is published -- and that is the
    // one case that needs no help, because `open` reads the atomic immediately
    // afterwards and binds from it.
    let _ = seat;
    let Some(w) = current() else { return };
    tracing::info!(
        target: "wayland",
        "the seat's devices changed: pointer={} keyboard={} touch={}",
        caps & WL_SEAT_CAPABILITY_POINTER != 0,
        caps & WL_SEAT_CAPABILITY_KEYBOARD != 0,
        caps & WL_SEAT_CAPABILITY_TOUCH != 0
    );
    if caps & WL_SEAT_CAPABILITY_POINTER != 0 {
        w.bind_pointer();
    } else {
        w.drop_pointer();
    }
    if caps & WL_SEAT_CAPABILITY_KEYBOARD != 0 {
        w.bind_keyboard();
    } else {
        w.drop_keyboard();
    }
    if caps & WL_SEAT_CAPABILITY_TOUCH != 0 {
        w.bind_touch();
        // Deliberately not `input::report_touchscreen(true)`, which this used
        // to call for consistency. The engine took `isTouchDevice` during
        // startup and this build exposes no native by which a platform revises
        // it, so it still believes there is no touchscreen. The join seed
        // follows what the engine was told: with the call, it stopped hovering
        // while the engine went on waiting for input, and Bee Swarm Simulator
        // stayed on "Loading..." (3 of 3, docs/analysis/movement-keys.md).
    }
    // A withdrawn touch capability leaves the `wl_touch` object in place, where
    // the keyboard and pointer above are dropped, and that is a stated limit
    // rather than a considered release policy. A screen unplugged and plugged
    // back in therefore reuses the same object. Whether a compositor resumes
    // delivering to it is **not tested** -- nobody here has a touchscreen to
    // unplug -- and if one does not, touch would stay dead until the client
    // restarts.
    //
    // What must not be left in place is the engine's idea of what is on the
    // glass, so anything still down is cancelled. A contact nothing ever closes
    // is a finger the engine believes is held for the rest of the session.
    else if previous & WL_SEAT_CAPABILITY_TOUCH != 0 {
        tracing::info!(target: "wayland", "the seat withdrew its touch capability");
        let (cw, ch, _) = w.geometry();
        super::input::touch_cancel(w.active_handle.load(Ordering::Relaxed), (cw, ch), w.now_ms());
    }
}

unsafe extern "C" fn seat_name(_data: *mut c_void, _seat: *mut c_void, _name: *const std::ffi::c_char) {}

impl WaylandWindow {
    /// Ask `seat` for one of its devices and listen to it.
    ///
    /// Only for a capability the seat has advertised: asking for one it has not
    /// disconnects the client rather than returning null.
    pub(super) fn bind_seat_device<L>(
        &self,
        seat: *mut c_void,
        request: u32,
        interface: *const WlInterface,
        version: u32,
        listener: &'static L,
    ) -> *mut c_void {
        // SAFETY: `seat` is a live `wl_seat` proxy `open` bound at `version`,
        // `interface` is the one `request` makes, and `listener` is a `'static`
        // array with one slot per event of that interface.
        unsafe {
            let device = (self.wl.marshal_flags)(seat, request, interface, version, 0, std::ptr::null_mut::<c_void>());
            if device.is_null() {
                tracing::warn!(target: "wayland", "wl_seat request {request} returned nothing");
                return device;
            }
            (self.wl.add_listener)(device, listener as *const L as *const c_void, std::ptr::null_mut());
            (self.wl.flush)(self.display);
            device
        }
    }

    /// Forget a device whose capability the seat withdrew.
    ///
    /// Not only cleared: a compositor that kept the old object alive would
    /// deliver to it and to its replacement, and every key would arrive twice
    /// (`INFERRED`; wlroots retires the old one). A version 1 device has no
    /// `release` request, so this is all there is to do, and libwayland discards
    /// whatever is still sent to it. The watching pointer is version 5 and has
    /// one; not sending it leaves the compositor one idle object.
    pub(super) fn drop_seat_device(&self, slot: &AtomicPtr<c_void>) {
        let device = slot.swap(std::ptr::null_mut(), Ordering::Relaxed);
        if !device.is_null() {
            // SAFETY: a live proxy this module made, and the slot was its only
            // holder.
            unsafe { (self.wl.proxy_destroy)(device) };
        }
    }
}

static SEAT_LISTENER: SeatListener = SeatListener { capabilities: seat_capabilities, name: seat_name };

/// The unmapped `GdkSurface` [`attach_touch_stand_in`] makes. GTK refcounts
/// non-atomically, so this is main-thread-only like `HostWindowCell`; nothing
/// ever touches it again after `open` stores it, and it is never dropped,
/// because `WINDOW` lives for the whole process.
pub(super) struct TouchStandIn(#[allow(dead_code)] gtk4::gdk::Surface);
// SAFETY: see above -- created on the thread that called `open`, never used
// again, and not dropped before the process exits.
unsafe impl Send for TouchStandIn {}
unsafe impl Sync for TouchStandIn {}

// -------------------------------------------------------------- construction

/// Collected while walking `wl_registry`'s globals. A plain struct on the
/// stack rather than anything in `WaylandWindow`, because at this point in
/// `open()` there is no window yet to attach it to — this is the same
/// chicken-and-egg `window.rs` does not have to solve (X11 resource ids are
/// valid the moment they are allocated; Wayland globals have to be *told
/// about* before they can be bound).
#[derive(Default)]
struct Globals {
    compositor: Option<(u32, u32)>,
    subcompositor: Option<(u32, u32)>,
    seat: Option<(u32, u32)>,
    text_input_manager: Option<(u32, u32)>,
    pointer_constraints: Option<(u32, u32)>,
    viewporter: Option<(u32, u32)>,
    relative_pointer_manager: Option<(u32, u32)>,
    /// Only whether it exists, never bound: GDK binds `wp_presentation` for the
    /// window's own frames, and the question here is whether GDK's frame
    /// timings can report a presentation at all. See
    /// `HostWindow::present_probe_committed`.
    presentation: bool,
}

unsafe extern "C" fn registry_global(
    data: *mut c_void,
    _registry: *mut c_void,
    name: u32,
    interface: *const c_char,
    version: u32,
) {
    // SAFETY: `data` is the `*mut Globals` this listener was registered with
    // in `add_listener`, and the callback is only ever invoked by the
    // Wayland event loop on that same registry.
    let globals = unsafe { &mut *(data as *mut Globals) };
    // SAFETY: `wl_registry.global`'s `interface` argument is a NUL-terminated
    // string per the protocol.
    let iface = unsafe { CStr::from_ptr(interface) }.to_string_lossy();
    match iface.as_ref() {
        "wl_compositor" => globals.compositor = Some((name, version)),
        "wl_subcompositor" => globals.subcompositor = Some((name, version)),
        "wl_seat" => globals.seat = Some((name, version)),
        "zwp_text_input_manager_v3" => globals.text_input_manager = Some((name, version)),
        "zwp_pointer_constraints_v1" => globals.pointer_constraints = Some((name, version)),
        "zwp_relative_pointer_manager_v1" => globals.relative_pointer_manager = Some((name, version)),
        "wp_viewporter" => globals.viewporter = Some((name, version)),
        "wp_presentation" => globals.presentation = true,
        _ => {}
    }
}

unsafe extern "C" fn registry_global_remove(_data: *mut c_void, _registry: *mut c_void, _name: u32) {
    // A global disappearing mid-session (compositor restart, seat unplug) is
    // not handled — the same scope Cordial's X11 backend keeps: one window,
    // fixed for the process's life. Noting rather than silently ignoring, in
    // case a future bug report starts here.
    super::trace(format_args!("wayland: a global was removed; not handled"));
}

static REGISTRY_LISTENER: RegistryListener =
    RegistryListener { global: registry_global, global_remove: registry_global_remove };

/// Give the canvas `wl_surface` something GDK's touch handler can hold.
///
/// **Issue #36: any touch on the engine's canvas killed the client with
/// SIGSEGV in `gdk_surface_handle_event`, reproduced on GTK 4.22.4 with a touch
/// injected by `tools/touch-compositor`.** GDK's `touch_handle_down` stores
/// `wl_surface_get_user_data(surface)` as the contact's surface and builds a
/// `GDK_TOUCH_BEGIN` on it without asking whether it is a `GdkSurface`.
/// `pointer_handle_enter` and `keyboard_handle_enter` both do ask, which is why
/// the canvas -- a plain `wl_surface` this file made, with no user data --
/// has never troubled the pointer. A touch on it therefore queued an event
/// whose surface was NULL (**INFERRED** from the 4.22 source; the fault site
/// and the cure are measured), and the main loop dereferenced it on the next
/// iteration, inside `HostWindow::pump`. `CORDIAL_NO_TOUCH=1` cannot prevent
/// it: that stops this module binding its own `wl_touch`, and GDK binds one
/// regardless -- the crash was reproduced with it set.
///
/// The stand-in is a toplevel `GdkSurface` that is never presented. GTK has
/// no widget for it, so a touch on the canvas is queued against it and
/// dropped, which is what ought to happen to a contact on a surface GTK does
/// not draw; the engine still gets the touch from this module's own `wl_touch`,
/// which filters by `wl_surface` pointer and never consults the user data.
///
/// **What this does to the pointer, measured.** The canvas used to fail GDK's
/// `GDK_IS_SURFACE` check on pointer enter and be ignored. With a user data it
/// passes, so GDK now takes pointer focus on the stand-in while the pointer is
/// over the canvas, and drops the events that follow because GTK has no widget
/// for it. The one visible difference is on the wire:
/// `tools/touch-compositor/touch-e2e.py --pointer-only` records the
/// `wl_pointer.set_cursor` requests, and where only this module's pointer sent one
/// over the canvas before, GDK's pointer now sends one as well, after it. That
/// is why the stand-in carries the `none` cursor: GDK attaches a NULL buffer for
/// it, so both requests hide the cursor. **INFERRED for a real cursor theme:**
/// the headless sway used for the measurement draws no arrow in any state, so
/// the two outcomes could not be told apart there, and the claim rests on GDK's
/// `_gdk_wayland_cursor_get_buffer` returning NULL for `none`.
///
/// The alternatives were worse. The toplevel's own `GdkSurface` would have GTK
/// hit-test canvas coordinates against the header bar and click whatever sits
/// under them. An empty input region on the canvas is the change
/// `set_engine_stacking` records as reverted, because a click then falls
/// through to the window behind.
fn attach_touch_stand_in(
    wl: &WlClient,
    host: &cordial_window::host_window::HostWindow,
    canvas: *mut c_void,
) -> TouchStandIn {
    use gtk4::glib::prelude::ObjectType;
    use gtk4::prelude::{SurfaceExt, WidgetExt};
    let stand_in = gtk4::gdk::Surface::new_toplevel(&host.window().display());
    // Hidden, because GDK sets the cursor for whichever surface holds its
    // pointer focus and a surface with none gets the default arrow -- which
    // lands after this module's own `hide_pointer` and puts the system cursor
    // back over the engine's own.
    stand_in.set_cursor(gtk4::gdk::Cursor::from_name("none", None).as_ref());
    // SAFETY: `canvas` is the live `wl_surface` proxy created in `create_canvas`, and
    // the pointer stored is the `GdkSurface` just made, which `TouchStandIn`
    // keeps alive for the life of the process. GDK only ever compares and
    // dereferences it as a `GdkSurface`.
    unsafe { (wl.set_user_data)(canvas, stand_in.as_ptr() as *mut c_void) };
    TouchStandIn(stand_in)
}

/// What GTK gave us to build inside.
struct Toplevel {
    host: cordial_window::host_window::HostWindow,
    display: *mut c_void,
    parent_surface: *mut c_void,
    /// x, y, width, height of the content area, in logical pixels.
    content: (i32, i32, i32, i32),
}

/// The globals nothing works without, bound.
struct Core {
    compositor: *mut c_void,
    subcompositor: *mut c_void,
    seat: *mut c_void,
    /// Kept for the second seat object `open` binds at another version.
    seat_name: u32,
    seat_ver: u32,
}

struct Canvas {
    surface: *mut c_void,
    subsurface: *mut c_void,
    viewport: *mut c_void,
    touch_stand_in: TouchStandIn,
    scale: f32,
    pixel_width: i32,
    pixel_height: i32,
}

/// GTK's half: the toplevel, mapped, and where the canvas goes inside it.
fn open_toplevel(width: u32, height: u32, title: &str) -> Result<Toplevel, String> {
    // ---- the window itself. GTK opens the connection, owns the
    // `xdg_toplevel`, draws the header bar and answers configure/ack; this
    // module's job starts at the content area and stops there. See the module
    // doc for why the engine's surface cannot live on a connection of its own.
    // GTK reads GSK_RENDERER when the toplevel is realised, so the choice has
    // to be made before `HostWindow` exists. It costs nothing to ask here: the
    // probe has been running since startup.
    cordial_window::gtk_renderer::settle();
    cordial_window::host_window::init_wayland()?;
    let host = cordial_window::host_window::HostWindow::with_canvas(title, width as i32, height as i32);

    // Size and maximised state from the last session on this profile, applied
    // before the window is presented so it maps at the remembered geometry
    // rather than snapping to it a frame later. Everything about the file --
    // where it lives, why the launcher's record is a separate one, and why the
    // saved fullscreen is written but not restored here -- is in
    // `cordial_window::window_state`, which is also where the handlers that keep
    // it current are wired.
    //
    // **This is the only thing in this module that decides the surface's initial
    // extent, and that is deliberate.** The engine learns the size through the
    // ordinary path: the compositor configures the toplevel, `apply_resize`
    // runs, and `config::set_screen` is called from inside it before the EGL
    // resize -- the same sequence a fullscreen toggle mid-session goes through.
    // A restored size that bypassed that would be the letterboxing bug this
    // module's own history is full of.
    cordial_window::window_state::remember(
        host.window(),
        crate::profile::active(),
        cordial_window::window_state::Which::Game,
    );

    host.present();
    host.wait_until_mapped(std::time::Duration::from_secs(5))?;
    if !host.wait_for_output(std::time::Duration::from_millis(500)) {
        tracing::warn!(target: "wayland", "the compositor has not put the window on an output; its scale is a guess");
    }

    let display =
        host.wl_display().ok_or_else(|| "GTK's display is not a Wayland display (GDK_BACKEND?)".to_string())?;
    let parent_surface = host.wl_surface().ok_or_else(|| "GTK's window has no wl_surface".to_string())?;
    let (cx, cy, cw, ch) = host.content_rect().ok_or_else(|| "GTK's window has no content allocation".to_string())?;

    Ok(Toplevel { host, display, parent_surface, content: (cx, cy, cw, ch) })
}

/// The registry proxy and what it advertised.
struct Registry<'a> {
    wl: &'a WlClient,
    proxy: *mut c_void,
    globals: &'static mut Globals,
}

impl<'a> Registry<'a> {
    fn enumerate(wl: &'a WlClient, display: *mut c_void) -> Result<Self, String> {
        // ---- registry: walk every global, remembering the ones this backend
        // needs, then roundtrip so the walk is known to be complete before
        // anything tries to bind from it.
        //
        // This runs on GDK's connection and its default queue, so the roundtrip
        // also dispatches whatever GTK had waiting. That is fine — it is the same
        // thread GTK's main loop runs on — but it is why nothing here may assume
        // it is the only code touching the connection.
        let proxy = unsafe {
            (wl.marshal_flags)(
                display,
                WL_DISPLAY_GET_REGISTRY,
                wl.registry_interface,
                1,
                0,
                std::ptr::null_mut::<c_void>(),
            )
        };
        if proxy.is_null() {
            return Err("wl_display_get_registry failed".into());
        }
        // Leaked on purpose, and this is not tidiness that got away.
        //
        // The registry proxy is never destroyed, so its listener stays registered
        // for the process's whole life, and `wl_registry.global` fires again
        // whenever the compositor adds one — a monitor hotplug, a seat appearing.
        // A `&mut` to a local here would have this stack frame under it,
        // long since returned and reused, and `registry_global` writes through
        // that pointer. That is the *exact* shape of §1a's bug 2, where a
        // stack-local `XdgSurfaceListener` stayed registered and the first
        // configure that arrived afterwards jumped through reused stack bytes; the
        // only difference is that this one writes rather than calls, so it would
        // corrupt something instead of crashing where it happened. Not observed to
        // fire — a global has to arrive that this file matches on — which is why
        // it is worth fixing now rather than after it does.
        let globals: &'static mut Globals = Box::leak(Box::new(Globals::default()));
        unsafe {
            (wl.add_listener)(
                proxy,
                &REGISTRY_LISTENER as *const RegistryListener as *const c_void,
                globals as *mut Globals as *mut c_void,
            );
            if (wl.roundtrip)(display) < 0 {
                return Err("wl_display_roundtrip failed while enumerating globals".into());
            }
        }

        Ok(Registry { wl, proxy, globals })
    }

    fn bind(
        &self,
        name: u32,
        want_version: u32,
        target_ver: u32,
        interface: &WlInterface,
        iface_name: &str,
    ) -> *mut c_void {
        let version = want_version.min(target_ver);
        let iface_c = CString::new(iface_name).unwrap();
        // SAFETY: every proxy bound here comes from a global
        // this same roundtrip just confirmed exists, at a version clamped to
        // what the compositor actually advertised. Binding a global GTK has also
        // bound is ordinary — a global may be bound any number of times, and the
        // resulting objects are independent.
        unsafe {
            (self.wl.marshal_flags)(
                self.proxy,
                WL_REGISTRY_BIND,
                interface as *const WlInterface,
                version,
                0,
                name,
                iface_c.as_ptr(),
                version,
                std::ptr::null_mut::<c_void>(),
            )
        }
    }
}

/// Bind the three globals nothing works without, and hear what the seat has.
fn bind_core(registry: &Registry, display: *mut c_void) -> Result<Core, String> {
    let wl = registry.wl;
    let Some((compositor_name, compositor_ver)) = registry.globals.compositor else {
        return Err("compositor advertises no wl_compositor".into());
    };
    let Some((subcompositor_name, subcompositor_ver)) = registry.globals.subcompositor else {
        // Every desktop compositor has one — it is core protocol, not an
        // extension — but saying so plainly beats a null-pointer failure three
        // calls later if one ever does not.
        return Err("compositor advertises no wl_subcompositor; the engine's surface cannot be embedded".into());
    };
    let Some((seat_name, seat_ver)) = registry.globals.seat else {
        return Err("compositor advertises no wl_seat".into());
    };

    let compositor =
        registry.bind(compositor_name, 1, compositor_ver, unsafe { &*wl.compositor_interface }, "wl_compositor");
    if compositor.is_null() {
        return Err("binding wl_compositor failed".into());
    }
    let subcompositor = registry.bind(
        subcompositor_name,
        1,
        subcompositor_ver,
        unsafe { &*wl.subcompositor_interface },
        "wl_subcompositor",
    );
    if subcompositor.is_null() {
        return Err("binding wl_subcompositor failed".into());
    }
    let seat = registry.bind(seat_name, 1, seat_ver, unsafe { &*wl.seat_interface }, "wl_seat");
    if seat.is_null() {
        return Err("binding wl_seat failed".into());
    }
    // **Ask the seat what it has before asking it for anything.**
    //
    // `wl_seat.get_pointer` on a seat with no pointer capability is a protocol
    // error -- `missing_capability` -- and the compositor answers it by
    // disconnecting the client, not by returning null. Every desktop
    // compositor's seat has both a pointer and a keyboard, so this went
    // unnoticed until Cordial was run under a compositor whose seat has
    // neither: wlroots' headless backend has no libinput behind it and
    // advertises zero capabilities. The client died on startup with
    //
    //     wl_seat#56: error 0: wl_seat.get_pointer called when no pointer
    //     capability has existed
    //     Gdk-Message: Error flushing display: Protocol error
    //
    // which is the whole reason headless runs were impossible. The roundtrip is
    // what makes the answer usable here rather than three frames later.
    unsafe {
        (wl.add_listener)(seat, &SEAT_LISTENER as *const SeatListener as *const c_void, std::ptr::null_mut());
        if (wl.roundtrip)(display) < 0 {
            return Err("wl_display_roundtrip failed while asking wl_seat for its capabilities".into());
        }
    }

    Ok(Core { compositor, subcompositor, seat, seat_name, seat_ver })
}

/// The engine's own surface, placed over the toplevel's content and committed.
fn create_canvas(registry: &Registry, core: &Core, toplevel: &Toplevel) -> Result<Canvas, String> {
    let wl = registry.wl;
    let &Core { compositor, subcompositor, .. } = core;
    let &Toplevel { ref host, parent_surface, content: (cx, cy, cw, ch), .. } = toplevel;

    // ---- the canvas: a plain `wl_surface` given the subsurface role against
    // GTK's toplevel. No `xdg_surface`, no configure handshake, no ack — a
    // subsurface has no size of its own to negotiate, it is whatever its
    // buffer is, wherever its parent says.
    let surface = unsafe {
        (wl.marshal_flags)(
            compositor,
            WL_COMPOSITOR_CREATE_SURFACE,
            wl.surface_interface,
            1,
            0,
            std::ptr::null_mut::<c_void>(),
        )
    };
    if surface.is_null() {
        return Err("wl_compositor.create_surface failed".into());
    }
    let touch_stand_in = attach_touch_stand_in(wl, host, surface);
    let subsurface = unsafe {
        (wl.marshal_flags)(
            subcompositor,
            WL_SUBCOMPOSITOR_GET_SUBSURFACE,
            wl.subsurface_interface,
            1,
            0,
            std::ptr::null_mut::<c_void>(),
            surface,
            parent_surface,
        )
    };
    if subsurface.is_null() {
        return Err("wl_subcompositor.get_subsurface failed".into());
    }
    let viewport = match registry.globals.viewporter {
        Some((name, ver)) if !no_canvas_clamp() => {
            let viewporter = registry.bind(name, 1, ver, &VIEWPORTER_INTERFACE, "wp_viewporter");
            if viewporter.is_null() {
                std::ptr::null_mut()
            } else {
                // SAFETY: `viewporter` and `surface` are live proxies and
                // `get_viewport` is "no".
                unsafe {
                    (wl.marshal_flags)(
                        viewporter,
                        VIEWPORTER_GET_VIEWPORT,
                        &VIEWPORT_INTERFACE,
                        1,
                        0,
                        std::ptr::null_mut::<c_void>(),
                        surface,
                    )
                }
            }
        }
        _ => std::ptr::null_mut(),
    };
    let scale = canvas_scale(host, viewport);
    let (pixel_width, pixel_height) = (to_pixels(cw, scale), to_pixels(ch, scale));
    if !viewport.is_null() {
        // Before the engine's first buffer, which would otherwise show at its
        // physical size until the first pump.
        // SAFETY: `viewport` is the live proxy just made and `set_destination`
        // is "ii".
        unsafe { (wl.marshal_flags)(viewport, VIEWPORT_SET_DESTINATION, std::ptr::null(), 1, 0, cw, ch) };
    }
    unsafe {
        // Desync is what makes the engine's own commits take effect when the
        // engine makes them. A subsurface is created *synchronised*, meaning
        // every commit waits for the parent's — and GTK commits only when it
        // repaints, which for a window nobody is touching is never. Leave this
        // out and the canvas shows one frame per accidental GTK redraw.
        (wl.marshal_flags)(subsurface, WL_SUBSURFACE_SET_DESYNC, std::ptr::null(), 1, 0);
        (wl.marshal_flags)(subsurface, WL_SUBSURFACE_SET_POSITION, std::ptr::null(), 1, 0, cx, cy);
        (wl.marshal_flags)(surface, WL_SURFACE_COMMIT, std::ptr::null(), 1, 0);
    }
    // `set_position` is latched on the *parent's* next commit, so the canvas
    // sits at (0,0) — under the header bar — until GTK draws again.
    host.queue_commit();
    host.pump();

    tracing::info!(
        target: "wayland",
        "canvas {cw}x{ch} at ({cx},{cy}) as a subsurface of the libadwaita window, \
         rendered at {pixel_width}x{pixel_height} (scale {scale})"
    );

    Ok(Canvas { surface, subsurface, viewport, touch_stand_in, scale, pixel_width, pixel_height })
}

/// The relative-pointer manager and the constraints manager, null where absent.
fn bind_pointer_capture(registry: &Registry) -> (*mut c_void, *mut c_void) {
    // ---- pointer capture. Both halves are optional and independent of each
    // other only in principle: a lock with no relative pointer is a pointer
    // that has stopped moving and reports nothing, which is worse than no lock
    // at all. So the constraints manager is only kept when the relative-pointer
    // manager is there too, and the pair is treated as one capability.
    //
    // The relative pointer itself belongs to one `wl_pointer` of GDK's, so it is
    // made by `bind_relative_pointer`, at the end of `open` or when GDK has one.
    let relative_pointer_manager =
        registry.globals.relative_pointer_manager.map_or(std::ptr::null_mut(), |(name, ver)| {
            registry.bind(name, 1, ver, &RELATIVE_POINTER_MANAGER_INTERFACE, "zwp_relative_pointer_manager_v1")
        });
    let pointer_constraints = match registry.globals.pointer_constraints {
        Some((name, ver)) if !relative_pointer_manager.is_null() => {
            registry.bind(name, 1, ver, &POINTER_CONSTRAINTS_INTERFACE, "zwp_pointer_constraints_v1")
        }
        _ => {
            tracing::warn!(
                target: "wayland",
                "this compositor advertises no \
                 zwp_pointer_constraints_v1/zwp_relative_pointer_manager_v1 pair; \
                 the pointer cannot be captured, so first person and camera drags \
                 will let the cursor leave the window"
            );
            std::ptr::null_mut()
        }
    };

    (relative_pointer_manager, pointer_constraints)
}

fn create_text_input(wl: &WlClient, seat: *mut c_void, manager: Option<*mut c_void>) -> Option<*mut c_void> {
    // ---- text-input-v3: created against the seat, listener wired once the
    // window exists (below), since its handlers use `current()`.
    manager.and_then(|mgr| {
        // The child's version is the manager's, read back rather than assumed:
        // this used to pass a literal 1 while the manager was bound at 2, which
        // made every version check on this side answer for a protocol the
        // compositor was not speaking.
        // SAFETY: `mgr`/`seat` are live proxies bound above.
        let version = unsafe { (wl.get_version)(mgr) };
        let ti = unsafe {
            (wl.marshal_flags)(
                mgr,
                TEXT_INPUT_MANAGER_GET_TEXT_INPUT,
                &TEXT_INPUT_INTERFACE,
                version,
                0,
                std::ptr::null_mut::<c_void>(),
                seat,
            )
        };
        (!ti.is_null()).then_some(ti)
    })
}

fn load_egl() -> Option<WlEgl> {
    match WlEgl::load() {
        Ok(e) => Some(e),
        Err(e) => {
            // Not fatal here — the caller only needs a window and Vulkan does
            // not go through `wl_egl_window` at all (see `vulkan.rs`). A
            // GLES-only host without `libwayland-egl.so.1` (unlikely, but not
            // impossible on a minimal install) still gets a working Vulkan
            // path this way.
            tracing::warn!(target: "wayland", "{e}; GLES window surfaces will not be available");
            None
        }
    }
}

fn bind_text_input_manager(registry: &Registry) -> Option<*mut c_void> {
    // The text-input manager is the whole point of choosing Wayland (see the
    // `wayland` module doc), but its absence should not make the window fail to open —
    // a compositor with no `zwp_text_input_v3` support still renders and
    // takes mouse/keyboard input correctly through everything else here, and
    // failing outright would make "no IME protocol" look like "no Wayland at
    // all". Text entry simply will not compose through an IME on such a
    // compositor, which is reported once, not hidden.
    let text_input_manager_global = registry.globals.text_input_manager;
    if text_input_manager_global.is_none() {
        tracing::info!(
            target: "wayland",
            "compositor advertises no zwp_text_input_manager_v3; \
             text entry will not have IME composition (see ADR-011)"
        );
    }

    // The version asked for comes from the table, not from a literal repeated
    // here. Those two numbers being allowed to disagree is the whole of the
    // freeze recorded in the `wayland` module doc: this call said 2, `TEXT_INPUT_EVENTS`
    // described 1, and the compositor sent event 8 to a six-slot listener.
    text_input_manager_global.and_then(|(name, ver)| {
        let want = TEXT_INPUT_MANAGER_INTERFACE.version as u32;
        let m = registry.bind(name, want, ver, &TEXT_INPUT_MANAGER_INTERFACE, "zwp_text_input_manager_v3");
        (!m.is_null()).then_some(m)
    })
}

/// Read what the seat said it has and make the objects `open` needs before the
/// window exists: the capabilities, the frame-watching seat and the touchscreen.
fn seat_devices(registry: &Registry, core: &Core) -> (u32, *mut c_void, *mut c_void) {
    let wl = registry.wl;
    let &Core { seat, seat_name, seat_ver, .. } = core;

    // ---- wl_seat: pointer + keyboard. Cordial takes input from the seat
    // directly rather than through GTK, because what the engine wants is
    // Android `MotionEvent`/`KeyEvent` shapes and GTK's controllers would only
    // be a second translation of the same evdev data. GDK has its own pointer
    // and keyboard on this seat; both clients see every event, and
    // `pointer_enter`, in `pointer`, is what keeps this one from acting on the ones
    // aimed at the header bar.
    //
    // Asked for at the end of `open`, by the same `bind_pointer` and
    // `bind_keyboard` that `seat_capabilities` calls for a device plugged in
    // later. A seat without them loses input and keeps rendering, which is a
    // great deal better than dying at startup.
    let caps = SEAT_CAPS.load(Ordering::SeqCst);
    if caps & WL_SEAT_CAPABILITY_POINTER == 0 {
        tracing::warn!(target: "wayland", "the seat advertises no pointer; running without one until it does");
    }
    if caps & WL_SEAT_CAPABILITY_KEYBOARD == 0 {
        tracing::warn!(target: "wayland", "the seat advertises no keyboard; running without one until it does");
    }
    // The frame-watching pointer, Hyprland only and only when the drag lock is
    // wanted there: a second seat object at version 5, because the first is
    // version 1 and a version 1 pointer is sent no frames. See [`DragHold`].
    // The seat is bound here whatever it has, because the registry is not kept.
    let watch_seat = if on_hyprland()
        && drag_lock_allowed(true, std::env::var("CORDIAL_DRAG_LOCK").ok().as_deref())
        && !no_drag_lock()
        && seat_ver >= 5
    {
        registry.bind(seat_name, 5, seat_ver, unsafe { &*wl.seat_interface }, "wl_seat")
    } else {
        std::ptr::null_mut()
    };
    // The touchscreen, on the same terms and for the same protocol reason:
    // `wl_seat.get_touch` on a seat with no touch capability is a
    // `missing_capability` error and the compositor answers it by disconnecting
    // the client. The capability check is not politeness.
    //
    // Bound here but *listened to* below, once the window is published,
    // because `bind_touch` -- which is what a hot-plugged screen goes through
    // -- needs the window to exist and this does not yet.
    let touch = if caps & WL_SEAT_CAPABILITY_TOUCH != 0 && !super::input::no_touch() {
        unsafe { (wl.marshal_flags)(seat, WL_SEAT_GET_TOUCH, wl.touch_interface, 1, 0, std::ptr::null_mut::<c_void>()) }
    } else {
        // Worth saying out loud in both directions. A machine with no
        // touchscreen is the ordinary case and this line is how a developer
        // reading a log knows the touch path was never exercised rather than
        // exercised and broken -- which is the ambiguity that made the keyboard
        // take days.
        if super::input::no_touch() {
            tracing::info!(target: "wayland", "CORDIAL_NO_TOUCH=1; not asking the seat for a touchscreen");
        } else {
            tracing::debug!(target: "wayland", "the seat advertises no touchscreen; running without one");
        }
        std::ptr::null_mut()
    };
    // What the engine will be told about this machine, decided here because
    // here is where the seat's answer exists and because `open()` runs before
    // `cordial_appbridge_init` builds the params. `report_touchscreen` owns
    // what the launcher's setting, `CORDIAL_INPUT_TOUCH` and `CORDIAL_NO_TOUCH`
    // do to the seat's answer; this only supplies the answer.
    let desk = WL_SEAT_CAPABILITY_POINTER | WL_SEAT_CAPABILITY_KEYBOARD;
    super::input::report_touchscreen(caps & WL_SEAT_CAPABILITY_TOUCH != 0, caps & desk == desk);

    (caps, watch_seat, touch)
}

pub fn open(width: u32, height: u32, title: &str) -> Result<&'static WaylandWindow, String> {
    if let Some(w) = WINDOW.get() {
        return Ok(w);
    }
    let wl = WlClient::load()?;
    let toplevel = open_toplevel(width, height, title)?;
    let (cx, cy, cw, ch) = toplevel.content;

    let registry = Registry::enumerate(&wl, toplevel.display)?;
    let core = bind_core(&registry, toplevel.display)?;

    let text_input_manager = bind_text_input_manager(&registry);
    let presentation_reported = registry.globals.presentation;

    let canvas = create_canvas(&registry, &core, &toplevel)?;

    let (caps, watch_seat, touch) = seat_devices(&registry, &core);

    let (relative_pointer_manager, pointer_constraints) = bind_pointer_capture(&registry);

    let text_input = create_text_input(&wl, core.seat, text_input_manager);

    let conn_fd = unsafe { (wl.get_fd)(toplevel.display) };

    let egl = load_egl();

    let host = WaylandWindow {
        wl,
        egl,
        display: toplevel.display,
        host: HostWindowCell(toplevel.host),
        _touch_stand_in: canvas.touch_stand_in,
        compositor: core.compositor,
        subcompositor: core.subcompositor,
        surface: canvas.surface,
        subsurface: canvas.subsurface,
        viewport: canvas.viewport,
        viewport_dest: Mutex::new((cw, ch)),
        parent_surface: toplevel.parent_surface,
        seat: core.seat,
        watch_seat,
        pointer: AtomicPtr::new(std::ptr::null_mut()),
        watch_pointer: AtomicPtr::new(std::ptr::null_mut()),
        keyboard: AtomicPtr::new(std::ptr::null_mut()),
        touch: AtomicPtr::new(touch),
        text_input: text_input.unwrap_or(std::ptr::null_mut()),
        pointer_constraints,
        relative_pointer_manager,
        relative_pointer: AtomicPtr::new(std::ptr::null_mut()),
        locked_pointer: Mutex::new(std::ptr::null_mut()),
        lock_requested_at: Mutex::new(None),
        lock_inactive_since: Mutex::new(None),
        conn_fd,
        buffers: Mutex::new(Geometry {
            width: canvas.pixel_width,
            height: canvas.pixel_height,
            format: super::window::WINDOW_FORMAT_RGBA_8888,
        }),
        scale: AtomicU32::new(canvas.scale.to_bits()),
        placed_at: Mutex::new((cx, cy)),
        egl_window: Mutex::new(std::ptr::null_mut()),
        xkb: Mutex::new(None),
        pointer_pos: AtomicU64::new(pack_pointer_position(0.0, 0.0)),
        pointer_buttons: AtomicI32::new(0),
        down_time_ms: AtomicI64::new(0),
        clock: std::time::Instant::now(),
        ime: Mutex::new(ImeState {
            preedit: None,
            pending: PendingImeGroup::default(),
            enabled: false,
            synced_generation: None,
            ime_producing: false,
        }),
        active_handle: AtomicI64::new(0),
        open_web_view_dialogs: AtomicI32::new(0),
        text_overlay_visible: AtomicBool::new(false),
        stacking_gate: Mutex::new(cordial_host_core::stacking_gate::Gate::new(
            cordial_host_core::stacking_gate::Mode::from_env(),
        )),
        presentation_reported,
        text_overlay_cache: Mutex::new(None),
        polled_textbox_info: Mutex::new(None),
        last_placement: Mutex::new(None),
        engine_lock_poll: Mutex::new(None),
        focused_seen: Mutex::new(None),
    };

    let host = WINDOW.get_or_init(|| host);

    wire_editor(host);
    attach_input(host, caps, touch);

    if !host.pointer_constraints.is_null() && !no_pointer_lock() && WaylandWindow::constrain_toplevel() {
        host.host.0.set_canvas_in_input_region(true);
    }

    Ok(host)
}

/// The editor widget's font and its two ways back to the engine.
fn wire_editor(host: &'static WaylandWindow) {
    // Roblox's own font for the editor, out of the APK the user supplied. Done
    // here rather than at window construction because it needs the asset
    // manager, which is configured by the time the engine asks for a window.
    // A `None` is not an error: the editor falls back to Pango's choice and
    // only looks slightly wrong, where refusing to draw it would make typing
    // invisible.
    host.host.0.set_editor_font_family(super::editor_font::install().map(str::to_owned));

    // **The other direction: what the user typed, back to the engine.**
    //
    // The editor widget owns the text now, so this is the only path by which a
    // keystroke reaches Roblox -- `dispatch_key` deliberately stops short of
    // the buffer while a box has focus, because GDK has already delivered the
    // same key to the widget through its own `wl_keyboard`.
    //
    // Installed here rather than where the window is built because it needs
    // `WINDOW`, and `WINDOW` is what `get_or_init` in `open` has just produced.
    // The closure captures nothing and reads the static, so it cannot outlive
    // what it points at.
    host.host.0.connect_editor_changed(|text, caret| {
        let Some(w) = WINDOW.get() else { return };
        // No focused box means no editor, and a change arriving anyway is the
        // widget being cleared on blur. Nothing to tell the engine about.
        let Some(which) = cordial_linker_sys::game_activity::focused_textbox() else { return };
        // The buffer becomes a mirror of the widget before anything reads it:
        // `send_current_text` takes its text from `text_buffer_snapshot`, so
        // this has to happen first or the engine is told the previous value.
        super::input::adopt_editor_text(text, caret);
        let handle = w.active_handle.load(Ordering::Relaxed);
        if handle != 0 {
            // AGDK's own text-input state, kept in step for the same reason
            // `dispatch_key` keeps it in step -- this is the path that used to
            // do it, and dropping it here would be a silent behaviour change
            // rather than a decision.
            let _ = cordial_linker_sys::game_activity::text_input(handle, text, caret, caret);
        }
        w.send_current_text(which);
        if handle != 0 {
            super::input::deliver_surface_redraw(handle);
        }
    });

    // **Enter on a single-line box, which is an editor action rather than text.**
    //
    // GTK's `activate` is Android's IME action listener: the final text goes
    // to the engine first, then the engine is told Enter was pressed on this
    // box. What follows -- focus released through `hideKeyboard`, the text
    // cleared or kept through `onLuaTextBoxChangedCallback` -- is the
    // engine's answer, and nothing here second-guesses it. A multi-line box
    // never reaches this: its Enter is a newline GTK inserts and
    // `connect_editor_changed` above syncs like any other edit.
    host.host.0.connect_editor_activate(|| {
        let Some(w) = WINDOW.get() else { return };
        let Some(which) = cordial_linker_sys::game_activity::focused_textbox() else { return };
        w.send_current_text(which);
        super::input::return_pressed(which);
    });
}

/// Ask the seat for its devices and listen to them.
fn attach_input(host: &'static WaylandWindow, caps: u32, touch: *mut c_void) {
    // Listeners that dereference `current()` can only be installed now.
    if caps & WL_SEAT_CAPABILITY_POINTER != 0 {
        host.bind_pointer();
    }
    if caps & WL_SEAT_CAPABILITY_KEYBOARD != 0 {
        host.bind_keyboard();
    }
    host.bind_relative_pointer();
    unsafe {
        if !touch.is_null() {
            (host.wl.add_listener)(
                touch,
                &TOUCH_LISTENER as *const TouchListener as *const c_void,
                std::ptr::null_mut(),
            );
            tracing::info!(target: "wayland", "the seat has a touchscreen; wl_touch bound");
        }
        if !host.text_input.is_null() {
            (host.wl.add_listener)(
                host.text_input,
                &TEXT_INPUT_LISTENER as *const TextInputListener as *const c_void,
                std::ptr::null_mut(),
            );
        }
        (host.wl.flush)(host.display);
    }
}
