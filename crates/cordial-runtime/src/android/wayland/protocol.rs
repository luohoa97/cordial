//! The hand-written wire tables, the opcodes and the listener structs.

use std::ffi::{c_char, c_int, c_void};

// ------------------------------------------------------------- wire layout
//
// `struct wl_interface`, from `wayland-util.h`. Only the type is needed now,
// as the parameter `wl_proxy_marshal_flags` takes and the type of the tables
// `dlsym` hands back; nothing here declares one. Its layout is part of
// libwayland-client's stable ABI — every language binding for Wayland depends
// on it not changing.

#[repr(C)]
pub(super) struct WlInterface {
    pub(super) name: *const c_char,
    pub(super) version: c_int,
    method_count: c_int,
    methods: *const WlMessage,
    event_count: c_int,
    events: *const WlMessage,
}
// SAFETY: as `WlMessage` below.
unsafe impl Sync for WlInterface {}

// ------------------------------------------------- hand-written wire layout
//
// `struct wl_message`/the null `types` array, from `wayland-util.h`. Needed
// only by the two `zwp_text_input` tables below — every other interface this
// module uses comes out of `libwayland-client.so` itself. `wl_proxy_marshal_
// flags` gets a *new* object's interface from the explicit `interface`
// parameter at the call site rather than from `types[]`, which is read only
// for `WAYLAND_DEBUG` printing and for auto-creating a proxy for an incoming
// `new_id` event argument — `zwp_text_input_v3` has no such event, so the
// null fill costs a `(nil)` in debug output and nothing else.

#[repr(C)]
struct WlMessage {
    name: *const c_char,
    signature: *const c_char,
    types: *const *const WlInterface,
}
// SAFETY: every field is a pointer either to a `'static` C string literal or
// to another `'static` table defined in this file; nothing here is mutated
// after the enclosing `static` is initialised.
unsafe impl Sync for WlMessage {}

#[repr(C)]
struct NullTypes([*const WlInterface; 8]);
// SAFETY: all-null, never mutated.
unsafe impl Sync for NullTypes {}
static NO_TYPES: NullTypes = NullTypes([std::ptr::null(); 8]);

// ------------------------------------------------- zwp_text_input_manager_v3

static TEXT_INPUT_MANAGER_METHODS: [WlMessage; 2] = [
    WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"get_text_input".as_ptr(), signature: c"no".as_ptr(), types: NO_TYPES.0.as_ptr() },
];
pub(super) static TEXT_INPUT_MANAGER_INTERFACE: WlInterface = WlInterface {
    name: c"zwp_text_input_manager_v3".as_ptr(),
    // Version 2. The manager's own request set is unchanged from 1 — the bump
    // is on `zwp_text_input_v3` — but binding higher is *not* free, and this
    // number is the one that decides what the compositor may send on the child
    // object: a `zwp_text_input_v3` created by a v2 manager is a v2 object
    // however small a version this module passes to `wl_proxy_marshal_flags`.
    // `TEXT_INPUT_EVENTS` below therefore has to be complete for this number,
    // and `bind` reads it from here rather than repeating the literal, so the
    // table and the request cannot drift. `bind` still clamps to what the
    // compositor advertised, so a v1-only compositor works unchanged.
    version: 2,
    method_count: 2,
    methods: TEXT_INPUT_MANAGER_METHODS.as_ptr(),
    event_count: 0,
    events: std::ptr::null(),
};

pub(super) const TEXT_INPUT_MANAGER_GET_TEXT_INPUT: u32 = 1;

// ------------------------------------------------------------ zwp_text_input_v3

static TEXT_INPUT_METHODS: [WlMessage; 11] = [
    WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"enable".as_ptr(), signature: c"".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"disable".as_ptr(), signature: c"".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"set_surrounding_text".as_ptr(), signature: c"sii".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"set_text_change_cause".as_ptr(), signature: c"u".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"set_content_type".as_ptr(), signature: c"uu".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"set_cursor_rectangle".as_ptr(), signature: c"iiii".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"commit".as_ptr(), signature: c"".as_ptr(), types: NO_TYPES.0.as_ptr() },
    // Version 2's three additions. None of them is sent by this module, and
    // `set_available_actions` in particular must not be sent casually — an
    // array containing `none`, or the same action twice, is the interface's own
    // `invalid_action` protocol error and would kill the connection. They are
    // declared so that `method_count` matches the version bound, in the same
    // spirit as the event table below: a table that describes a different
    // protocol version from the one on the wire is the bug this whole section
    // is about.
    WlMessage { name: c"set_available_actions".as_ptr(), signature: c"2a".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"show_input_panel".as_ptr(), signature: c"2".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"hide_input_panel".as_ptr(), signature: c"2".as_ptr(), types: NO_TYPES.0.as_ptr() },
];
static TEXT_INPUT_EVENTS: [WlMessage; 9] = [
    WlMessage { name: c"enter".as_ptr(), signature: c"o".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"leave".as_ptr(), signature: c"o".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"preedit_string".as_ptr(), signature: c"?sii".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"commit_string".as_ptr(), signature: c"?s".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"delete_surrounding_text".as_ptr(), signature: c"uu".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"done".as_ptr(), signature: c"u".as_ptr(), types: NO_TYPES.0.as_ptr() },
    // Version 2, and where the recorded `has no event 8` came from. The
    // leading `2` in each
    // signature is the `since` version, exactly as `wayland-scanner` emits it
    // (`wl_seat`'s own `name` event reads `2s` in the host library); the
    // demarshaller skips it, so it is documentation that cannot go stale.
    WlMessage { name: c"action".as_ptr(), signature: c"2uu".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"language".as_ptr(), signature: c"2s".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"preedit_hint".as_ptr(), signature: c"2uuu".as_ptr(), types: NO_TYPES.0.as_ptr() },
];
pub(super) static TEXT_INPUT_INTERFACE: WlInterface = WlInterface {
    name: c"zwp_text_input_v3".as_ptr(),
    // Must equal the manager's, because that is what the compositor gives this
    // object — see the `wayland` module doc.
    version: 2,
    method_count: 11,
    methods: TEXT_INPUT_METHODS.as_ptr(),
    event_count: 9,
    events: TEXT_INPUT_EVENTS.as_ptr(),
};

pub(super) const TEXT_INPUT_ENABLE: u32 = 1;
pub(super) const TEXT_INPUT_DISABLE: u32 = 2;
pub(super) const TEXT_INPUT_SET_SURROUNDING_TEXT: u32 = 3;
pub(super) const TEXT_INPUT_SET_CONTENT_TYPE: u32 = 5;
pub(super) const TEXT_INPUT_SET_CURSOR_RECTANGLE: u32 = 6;
pub(super) const TEXT_INPUT_COMMIT: u32 = 7;

// ------------------------------------------- zwp_pointer_constraints_v1
//
// The locked pointer, which is what a first-person camera and a
// right-button camera drag both are on a desktop: the cursor stops moving,
// stops being able to leave the window, and the client is fed relative motion
// instead. Confinement — the other half of this protocol — keeps the cursor
// visible inside a region and is not what either wants, so `confine_pointer`
// is declared for the method count and never sent.
//
// Every signature here is `wayland-scanner private-code`'s own output over
// `pointer-constraints-unstable-v1.xml`, not a transcription of the XML. See
// the `wayland` module doc for why this module grew two hand-written protocols after
// telling the reader not to.

static POINTER_CONSTRAINTS_METHODS: [WlMessage; 3] = [
    WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"lock_pointer".as_ptr(), signature: c"noo?ou".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"confine_pointer".as_ptr(), signature: c"noo?ou".as_ptr(), types: NO_TYPES.0.as_ptr() },
];
pub(super) static POINTER_CONSTRAINTS_INTERFACE: WlInterface = WlInterface {
    name: c"zwp_pointer_constraints_v1".as_ptr(),
    version: 1,
    method_count: 3,
    methods: POINTER_CONSTRAINTS_METHODS.as_ptr(),
    event_count: 0,
    events: std::ptr::null(),
};

pub(super) const POINTER_CONSTRAINTS_LOCK_POINTER: u32 = 1;

// ---------------------------------------------- zwp_locked_pointer_v1

static LOCKED_POINTER_METHODS: [WlMessage; 3] = [
    WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"set_cursor_position_hint".as_ptr(), signature: c"ff".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"set_region".as_ptr(), signature: c"?o".as_ptr(), types: NO_TYPES.0.as_ptr() },
];
static LOCKED_POINTER_EVENTS: [WlMessage; 2] = [
    WlMessage { name: c"locked".as_ptr(), signature: c"".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"unlocked".as_ptr(), signature: c"".as_ptr(), types: NO_TYPES.0.as_ptr() },
];
pub(super) static LOCKED_POINTER_INTERFACE: WlInterface = WlInterface {
    name: c"zwp_locked_pointer_v1".as_ptr(),
    version: 1,
    method_count: 3,
    methods: LOCKED_POINTER_METHODS.as_ptr(),
    event_count: 2,
    events: LOCKED_POINTER_EVENTS.as_ptr(),
};

pub(super) const LOCKED_POINTER_DESTROY: u32 = 0;
pub(super) const LOCKED_POINTER_SET_CURSOR_POSITION_HINT: u32 = 1;

/// `zwp_pointer_constraints_v1.lifetime.persistent`. The alternative,
/// `oneshot` (1), makes the compositor destroy the constraint the first time it
/// deactivates — and it deactivates on every alt-tab. Persistent means the lock
/// comes back when the window is focused again, which is what a first-person
/// camera wants; the escape path is Cordial destroying the object, not the
/// compositor happening to.
pub(super) const POINTER_CONSTRAINT_LIFETIME_PERSISTENT: u32 = 2;

/// `WL_MARSHAL_FLAG_DESTROY`. `wl_proxy_marshal_flags`'s `flags` argument, which
/// every other call in this module passes 0 for. A request declared
/// `type="destructor"` in the XML has to be sent with this or the proxy leaks:
/// the request reaches the compositor either way, and the client-side object is
/// what is left dangling.
pub(super) const WL_MARSHAL_FLAG_DESTROY: u32 = 1;

// ------------------------------------------ zwp_relative_pointer_manager_v1
//
// A locked pointer stops producing `wl_pointer.motion` entirely — that is the
// point of it — so without this the lock would silence the camera rather than
// free it. `relative_motion` is the replacement, and it is the only place
// pointer movement comes from while the lock is active.

static RELATIVE_POINTER_MANAGER_METHODS: [WlMessage; 2] = [
    WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"get_relative_pointer".as_ptr(), signature: c"no".as_ptr(), types: NO_TYPES.0.as_ptr() },
];
pub(super) static RELATIVE_POINTER_MANAGER_INTERFACE: WlInterface = WlInterface {
    name: c"zwp_relative_pointer_manager_v1".as_ptr(),
    version: 1,
    method_count: 2,
    methods: RELATIVE_POINTER_MANAGER_METHODS.as_ptr(),
    event_count: 0,
    events: std::ptr::null(),
};

pub(super) const RELATIVE_POINTER_MANAGER_GET_RELATIVE_POINTER: u32 = 1;

pub(super) const RELATIVE_POINTER_DESTROY: u32 = 0;

static RELATIVE_POINTER_METHODS: [WlMessage; 1] =
    [WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: NO_TYPES.0.as_ptr() }];
static RELATIVE_POINTER_EVENTS: [WlMessage; 1] =
    [WlMessage { name: c"relative_motion".as_ptr(), signature: c"uuffff".as_ptr(), types: NO_TYPES.0.as_ptr() }];
pub(super) static RELATIVE_POINTER_INTERFACE: WlInterface = WlInterface {
    name: c"zwp_relative_pointer_v1".as_ptr(),
    version: 1,
    method_count: 1,
    methods: RELATIVE_POINTER_METHODS.as_ptr(),
    event_count: 1,
    events: RELATIVE_POINTER_EVENTS.as_ptr(),
};

// ------------------------------------------------ wp_viewporter / wp_viewport
//
// To give the engine's surface a destination size in logical units, whatever
// size its buffer is. Two things need that: the buffer is physical pixels, and
// after a resize it is briefly still the old size. Both interfaces are version
// 1; signatures follow viewporter.xml.
//
// Not `wl_surface.set_buffer_scale`, which only takes integers and makes a
// buffer that is not a multiple of the scale a protocol error -- one the engine
// would commit in the frames before it catches up with a scale change.

static VIEWPORTER_METHODS: [WlMessage; 2] = [
    WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"get_viewport".as_ptr(), signature: c"no".as_ptr(), types: NO_TYPES.0.as_ptr() },
];
pub(super) static VIEWPORTER_INTERFACE: WlInterface = WlInterface {
    name: c"wp_viewporter".as_ptr(),
    version: 1,
    method_count: 2,
    methods: VIEWPORTER_METHODS.as_ptr(),
    event_count: 0,
    events: std::ptr::null(),
};
static VIEWPORT_METHODS: [WlMessage; 3] = [
    WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"set_source".as_ptr(), signature: c"ffff".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"set_destination".as_ptr(), signature: c"ii".as_ptr(), types: NO_TYPES.0.as_ptr() },
];
pub(super) static VIEWPORT_INTERFACE: WlInterface = WlInterface {
    name: c"wp_viewport".as_ptr(),
    version: 1,
    method_count: 3,
    methods: VIEWPORT_METHODS.as_ptr(),
    event_count: 0,
    events: std::ptr::null(),
};
pub(super) const VIEWPORTER_GET_VIEWPORT: u32 = 1;
pub(super) const VIEWPORT_SET_DESTINATION: u32 = 2;

/// Off switch for the destination-size clamp, for a Mesa that makes its own
/// `wp_viewport` on the surface (a second one is a protocol error). It also
/// puts rendering back at the logical size, which is all a surface without a
/// viewport can show.
pub(super) fn no_canvas_clamp() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("CORDIAL_NO_CANVAS_CLAMP").is_some())
}

// ----------------------------------------------------- subsurface opcodes
//
// `wl_subcompositor`/`wl_subsurface` are core protocol, so their
// `wl_interface` tables come out of `libwayland-client.so` itself like every
// other interface this module touches — see `WlClient::load`. Only the opcode
// numbers, fixed by `wayland.xml`, need naming.
pub(super) const WL_SUBCOMPOSITOR_GET_SUBSURFACE: u32 = 1;
pub(super) const WL_SUBSURFACE_SET_POSITION: u32 = 1;
// `place_above`/`place_below` take the sibling to reorder against as their
// one argument -- see `WaylandWindow::set_engine_stacking` for why the
// argument passed is always `parent_surface` rather than another sibling:
// this window has exactly one subsurface, so the parent is the only other
// member of the stack there is to reorder against.
pub(super) const WL_SUBSURFACE_PLACE_ABOVE: u32 = 2;
pub(super) const WL_SUBSURFACE_PLACE_BELOW: u32 = 3;
pub(super) const WL_SUBSURFACE_SET_DESYNC: u32 = 5;

// wl_compositor/wl_display/wl_registry/wl_seat/wl_pointer/wl_surface opcodes.
// Their `wl_interface` tables come from the library itself (dlsym'd in `libs`),
// so only the opcode numbers — fixed by `wayland.xml`, the core protocol —
// need naming here.
pub(super) const WL_DISPLAY_GET_REGISTRY: u32 = 1;
pub(super) const WL_REGISTRY_BIND: u32 = 0;
pub(super) const WL_COMPOSITOR_CREATE_SURFACE: u32 = 0;
/// `wl_compositor.create_region`, for the opaque region `set_engine_stacking`
/// builds by hand -- see the comment there.
pub(super) const WL_COMPOSITOR_CREATE_REGION: u32 = 1;
pub(super) const WL_POINTER_SET_CURSOR: u32 = 0;
pub(super) const WL_SURFACE_COMMIT: u32 = 6;
/// `wl_surface.set_opaque_region`. Sent by Cordial directly, not through GDK --
/// see `set_engine_stacking`.
pub(super) const WL_SURFACE_SET_OPAQUE_REGION: u32 = 4;
/// `wl_region.destroy`/`wl_region.add`. No `subtract` -- the rectangles
/// `HostWindow::opaque_region_rects` hands back are already the finished,
/// non-overlapping shape, so only `add` is ever needed to reproduce it.
pub(super) const WL_REGION_DESTROY: u32 = 0;
pub(super) const WL_REGION_ADD: u32 = 1;
pub(super) const WL_SEAT_GET_POINTER: u32 = 0;
pub(super) const WL_SEAT_GET_KEYBOARD: u32 = 1;
pub(super) const WL_SEAT_GET_TOUCH: u32 = 2;

/// `wl_seat.capabilities` bits.
pub(super) const WL_SEAT_CAPABILITY_POINTER: u32 = 1;
pub(super) const WL_SEAT_CAPABILITY_KEYBOARD: u32 = 2;
pub(super) const WL_SEAT_CAPABILITY_TOUCH: u32 = 4;

/// `wl_seat`'s events. Two slots, not one: `name` arrives at version 2 and the
/// seat is bound at 1, so it should never fire -- but the `wayland` module doc records a
/// freeze caused by a listener with fewer slots than the compositor had events
/// for, and an unused slot costs nothing while a missing one is a wild jump.
#[repr(C)]
pub(super) struct SeatListener {
    pub(super) capabilities: unsafe extern "C" fn(*mut c_void, *mut c_void, u32),
    pub(super) name: unsafe extern "C" fn(*mut c_void, *mut c_void, *const std::ffi::c_char),
}

// ------------------------------------------------------------------ listeners
//
// `wl_proxy_add_listener` takes a pointer to an array of function pointers,
// one per event opcode in that interface's table, plus an opaque userdata
// pointer handed back on every call. A `#[repr(C)]` struct of function
// pointers in opcode order *is* that array — no different from how
// `wayland-scanner`'s generated `wl_xxx_listener` structs are defined, just
// written by hand. Function pointers are `Send + Sync` unconditionally (they
// are code addresses, not aliased data), so unlike `WlInterface` above these
// need no manual `unsafe impl`.

#[repr(C)]
pub(super) struct RegistryListener {
    pub(super) global: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *const c_char, u32),
    pub(super) global_remove: unsafe extern "C" fn(*mut c_void, *mut c_void, u32),
}

// `wl_pointer_interface`/`wl_keyboard_interface` (below) are `dlsym`'d from
// the host's real `libwayland-client.so`, not hand-written like the
// `text-input` tables above — so their `event_count` is whatever the *host's*
// library version really declares, not whatever this module happens to have a
// listener field for. `dispatch_event` indexes the listener array
// `wl_proxy_add_listener` was given by the wire opcode with no bounds check of
// its own, so every one of wl_seat's core-protocol interfaces needs its
// *complete, current* event set declared here regardless of which `wl_seat`
// version this file requests.
//
// The crash this prevents was measured, on a listener struct that is no longer
// here to point at: the `xdg_toplevel` one, back when this module owned the
// toplevel. It was two fields long against an interface Mutter sent a fifth
// event on, and `wl_closure_invoke` jumped to address `0xe0` — a small garbage
// address, which is what reading past the end of a listener array looks like.
// The lesson outlived the code: "the compositor will not send events past the
// version I bound" did not hold on GNOME Shell. `PointerListener` was previously missing
// `frame`/`axis_source`/`axis_stop`/`axis_discrete`/`axis_value120`/
// `axis_relative_direction` (added in `wl_pointer` v5, v5, v5, v5, v8, v9);
// `KeyboardListener` below was missing `repeat_info` (`wl_keyboard` v4). Every
// new field here is a genuine no-op — none of scroll-wheel batching, event
// framing, or key-repeat timing is implemented — but the slot has to exist.
#[repr(C)]
pub(super) struct PointerListener {
    pub(super) enter: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void, i32, i32),
    pub(super) leave: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void),
    pub(super) motion: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, i32, i32),
    pub(super) button: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32, u32, u32),
    pub(super) axis: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32, i32),
    pub(super) frame: unsafe extern "C" fn(*mut c_void, *mut c_void),
    pub(super) axis_source: unsafe extern "C" fn(*mut c_void, *mut c_void, u32),
    pub(super) axis_stop: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32),
    pub(super) axis_discrete: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, i32),
    pub(super) axis_value120: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, i32),
    pub(super) axis_relative_direction: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32),
}

/// `struct wl_array` (`wayland-util.h`): `{ size_t size; size_t alloc; void
/// *data; }`. Only the layout matters here — `wl_keyboard.enter`'s pressed-key
/// array is received and ignored, since it does not change what Cordial does
/// with a key.
#[repr(C)]
pub(super) struct WlArray {
    size: usize,
    alloc: usize,
    data: *mut c_void,
}

/// `wl_touch`'s events. **Seven slots, though `wl_seat` is bound at version 1
/// and version 1 of `wl_touch` has five.**
///
/// The reasoning is `PointerListener`'s, and it is the same measured crash:
/// `dispatch_event` indexes this array by the wire opcode with no bounds check
/// of its own, `wl_touch_interface` is `dlsym`'d from the host's real
/// `libwayland-client.so` and so declares whatever event count *that* library
/// was built with, and a listener shorter than the interface is a jump through
/// whatever follows it in memory -- which on `xdg_toplevel` came out as address
/// `0xe0`. `shape` and `orientation` are version 6 and will not be delivered to
/// an object this module can create today; the slots exist so that the day they
/// are, nothing jumps.
#[repr(C)]
pub(super) struct TouchListener {
    pub(super) down: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32, *mut c_void, i32, i32, i32),
    pub(super) up: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32, i32),
    pub(super) motion: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, i32, i32, i32),
    pub(super) frame: unsafe extern "C" fn(*mut c_void, *mut c_void),
    pub(super) cancel: unsafe extern "C" fn(*mut c_void, *mut c_void),
    pub(super) shape: unsafe extern "C" fn(*mut c_void, *mut c_void, i32, i32, i32),
    pub(super) orientation: unsafe extern "C" fn(*mut c_void, *mut c_void, i32, i32),
}

#[repr(C)]
pub(super) struct KeyboardListener {
    pub(super) keymap: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, c_int, u32),
    pub(super) enter: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void, *const WlArray),
    pub(super) leave: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *mut c_void),
    pub(super) key: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32, u32, u32),
    pub(super) modifiers: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32, u32, u32, u32),
    pub(super) repeat_info: unsafe extern "C" fn(*mut c_void, *mut c_void, i32, i32),
}

/// `zwp_locked_pointer_v1`'s two events, which are how the compositor answers
/// a lock request. **There is no reply that means "refused"** — a compositor
/// that declines simply never sends `locked`, which is why
/// `sync_pointer_lock` times the request out rather than waiting for an error
/// that cannot arrive.
#[repr(C)]
pub(super) struct LockedPointerListener {
    pub(super) locked: unsafe extern "C" fn(*mut c_void, *mut c_void),
    pub(super) unlocked: unsafe extern "C" fn(*mut c_void, *mut c_void),
}

/// The four `wl_fixed_t` arguments are two pairs, not four numbers: the
/// accelerated delta the compositor's pointer profile produced, then the raw
/// unaccelerated one.
///
/// Cordial uses the **accelerated** pair by default since 2026-09-30 (it was
/// the unaccelerated one before), and which pair it uses is a setting -- see `relative::relative_pointer_motion`. This comment said the
/// opposite until 2026-08-21, having outlived commit 6cb9ed7 which changed the
/// behaviour and left the description behind. A comment that contradicts the
/// code twenty lines below it costs more than no comment.
#[repr(C)]
pub(super) struct RelativePointerListener {
    pub(super) relative_motion: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32, i32, i32, i32, i32),
}

/// Nine slots, not six. The last three are `zwp_text_input_v3` version 2's
/// `action`/`language`/`preedit_hint`, and they are here for the same reason
/// `PointerListener` carries slots for scroll events nothing implements: the
/// compositor sends by opcode, `dispatch_event` indexes this array by that
/// opcode with no bounds check of its own, and the version the compositor
/// thinks this object has is the manager's, not the number this module passes
/// around. Leaving them out is what produced `interface 'zwp_text_input_v3'
/// has no event 8` — see the `wayland` module doc for the measurement.
#[repr(C)]
pub(super) struct TextInputListener {
    pub(super) enter: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void),
    pub(super) leave: unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void),
    pub(super) preedit_string: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char, i32, i32),
    pub(super) commit_string: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char),
    pub(super) delete_surrounding_text: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32),
    pub(super) done: unsafe extern "C" fn(*mut c_void, *mut c_void, u32),
    pub(super) action: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32),
    pub(super) language: unsafe extern "C" fn(*mut c_void, *mut c_void, *const c_char),
    pub(super) preedit_hint: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32, u32),
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::CStr;

    // The `app_id_matches_the_desktop_entry` test that lived here moved to
    // `cordial_window::host_window`, which is what sets the app_id now that GTK
    // owns the toplevel. Same test, same ADR-009 reason; it has to sit beside
    // the constant that actually reaches the wire or it pins nothing.

    /// The listener array `wl_proxy_add_listener` is handed must have one
    /// function pointer per event the interface declares, and the interface
    /// must declare every event of the version bound. Getting that wrong is
    /// how `interface 'zwp_text_input_v3' has no event 8` happened: the table
    /// described version 1 while `bind` asked for version 2, and the fatal
    /// gap was three events wide.
    ///
    /// Only the hand-written interface can be checked here. `wl_pointer` and
    /// `wl_keyboard` come from the host's own `libwayland-client.so`, so their
    /// `event_count` is not a constant this crate can see at compile time —
    /// which is exactly why the `wayland` module doc says the listeners for those must
    /// carry the *complete current* event set rather than the one matching
    /// some version this module picked.
    #[test]
    fn the_text_input_listener_has_a_slot_for_every_event_declared() {
        assert_eq!(TEXT_INPUT_EVENTS.len() as c_int, TEXT_INPUT_INTERFACE.event_count);
        assert_eq!(TEXT_INPUT_METHODS.len() as c_int, TEXT_INPUT_INTERFACE.method_count);
        assert_eq!(
            std::mem::size_of::<TextInputListener>(),
            TEXT_INPUT_EVENTS.len() * std::mem::size_of::<*const c_void>(),
            "TextInputListener must be exactly one function pointer per declared event"
        );
    }

    /// Every string and count of the two pointer-capture protocols, against
    /// what `wayland-scanner private-code` emitted for the upstream XML.
    ///
    /// The `wayland` module doc owes the reader this: two hand-written protocols were
    /// added after that doc told the next person not to add any. The mitigation
    /// promised there is that nothing below was typed from the protocol
    /// description — it was copied out of the generator's own output — and this
    /// is what stops that staying true only until someone edits a signature by
    /// hand. Compare against `wayland-scanner private-code
    /// pointer-constraints-unstable-v1.xml`:
    ///
    /// ```text
    /// { "lock_pointer", "noo?ou", ... }
    /// { "set_cursor_position_hint", "ff", ... }
    /// { "relative_motion", "uuffff", ... }
    /// ```
    ///
    /// A signature wrong by one argument makes `wl_proxy_marshal_flags` read
    /// the wrong number of variadic arguments off the stack and corrupt the
    /// wire, and an event table shorter than what the compositor sends indexes
    /// past the end of a listener array — the two failures this module has
    /// already paid for once each.
    #[test]
    fn pointer_capture_tables_match_wayland_scanner() {
        fn sig(m: &WlMessage) -> &str {
            // SAFETY: every signature in this file is a `c"..."` literal.
            unsafe { CStr::from_ptr(m.signature) }.to_str().expect("ASCII literal")
        }

        assert_eq!(sig(&POINTER_CONSTRAINTS_METHODS[1]), "noo?ou", "lock_pointer");
        assert_eq!(sig(&POINTER_CONSTRAINTS_METHODS[2]), "noo?ou", "confine_pointer");
        assert_eq!(sig(&LOCKED_POINTER_METHODS[1]), "ff", "set_cursor_position_hint");
        assert_eq!(sig(&LOCKED_POINTER_METHODS[2]), "?o", "set_region");
        assert_eq!(sig(&RELATIVE_POINTER_MANAGER_METHODS[1]), "no", "get_relative_pointer");
        assert_eq!(sig(&RELATIVE_POINTER_EVENTS[0]), "uuffff", "relative_motion");

        // Opcodes are positions in these arrays, so naming one that has moved
        // sends a different request entirely.
        assert_eq!(POINTER_CONSTRAINTS_LOCK_POINTER, 1);
        assert_eq!(LOCKED_POINTER_DESTROY, 0);
        assert_eq!(LOCKED_POINTER_SET_CURSOR_POSITION_HINT, 1);
        assert_eq!(RELATIVE_POINTER_MANAGER_GET_RELATIVE_POINTER, 1);

        for (iface, methods, events) in [
            (&POINTER_CONSTRAINTS_INTERFACE, POINTER_CONSTRAINTS_METHODS.len(), 0),
            (&LOCKED_POINTER_INTERFACE, LOCKED_POINTER_METHODS.len(), LOCKED_POINTER_EVENTS.len()),
            (&RELATIVE_POINTER_MANAGER_INTERFACE, RELATIVE_POINTER_MANAGER_METHODS.len(), 0),
            (&RELATIVE_POINTER_INTERFACE, RELATIVE_POINTER_METHODS.len(), RELATIVE_POINTER_EVENTS.len()),
        ] {
            assert_eq!(iface.method_count, methods as c_int);
            assert_eq!(iface.event_count, events as c_int);
            // All four are version 1 upstream, which is also why no signature
            // above carries a `since` prefix. Raising one means adding that
            // version's events here first — the `zwp_text_input_v3` lesson.
            assert_eq!(iface.version, 1);
        }

        assert_eq!(
            std::mem::size_of::<LockedPointerListener>(),
            LOCKED_POINTER_EVENTS.len() * std::mem::size_of::<*const c_void>(),
        );
        assert_eq!(
            std::mem::size_of::<RelativePointerListener>(),
            RELATIVE_POINTER_EVENTS.len() * std::mem::size_of::<*const c_void>(),
        );
    }

    /// A `zwp_text_input_v3` is created by the manager and therefore *is*
    /// whatever version the manager was bound at, whatever number this module
    /// passes to `wl_proxy_marshal_flags`. These two drifting apart is the
    /// whole bug, so they are pinned together rather than left as a comment.
    #[test]
    fn the_text_input_and_its_manager_declare_the_same_version() {
        assert_eq!(TEXT_INPUT_INTERFACE.version, TEXT_INPUT_MANAGER_INTERFACE.version);
        // Version 2 is what GNOME 50's mutter advertises, measured on the wire:
        // `wl_registry#107.global(26, "zwp_text_input_manager_v3", 2)`. Raising
        // this means adding the new version's events to the table above first.
        assert_eq!(TEXT_INPUT_INTERFACE.version, 2);
    }
}
