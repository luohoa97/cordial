//! The hand-written wire tables, the opcodes and the listener structs.

use std::ffi::{c_char, c_int, c_void};

// ------------------------------------------------------------- wire layout
//
// `struct wl_interface` from `wayland-util.h`, part of libwayland-client's
// stable ABI.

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
// `struct wl_message` and the null `types` array, for the hand-written tables.
// A new object's interface comes from the call site, and `types[]` is read only
// for `WAYLAND_DEBUG` and for incoming `new_id` event arguments, which these
// have none of.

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
    // Version 2. This number decides what the compositor may send on the child
    // `zwp_text_input_v3`, whatever version is passed when creating it, so
    // `TEXT_INPUT_EVENTS` must be complete for it. `bind` reads it from here and
    // clamps to what the compositor advertised.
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
    // Version 2's additions, declared only so `method_count` matches the version
    // and never sent: `set_available_actions` with `none` or a repeated action
    // is an `invalid_action` protocol error that kills the connection.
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
    // Version 2. The leading `2` is the `since` version, as `wayland-scanner`
    // emits it.
    WlMessage { name: c"action".as_ptr(), signature: c"2uu".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"language".as_ptr(), signature: c"2s".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"preedit_hint".as_ptr(), signature: c"2uuu".as_ptr(), types: NO_TYPES.0.as_ptr() },
];
pub(super) static TEXT_INPUT_INTERFACE: WlInterface = WlInterface {
    name: c"zwp_text_input_v3".as_ptr(),
    // Must equal the manager's, because that is what the compositor gives this
    // object.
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

// --------------------------------------------- zwp_idle_inhibit_manager_v1

static IDLE_INHIBIT_MANAGER_METHODS: [WlMessage; 2] = [
    WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: NO_TYPES.0.as_ptr() },
    WlMessage { name: c"create_inhibitor".as_ptr(), signature: c"no".as_ptr(), types: NO_TYPES.0.as_ptr() },
];
pub(super) static IDLE_INHIBIT_MANAGER_INTERFACE: WlInterface = WlInterface {
    name: c"zwp_idle_inhibit_manager_v1".as_ptr(),
    version: 1,
    method_count: 2,
    methods: IDLE_INHIBIT_MANAGER_METHODS.as_ptr(),
    event_count: 0,
    events: std::ptr::null(),
};
pub(super) const IDLE_INHIBIT_MANAGER_CREATE_INHIBITOR: u32 = 1;

static IDLE_INHIBITOR_METHODS: [WlMessage; 1] =
    [WlMessage { name: c"destroy".as_ptr(), signature: c"".as_ptr(), types: NO_TYPES.0.as_ptr() }];
pub(super) static IDLE_INHIBITOR_INTERFACE: WlInterface = WlInterface {
    name: c"zwp_idle_inhibitor_v1".as_ptr(),
    version: 1,
    method_count: 1,
    methods: IDLE_INHIBITOR_METHODS.as_ptr(),
    event_count: 0,
    events: std::ptr::null(),
};
pub(super) const IDLE_INHIBITOR_DESTROY: u32 = 0;

// ------------------------------------------- zwp_pointer_constraints_v1
//
// The locked pointer, for first person and camera drags: the cursor stops and
// relative motion is reported. `confine_pointer` is declared for the method
// count and never sent. Signatures are `wayland-scanner private-code`'s output,
// not transcribed from the XML.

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

/// `lifetime.persistent`, not `oneshot`: a compositor deactivates on every
/// alt-tab, and the lock should come back on focus. Cordial ends it by
/// destroying the object.
pub(super) const POINTER_CONSTRAINT_LIFETIME_PERSISTENT: u32 = 2;

/// `WL_MARSHAL_FLAG_DESTROY`: needed for a `type="destructor"` request, or the
/// client-side proxy leaks.
pub(super) const WL_MARSHAL_FLAG_DESTROY: u32 = 1;

// ------------------------------------------ zwp_relative_pointer_manager_v1
//
// The only source of movement while a lock is active, since `wl_pointer.motion`
// stops.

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
// Gives the engine's surface a destination size in logical units, since its
// buffer is in physical pixels and briefly the old size after a resize. Not
// `set_buffer_scale`: it takes integers only and makes a buffer that is not a
// multiple of the scale a protocol error.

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
// Core protocol, so only the opcode numbers from `wayland.xml` are needed.
pub(super) const WL_SUBCOMPOSITOR_GET_SUBSURFACE: u32 = 1;
pub(super) const WL_SUBSURFACE_SET_POSITION: u32 = 1;
// `place_above`/`place_below` take the sibling to reorder against, always the
// parent here as there is one subsurface.
pub(super) const WL_SUBSURFACE_PLACE_ABOVE: u32 = 2;
pub(super) const WL_SUBSURFACE_PLACE_BELOW: u32 = 3;
pub(super) const WL_SUBSURFACE_SET_DESYNC: u32 = 5;

// Opcodes of the core interfaces, fixed by `wayland.xml`.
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

/// `wl_seat`'s events. `name` is version 2 and the seat is bound at 1, but the
/// slot is there because a missing one is a wild jump.
#[repr(C)]
pub(super) struct SeatListener {
    pub(super) capabilities: unsafe extern "C" fn(*mut c_void, *mut c_void, u32),
    pub(super) name: unsafe extern "C" fn(*mut c_void, *mut c_void, *const std::ffi::c_char),
}

// ------------------------------------------------------------------ listeners
//
// A `#[repr(C)]` struct of function pointers in opcode order is the array
// `wl_proxy_add_listener` takes.

#[repr(C)]
pub(super) struct RegistryListener {
    pub(super) global: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *const c_char, u32),
    pub(super) global_remove: unsafe extern "C" fn(*mut c_void, *mut c_void, u32),
}

// **Listeners for the interfaces `dlsym`'d from the host need the complete,
// current event set**, whatever version is requested: `dispatch_event` indexes
// the array by opcode with no bounds check, and the host library's event count
// may be newer. Mutter has sent events past the bound version, and the result
// was a jump to a garbage address. Unimplemented events are no-ops, but the
// slot must exist.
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

/// `struct wl_array` (`wayland-util.h`). Only the layout matters; the pressed
/// keys in `wl_keyboard.enter` are ignored.
#[repr(C)]
pub(super) struct WlArray {
    size: usize,
    alloc: usize,
    data: *mut c_void,
}

/// `wl_touch`'s events: **seven slots although version 1 has five**, for the
/// reason on [`PointerListener`]. `shape` and `orientation` are version 6.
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

/// How the compositor answers a lock request. **Refusal has no event**: it just
/// never sends `locked`, so `sync_pointer_lock` times the request out.
#[repr(C)]
pub(super) struct LockedPointerListener {
    pub(super) locked: unsafe extern "C" fn(*mut c_void, *mut c_void),
    pub(super) unlocked: unsafe extern "C" fn(*mut c_void, *mut c_void),
}

/// The four `wl_fixed_t` are two pairs: the accelerated delta, then the raw one.
/// Which one turns the camera is a setting, accelerated by default
/// (`relative::relative_pointer_motion`).
#[repr(C)]
pub(super) struct RelativePointerListener {
    pub(super) relative_motion: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, u32, i32, i32, i32, i32),
}

/// Nine slots: the last three are version 2's, and the object's version is the
/// manager's. Leaving them out is a fatal `has no event 8`.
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

    /// A listener needs one function pointer per declared event, and the
    /// interface every event of the version bound. Only the hand-written
    /// interface can be checked; `wl_pointer` and `wl_keyboard` come from the
    /// host's library.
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

    /// Every string and count of the two pointer-capture protocols against
    /// `wayland-scanner private-code` output for the upstream XML, so that a
    /// hand edit is caught: a wrong signature corrupts the wire. Compare with
    /// `pointer-constraints-unstable-v1.xml`'s:
    ///
    /// ```text
    /// { "lock_pointer", "noo?ou", ... }
    /// { "set_cursor_position_hint", "ff", ... }
    /// { "relative_motion", "uuffff", ... }
    /// ```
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

    /// A `zwp_text_input_v3` has its manager's version, so the two tables are
    /// pinned together.
    #[test]
    fn the_text_input_and_its_manager_declare_the_same_version() {
        assert_eq!(TEXT_INPUT_INTERFACE.version, TEXT_INPUT_MANAGER_INTERFACE.version);
        // Version 2 is what GNOME 50's mutter advertises, measured on the wire:
        // `wl_registry#107.global(26, "zwp_text_input_manager_v3", 2)`. Raising
        // this means adding the new version's events to the table above first.
        assert_eq!(TEXT_INPUT_INTERFACE.version, 2);
    }
}
