//! The host libraries this backend dlopens: libwayland-client, libwayland-egl and libxkbcommon.

use std::ffi::{c_char, c_int, c_void};

use super::protocol::WlInterface;
use crate::ffi_util::HostLibrary;

// --------------------------------------------------------------- dlopen'd API

/// `wl_proxy_marshal_flags`'s C signature is variadic — the fixed prefix is
/// typed, and each call site supplies however many trailing arguments
/// that message's signature actually needs. This is the same function
/// `wayland-scanner`'s generated inline wrappers call; there is no separate
/// "send a request" primitive underneath it.
type ProxyMarshalFlags = unsafe extern "C" fn(*mut c_void, u32, *const WlInterface, u32, u32, ...) -> *mut c_void;

pub(super) struct WlClient {
    pub(super) get_fd: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(super) flush: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(super) dispatch_pending: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(super) prepare_read: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(super) read_events: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(super) cancel_read: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(super) roundtrip: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(super) marshal_flags: ProxyMarshalFlags,
    pub(super) add_listener: unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void) -> c_int,
    /// For a device the seat has withdrawn; see `WaylandWindow::drop_seat_device`.
    pub(super) proxy_destroy: unsafe extern "C" fn(*mut c_void),
    /// What a proxy's version *actually* is, rather than what the call site
    /// that made it guessed. A child object inherits its parent's version, so
    /// this is the only honest source for the number `wl_proxy_marshal_flags`
    /// should be given when creating one — see the text-input section of the
    /// `wayland` module doc for what a guess cost here.
    pub(super) get_version: unsafe extern "C" fn(*mut c_void) -> u32,
    /// For giving the canvas a `GdkSurface` to answer to; see
    /// `open::attach_touch_stand_in` for why a surface GDK did not create has to
    /// carry one.
    pub(super) set_user_data: unsafe extern "C" fn(*mut c_void, *mut c_void),
    /// Set once the connection is unusable. Non-zero means every later request
    /// is discarded and every dispatch fails, so a run that reaches this is
    /// over whatever it does next; `pump` reports it rather than letting the
    /// process die with only GDK's `Error %d ... dispatching to Wayland
    /// display` to go on, which names neither the object nor the reason.
    pub(super) get_error: unsafe extern "C" fn(*mut c_void) -> c_int,
    pub(super) get_protocol_error: unsafe extern "C" fn(*mut c_void, *mut *const WlInterface, *mut u32) -> u32,

    pub(super) registry_interface: *const WlInterface,
    pub(super) compositor_interface: *const WlInterface,
    pub(super) subcompositor_interface: *const WlInterface,
    pub(super) subsurface_interface: *const WlInterface,
    pub(super) surface_interface: *const WlInterface,
    pub(super) seat_interface: *const WlInterface,
    pub(super) pointer_interface: *const WlInterface,
    pub(super) keyboard_interface: *const WlInterface,
    pub(super) touch_interface: *const WlInterface,
    /// For `wl_compositor.create_region`, in `set_engine_stacking` -- see the
    /// comment there on why the opaque region sent in that commit is built by
    /// hand rather than left to GDK.
    pub(super) region_interface: *const WlInterface,
}
// SAFETY: every field is either a function pointer (inherently `Send + Sync`
// — it is a code address, not aliased state) or a pointer into a host shared
// library that is dlopen'd once and never closed, exactly like `Xlib` in
// `window.rs`.
unsafe impl Send for WlClient {}
unsafe impl Sync for WlClient {}

pub(super) struct WlEgl {
    pub(super) create: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> *mut c_void,
    pub(super) resize: unsafe extern "C" fn(*mut c_void, c_int, c_int, c_int, c_int),
}
unsafe impl Send for WlEgl {}
unsafe impl Sync for WlEgl {}

pub(super) struct Xkb {
    pub(super) context_new: unsafe extern "C" fn(u32) -> *mut c_void,
    pub(super) context_unref: unsafe extern "C" fn(*mut c_void),
    pub(super) keymap_new_from_string: unsafe extern "C" fn(*mut c_void, *const c_char, u32, u32) -> *mut c_void,
    pub(super) keymap_unref: unsafe extern "C" fn(*mut c_void),
    pub(super) keymap_mod_get_index: unsafe extern "C" fn(*mut c_void, *const c_char) -> u32,
    pub(super) state_new: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    pub(super) state_unref: unsafe extern "C" fn(*mut c_void),
    // Deliberately no `xkb_state_update_key`: `wl_keyboard.modifiers` already
    // carries the compositor's own authoritative depressed/latched/locked
    // mask for every key event, applied via `state_update_mask` below.
    // Re-deriving it per keystroke with `state_update_key` would be redundant
    // for ordinary keys and actively wrong for modifier keys themselves,
    // double-applying a toggle the server already accounted for.
    pub(super) state_update_mask: unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32, u32, u32) -> u32,
    pub(super) state_key_get_one_sym: unsafe extern "C" fn(*mut c_void, u32) -> u32,
    pub(super) state_key_get_utf8: unsafe extern "C" fn(*mut c_void, u32, *mut c_char, usize) -> c_int,
    pub(super) state_mod_index_is_active: unsafe extern "C" fn(*mut c_void, u32, u32) -> c_int,
}
unsafe impl Send for Xkb {}
unsafe impl Sync for Xkb {}

extern "C" {
    pub(super) fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    pub(super) fn mmap(addr: *mut c_void, len: usize, prot: c_int, flags: c_int, fd: c_int, off: i64) -> *mut c_void;
    pub(super) fn munmap(addr: *mut c_void, len: usize) -> c_int;
    pub(super) fn close(fd: c_int) -> c_int;
}

impl WlClient {
    pub(super) fn load() -> Result<Self, String> {
        // SAFETY: the host's own libwayland-client, and each name below is one of its
        // documented exports, declared on the struct above with its C signature
        // (the `*_interface` ones are data, and only their address is taken).
        unsafe {
            let lib = HostLibrary::open(c"libwayland-client.so.0")?;
            Ok(WlClient {
                // Deliberately no `wl_display_connect`: the one connection in this
                // process is GTK's, and opening a second would give the engine a
                // surface whose buffers can never be attached to the window's. See
                // the `wayland` module doc.
                get_fd: lib.function(c"wl_display_get_fd")?,
                flush: lib.function(c"wl_display_flush")?,
                dispatch_pending: lib.function(c"wl_display_dispatch_pending")?,
                prepare_read: lib.function(c"wl_display_prepare_read")?,
                read_events: lib.function(c"wl_display_read_events")?,
                cancel_read: lib.function(c"wl_display_cancel_read")?,
                roundtrip: lib.function(c"wl_display_roundtrip")?,
                marshal_flags: lib.function(c"wl_proxy_marshal_flags")?,
                add_listener: lib.function(c"wl_proxy_add_listener")?,
                proxy_destroy: lib.function(c"wl_proxy_destroy")?,
                get_version: lib.function(c"wl_proxy_get_version")?,
                set_user_data: lib.function(c"wl_proxy_set_user_data")?,
                get_error: lib.function(c"wl_display_get_error")?,
                get_protocol_error: lib.function(c"wl_display_get_protocol_error")?,
                registry_interface: lib.data(c"wl_registry_interface")?,
                compositor_interface: lib.data(c"wl_compositor_interface")?,
                subcompositor_interface: lib.data(c"wl_subcompositor_interface")?,
                subsurface_interface: lib.data(c"wl_subsurface_interface")?,
                surface_interface: lib.data(c"wl_surface_interface")?,
                seat_interface: lib.data(c"wl_seat_interface")?,
                pointer_interface: lib.data(c"wl_pointer_interface")?,
                keyboard_interface: lib.data(c"wl_keyboard_interface")?,
                touch_interface: lib.data(c"wl_touch_interface")?,
                region_interface: lib.data(c"wl_region_interface")?,
            })
        }
    }
}

impl WlEgl {
    pub(super) fn load() -> Result<Self, String> {
        // SAFETY: libwayland-egl, and its two documented exports with the
        // signatures `wayland-egl-core.h` gives them.
        unsafe {
            let lib = HostLibrary::open(c"libwayland-egl.so.1")?;
            Ok(WlEgl { create: lib.function(c"wl_egl_window_create")?, resize: lib.function(c"wl_egl_window_resize")? })
        }
    }
}

/// `XKB_CONTEXT_NO_FLAGS`.
pub(super) const XKB_CONTEXT_NO_FLAGS: u32 = 0;
/// `XKB_KEYMAP_FORMAT_TEXT_V1` — the only format `wl_keyboard.keymap` sends.
pub(super) const XKB_KEYMAP_FORMAT_TEXT_V1: u32 = 1;
/// `XKB_STATE_MODS_EFFECTIVE` — "is this modifier affecting keysym
/// translation right now", as opposed to merely depressed/latched/locked.
pub(super) const XKB_STATE_MODS_EFFECTIVE: u32 = 1 << 3;

impl Xkb {
    pub(super) fn load() -> Result<Self, String> {
        // SAFETY: libxkbcommon, and each name below is one of its documented
        // exports, declared on the struct above with its C signature.
        unsafe {
            let lib = HostLibrary::open(c"libxkbcommon.so.0")?;
            Ok(Xkb {
                context_new: lib.function(c"xkb_context_new")?,
                context_unref: lib.function(c"xkb_context_unref")?,
                keymap_new_from_string: lib.function(c"xkb_keymap_new_from_string")?,
                keymap_unref: lib.function(c"xkb_keymap_unref")?,
                keymap_mod_get_index: lib.function(c"xkb_keymap_mod_get_index")?,
                state_new: lib.function(c"xkb_state_new")?,
                state_unref: lib.function(c"xkb_state_unref")?,
                state_update_mask: lib.function(c"xkb_state_update_mask")?,
                state_key_get_one_sym: lib.function(c"xkb_state_key_get_one_sym")?,
                state_key_get_utf8: lib.function(c"xkb_state_key_get_utf8")?,
                state_mod_index_is_active: lib.function(c"xkb_state_mod_index_is_active")?,
            })
        }
    }
}
