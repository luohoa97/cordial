//! Creating the window: the registry, the seat's capabilities and `open`.

use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;

use super::libs::{WlClient, WlEgl};
use super::pointer::{canvas_scale, to_pixels};
use super::pointer_lock::{drag_lock_allowed, no_drag_lock, no_pointer_lock, on_hyprland};
use super::protocol::{
    no_canvas_clamp, RegistryListener, SeatListener, TextInputListener, TouchListener, WlInterface,
    IDLE_INHIBIT_MANAGER_INTERFACE, POINTER_CONSTRAINTS_INTERFACE, RELATIVE_POINTER_MANAGER_INTERFACE,
    TEXT_INPUT_INTERFACE, TEXT_INPUT_MANAGER_GET_TEXT_INPUT, TEXT_INPUT_MANAGER_INTERFACE, VIEWPORTER_GET_VIEWPORT,
    VIEWPORTER_INTERFACE, VIEWPORT_INTERFACE, VIEWPORT_SET_DESTINATION, WL_COMPOSITOR_CREATE_SURFACE,
    WL_DISPLAY_GET_REGISTRY, WL_REGISTRY_BIND, WL_SEAT_CAPABILITY_KEYBOARD, WL_SEAT_CAPABILITY_POINTER,
    WL_SEAT_CAPABILITY_TOUCH, WL_SEAT_GET_TOUCH, WL_SUBCOMPOSITOR_GET_SUBSURFACE, WL_SUBSURFACE_SET_DESYNC,
    WL_SUBSURFACE_SET_POSITION, WL_SURFACE_COMMIT,
};
use super::text_input::{ImeState, PendingImeGroup, TEXT_INPUT_LISTENER};
use super::touch::TOUCH_LISTENER;
use super::{current, Geometry, HostWindowCell, WaylandWindow, WINDOW};
use crate::android::input::pack_mouse_position;

/// What the seat said it has, filled in by [`seat_capabilities`] before any
/// device is asked for.
static SEAT_CAPS: AtomicU32 = AtomicU32::new(0);

/// `wl_seat.capabilities`, sent during `open`'s roundtrip and again whenever the
/// seat's devices change. **The later ones matter**: a keyboard or pointer can
/// arrive or come back late (a wireless keyboard), so a withdrawn one is dropped
/// here and asked for afresh, as wlroots retires the old object.
unsafe extern "C" fn seat_capabilities(_data: *mut c_void, seat: *mut c_void, caps: u32) {
    let previous = SEAT_CAPS.swap(caps, Ordering::SeqCst);
    if previous == caps {
        return;
    }
    // `None` for the first event, inside `open`'s roundtrip; `open` reads the
    // atomic right afterwards.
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
        // Deliberately not `input::report_touchscreen(true)`: the engine read
        // `isTouchDevice` at startup, and the join seed follows what it was told.
        // Revising only our side leaves Bee Swarm Simulator on "Loading..."
        // (`docs/analysis/movement-keys.md`).
    }
    // A withdrawn touch capability leaves the `wl_touch` object in place; whether
    // a compositor resumes delivering to it is **not tested**. Anything still
    // down is cancelled, or the engine holds that finger for good.
    else if previous & WL_SEAT_CAPABILITY_TOUCH != 0 {
        tracing::info!(target: "wayland", "the seat withdrew its touch capability");
        let (cw, ch, _) = w.geometry();
        super::input::touch_cancel(w.active_handle.load(Ordering::Relaxed), (cw, ch), w.now_ms());
    }
}

unsafe extern "C" fn seat_name(_data: *mut c_void, _seat: *mut c_void, _name: *const std::ffi::c_char) {}

impl WaylandWindow {
    /// Ask `seat` for one of its devices and listen to it. Only for an advertised
    /// capability: asking for another disconnects the client.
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

    /// Forget a device whose capability was withdrawn. If the compositor kept the
    /// old object alive every key would arrive twice (`INFERRED`; wlroots retires
    /// it). Version 1 has no `release`.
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

/// The unmapped `GdkSurface` [`attach_touch_stand_in`] makes. Main-thread-only
/// like `HostWindowCell`, unused after `open` and never dropped.
pub(super) struct TouchStandIn(#[allow(dead_code)] gtk4::gdk::Surface);
// SAFETY: see above -- created on the thread that called `open`, never used
// again, and not dropped before the process exits.
unsafe impl Send for TouchStandIn {}
// SAFETY: as `Send`.
unsafe impl Sync for TouchStandIn {}

// -------------------------------------------------------------- construction

/// Globals collected while walking `wl_registry`.
#[derive(Clone, Copy, Default)]
struct Globals {
    compositor: Option<(u32, u32)>,
    subcompositor: Option<(u32, u32)>,
    seat: Option<(u32, u32)>,
    text_input_manager: Option<(u32, u32)>,
    pointer_constraints: Option<(u32, u32)>,
    viewporter: Option<(u32, u32)>,
    relative_pointer_manager: Option<(u32, u32)>,
    idle_inhibit_manager: Option<(u32, u32)>,
    /// Only whether it exists, never bound (GDK binds it): can GDK's frame
    /// timings report a presentation at all? See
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
        "zwp_idle_inhibit_manager_v1" => globals.idle_inhibit_manager = Some((name, version)),
        "wp_viewporter" => globals.viewporter = Some((name, version)),
        "wp_presentation" => globals.presentation = true,
        _ => {}
    }
}

unsafe extern "C" fn registry_global_remove(_data: *mut c_void, _registry: *mut c_void, _name: u32) {
    // Not handled: one window, fixed for the life of the process.
    super::trace(format_args!("wayland: a global was removed; not handled"));
}

static REGISTRY_LISTENER: RegistryListener =
    RegistryListener { global: registry_global, global_remove: registry_global_remove };

/// Give the canvas `wl_surface` something GDK's touch handler can hold.
///
/// GDK's `touch_handle_down` uses `wl_surface_get_user_data` as a `GdkSurface`
/// without checking, so without this a touch on our plain surface segfaults the
/// client (#36, `INFERRED` mechanism from GTK 4.22; fault and cure measured).
/// `CORDIAL_NO_TOUCH=1` does not help, GDK binds `wl_touch` regardless. The
/// stand-in is never presented, so GTK drops the touch and our own `wl_touch`
/// still delivers it.
///
/// GDK then also takes pointer focus over the canvas and sends its own
/// `set_cursor` after ours, hence the `none` cursor on the stand-in (`INFERRED`
/// with a real cursor theme). Not the toplevel's `GdkSurface`, which would let a
/// touch click the header bar, nor an empty input region, which lets clicks
/// through to the window behind (see `set_engine_stacking`).
fn attach_touch_stand_in(
    wl: &WlClient,
    host: &cordial_window::host_window::HostWindow,
    canvas: *mut c_void,
) -> TouchStandIn {
    use gtk4::glib::prelude::ObjectType;
    use gtk4::prelude::{SurfaceExt, WidgetExt};
    let stand_in = gtk4::gdk::Surface::new_toplevel(&host.window().display());
    // Or GDK sets the default arrow after `hide_pointer` hid it.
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
    // ---- the window itself. GTK opens the connection, owns the toplevel and
    // draws the header bar; this module starts at the content area. GTK reads
    // GSK_RENDERER when the toplevel is realised, so settle it before
    // `HostWindow` exists.
    cordial_window::gtk_renderer::settle();
    cordial_window::host_window::init_wayland()?;
    let host = cordial_window::host_window::HostWindow::with_canvas(title, width as i32, height as i32);

    // Last session's size and maximised state, applied before presenting
    // (`cordial_window::window_state`). The engine must learn the size through
    // `apply_resize` like any resize, or it letterboxes.
    cordial_window::window_state::remember(
        host.window(),
        crate::profile::active(),
        cordial_window::window_state::Which::Game,
    );

    host.present();
    if let Err(e) = wait_for_surface(&host) {
        if host.closed() {
            super::WINDOW_CLOSED.store(true, Ordering::Release);
        }
        return Err(e);
    }

    let display =
        host.wl_display().ok_or_else(|| "GTK's display is not a Wayland display (GDK_BACKEND?)".to_string())?;
    let parent_surface = host.wl_surface().ok_or_else(|| "GTK's window has no wl_surface".to_string())?;
    let (cx, cy, cw, ch) = host.content_rect().ok_or_else(|| "GTK's window has no content allocation".to_string())?;

    Ok(Toplevel { host, display, parent_surface, content: (cx, cy, cw, ch) })
}

/// Wait for the toplevel's `wl_surface`, and for the output it is on.
fn wait_for_surface(host: &cordial_window::host_window::HostWindow) -> Result<(), String> {
    use std::time::Duration;
    host.wait_until_mapped(Duration::from_secs(5))?;
    if !host.wait_for_output(Duration::from_millis(500)) {
        tracing::warn!(target: "wayland", "the compositor has not put the window on an output; its scale is a guess");
    }
    // GTK ran while the output was waited for, and the surface can be gone after it
    // (#767). `INFERRED` that only a close does that.
    if host.wl_surface().is_none() {
        tracing::warn!(target: "wayland", "the window lost its wl_surface while it opened ({})", host.state());
        host.wait_until_mapped(Duration::from_secs(2))?;
    }
    Ok(())
}

/// The registry proxy and what it advertised.
struct Registry<'a> {
    wl: &'a WlClient,
    proxy: *mut c_void,
    globals: Globals,
}

impl<'a> Registry<'a> {
    fn enumerate(wl: &'a WlClient, display: *mut c_void) -> Result<Self, String> {
        // ---- registry: walk the globals and roundtrip so the walk is complete.
        //
        // This is GDK's connection and default queue, so the roundtrip also
        // dispatches GTK's pending events.
        // SAFETY: `display` is GDK's live `wl_display`, and `get_registry` takes only a
        // new id.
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
        // Leaked on purpose: the registry is never destroyed, so
        // `registry_global` can fire for the life of the process (a hotplug) and
        // write through this pointer. `Registry` gets a copy, so that nothing
        // holds a reference to it meanwhile.
        let globals = Box::into_raw(Box::new(Globals::default()));
        // SAFETY: `proxy` is the registry just made, and the listener and `globals` live
        // for ever. Only `registry_global` writes to it, on this thread, and not
        // during the read.
        let globals = unsafe {
            (wl.add_listener)(
                proxy,
                &REGISTRY_LISTENER as *const RegistryListener as *const c_void,
                globals as *mut c_void,
            );
            if (wl.roundtrip)(display) < 0 {
                return Err("wl_display_roundtrip failed while enumerating globals".into());
            }
            *globals
        };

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
        // the registry roundtrip confirmed exists, at a version clamped to
        // what the compositor advertised. Binding a global GTK also bound gives
        // independent objects.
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
        // SAFETY: a static table in libwayland-client, which is never closed.
        registry.bind(compositor_name, 1, compositor_ver, unsafe { &*wl.compositor_interface }, "wl_compositor");
    if compositor.is_null() {
        return Err("binding wl_compositor failed".into());
    }
    let subcompositor = registry.bind(
        subcompositor_name,
        1,
        subcompositor_ver,
        // SAFETY: as above.
        unsafe { &*wl.subcompositor_interface },
        "wl_subcompositor",
    );
    if subcompositor.is_null() {
        return Err("binding wl_subcompositor failed".into());
    }
    // SAFETY: as above.
    let seat = registry.bind(seat_name, 1, seat_ver, unsafe { &*wl.seat_interface }, "wl_seat");
    if seat.is_null() {
        return Err("binding wl_seat failed".into());
    }
    // **Ask the seat what it has before asking for anything.** `get_pointer` on a
    // seat without one is a protocol error that disconnects the client, and a
    // headless wlroots seat has no capabilities at all.
    // SAFETY: `seat` is the live proxy just bound, and the listener is static with one
    // function per event `wl_seat` has.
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

    // ---- the canvas: a `wl_surface` made a subsurface of GTK's toplevel, so no
    // configure or ack.
    // SAFETY: `compositor` is a live proxy, and `create_surface` takes only a new id.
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
    super::outputs::listen(wl, surface);
    let touch_stand_in = attach_touch_stand_in(wl, host, surface);
    // SAFETY: three live proxies, passed as `get_subsurface` declares them.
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
    // SAFETY: both proxies are live. `set_desync` and `commit` take nothing, and
    // `set_position` is "ii".
    unsafe {
        // A subsurface starts synchronised, so without desync its frames show
        // only when GTK happens to repaint.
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

/// `zwp_idle_inhibit_manager_v1`, or null where the compositor has none.
fn bind_idle_inhibit_manager(registry: &Registry) -> *mut c_void {
    let manager = registry.globals.idle_inhibit_manager.map_or(std::ptr::null_mut(), |(name, ver)| {
        registry.bind(name, 1, ver, &IDLE_INHIBIT_MANAGER_INTERFACE, "zwp_idle_inhibit_manager_v1")
    });
    if manager.is_null() {
        tracing::warn!(
            target: "wayland",
            "the compositor has no zwp_idle_inhibit_manager_v1, so the screen may dim or lock during a game"
        );
    }
    manager
}

/// The relative-pointer manager and the constraints manager, null where absent.
fn bind_pointer_capture(registry: &Registry) -> (*mut c_void, *mut c_void) {
    // ---- pointer capture. A lock with no relative pointer is a pointer that
    // reports nothing, so the constraints manager is kept only if the
    // relative-pointer manager is there too. The relative pointer itself belongs
    // to one of GDK's `wl_pointer`s (`bind_relative_pointer`).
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
        // The child's version is the manager's, read back and not assumed.
        // SAFETY: `mgr`/`seat` are live proxies bound above.
        let version = unsafe { (wl.get_version)(mgr) };
        // SAFETY: live proxies, and `get_text_input` is "no".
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
            // Not fatal: Vulkan does not use `wl_egl_window`.
            tracing::warn!(target: "wayland", "{e}; GLES window surfaces will not be available");
            None
        }
    }
}

fn bind_text_input_manager(registry: &Registry) -> Option<*mut c_void> {
    // Without `zwp_text_input_v3` the window still works, only IME composition
    // is missing; say so once instead of failing to open.
    let text_input_manager_global = registry.globals.text_input_manager;
    if text_input_manager_global.is_none() {
        tracing::info!(
            target: "wayland",
            "compositor advertises no zwp_text_input_manager_v3; \
             text entry will not have IME composition (see ADR-011)"
        );
    }

    // The version comes from the interface table, never a literal: asking for
    // more events than the table declares freezes the whole display.
    text_input_manager_global.and_then(|(name, ver)| {
        let want = TEXT_INPUT_MANAGER_INTERFACE.version as u32;
        let m = registry.bind(name, want, ver, &TEXT_INPUT_MANAGER_INTERFACE, "zwp_text_input_manager_v3");
        (!m.is_null()).then_some(m)
    })
}

/// Read what the seat said it has and make the objects `open` needs before the
/// window exists: the capabilities, the frame-watching seat and the touchscreen.
fn seat_devices(registry: &Registry, core: &Core) -> (u32, *mut c_void, *mut c_void, *mut c_void) {
    let wl = registry.wl;
    let &Core { seat, seat_name, seat_ver, .. } = core;

    // ---- wl_seat: pointer and keyboard, taken from the seat because the engine
    // wants Android event shapes. GDK has its own on the same seat, so
    // `pointer_enter` keeps this one from acting on header bar events.
    //
    // Bound at the end of `open` by the same `bind_pointer`/`bind_keyboard` as a
    // late device. A seat without them loses input and keeps rendering.
    let caps = SEAT_CAPS.load(Ordering::SeqCst);
    if caps & WL_SEAT_CAPABILITY_POINTER == 0 {
        tracing::warn!(target: "wayland", "the seat advertises no pointer; running without one until it does");
    }
    if caps & WL_SEAT_CAPABILITY_KEYBOARD == 0 {
        tracing::warn!(target: "wayland", "the seat advertises no keyboard; running without one until it does");
    }
    // Hyprland only, when the drag lock is wanted: a second pointer at version 5,
    // because the first is version 1 and is sent no frames (see [`DragHold`]).
    // Seat bound now because the registry is not kept.
    let watch_seat = if on_hyprland()
        && drag_lock_allowed(true, std::env::var("CORDIAL_DRAG_LOCK").ok().as_deref())
        && !no_drag_lock()
        && seat_ver >= 5
    {
        // SAFETY: a static table in libwayland-client, which is never closed.
        registry.bind(seat_name, 5, seat_ver, unsafe { &*wl.seat_interface }, "wl_seat")
    } else {
        std::ptr::null_mut()
    };
    // For `axis_value120`. The host's libwayland must know the event too, or it
    // cannot decode it.
    // SAFETY: `seat_interface` is the host library's static interface table.
    let wheel_seat = if seat_ver >= 8 && unsafe { (*wl.seat_interface).version } >= 8 {
        // SAFETY: as above.
        registry.bind(seat_name, 8, seat_ver, unsafe { &*wl.seat_interface }, "wl_seat")
    } else {
        std::ptr::null_mut()
    };
    // The touchscreen, checked against the capability for the same reason. Bound
    // here but listened to below, since `bind_touch` needs the published window.
    let touch = if caps & WL_SEAT_CAPABILITY_TOUCH != 0 && !super::input::no_touch() {
        // SAFETY: `seat` is a live proxy with the touch capability, and `get_touch` takes
        // only a new id.
        unsafe { (wl.marshal_flags)(seat, WL_SEAT_GET_TOUCH, wl.touch_interface, 1, 0, std::ptr::null_mut::<c_void>()) }
    } else {
        // Logged either way, to tell "never exercised" from "broken".
        if super::input::no_touch() {
            tracing::info!(target: "wayland", "CORDIAL_NO_TOUCH=1; not asking the seat for a touchscreen");
        } else {
            tracing::debug!(target: "wayland", "the seat advertises no touchscreen; running without one");
        }
        std::ptr::null_mut()
    };
    // Here because the seat's answer exists and `open()` runs before
    // `cordial_appbridge_init` builds the params.
    let desk = WL_SEAT_CAPABILITY_POINTER | WL_SEAT_CAPABILITY_KEYBOARD;
    super::input::report_touchscreen(caps & WL_SEAT_CAPABILITY_TOUCH != 0, caps & desk == desk);

    (caps, watch_seat, wheel_seat, touch)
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

    let (caps, watch_seat, wheel_seat, touch) = seat_devices(&registry, &core);

    let (relative_pointer_manager, pointer_constraints) = bind_pointer_capture(&registry);

    let text_input = create_text_input(&wl, core.seat, text_input_manager);
    let idle_inhibit_manager = bind_idle_inhibit_manager(&registry);

    // SAFETY: GDK's live `wl_display`; this only reads its descriptor.
    let conn_fd = unsafe { (wl.get_fd)(toplevel.display) };

    let egl = load_egl();

    let host = WaylandWindow {
        wl,
        egl,
        display: toplevel.display,
        host: HostWindowCell(toplevel.host),
        _touch_stand_in: canvas.touch_stand_in,
        compositor: core.compositor,
        surface: canvas.surface,
        subsurface: canvas.subsurface,
        viewport: canvas.viewport,
        viewport_dest: Mutex::new((cw, ch)),
        parent_surface: toplevel.parent_surface,
        seat: core.seat,
        watch_seat,
        wheel_seat,
        pointer: AtomicPtr::new(std::ptr::null_mut()),
        watch_pointer: AtomicPtr::new(std::ptr::null_mut()),
        wheel_pointer: AtomicPtr::new(std::ptr::null_mut()),
        keyboard: AtomicPtr::new(std::ptr::null_mut()),
        touch: AtomicPtr::new(touch),
        text_input: text_input.unwrap_or(std::ptr::null_mut()),
        pointer_constraints,
        relative_pointer_manager,
        relative_pointer: AtomicPtr::new(std::ptr::null_mut()),
        idle_inhibit_manager,
        idle_inhibitor: AtomicPtr::new(std::ptr::null_mut()),
        locked_pointer: Mutex::new(std::ptr::null_mut()),
        lock_requested_at: Mutex::new(None),
        lock_inactive_since: Mutex::new(None),
        conn_fd,
        buffers: Mutex::new(Geometry {
            width: canvas.pixel_width,
            height: canvas.pixel_height,
            format: super::x11::WINDOW_FORMAT_RGBA_8888,
        }),
        scale: AtomicU32::new(canvas.scale.to_bits()),
        placed_at: Mutex::new((cx, cy)),
        egl_window: Mutex::new(std::ptr::null_mut()),
        xkb: Mutex::new(None),
        pointer_pos: AtomicU64::new(pack_mouse_position(0.0, 0.0)),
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
    // Roblox's font for the editor, from the user's APK; needs the asset manager,
    // configured by now. `None` falls back to Pango's choice.
    host.host.0.set_editor_font_family(super::editor_font::install().map(str::to_owned));

    // **What the user typed, back to the engine.** The only path, since
    // `dispatch_key` leaves the buffer alone while a box has focus. Installed
    // here because it needs `WINDOW`.
    host.host.0.connect_editor_changed(|text, caret| {
        let Some(w) = WINDOW.get() else { return };
        // No focused box means no editor, and a change arriving anyway is the
        // widget being cleared on blur. Nothing to tell the engine about.
        let Some(which) = cordial_native::game_activity::focused_textbox() else { return };
        // The buffer becomes a mirror of the widget before anything reads it:
        // `send_current_text` takes its text from `text_buffer_snapshot`, so
        // this has to happen first or the engine is told the previous value.
        super::input::adopt_editor_text(text, caret);
        let handle = w.active_handle.load(Ordering::Relaxed);
        if handle != 0 {
            // AGDK's text-input state, kept in step as `dispatch_key` does.
            let _ = cordial_native::game_activity::text_input(handle, text, caret, caret);
        }
        w.send_current_text(which);
        if handle != 0 {
            super::input::deliver_surface_redraw(handle);
        }
    });

    // **Enter on a single-line box.** GTK's `activate` is Android's IME action:
    // final text first, then Enter. The engine decides what follows. A
    // multi-line box never gets here, its Enter being a newline.
    host.host.0.connect_editor_activate(|| {
        let Some(w) = WINDOW.get() else { return };
        let Some(which) = cordial_native::game_activity::focused_textbox() else { return };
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
    // SAFETY: `touch` and `text_input` are null or live proxies with no listener yet, and
    // each listener is static with one function per event of its interface.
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
