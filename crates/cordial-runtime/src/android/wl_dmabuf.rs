//! Whether the Wayland compositor offers `zwp_linux_dmabuf_v1`, and what Vulkan
//! does when it does not (issue #63, ADR-061).
//!
//! Mesa's Wayland WSI presents a hardware device only through dma-bufs, so
//! without the global (sway on pixman, weston headless, cage) every surface
//! query fails with `VK_ERROR_SURFACE_LOST_KHR`. The engine mishandles that and
//! can fault, and retrying cannot help. It refuses software Vulkan devices too,
//! so the answer is the one `CORDIAL_NO_VULKAN` gives: do not offer the loader,
//! and it takes its OpenGL ES path. `MESA_VK_WSI_DEBUG=sw` is not used, because
//! swapchain creation then fails for most window sizes (ADR-061).

use std::ffi::{c_char, c_int, c_void, CStr};
use std::sync::OnceLock;

use crate::ffi_util::HostLibrary;

/// `wl_display.get_registry`'s opcode.
const WL_DISPLAY_GET_REGISTRY: u32 = 1;

/// The version Mesa asks for before it will use the global at all
/// (`version >= 3` in `registry_handle_global`): the default-feedback request
/// arrives in version 4, but 3 is the floor for the format/modifier events.
const DMABUF_MIN_VERSION: u32 = 3;

/// Whether one advertised global is the dma-buf one Mesa can use.
fn is_usable_dmabuf(interface: &CStr, version: u32) -> bool {
    interface.to_bytes() == b"zwp_linux_dmabuf_v1" && version >= DMABUF_MIN_VERSION
}

#[repr(C)]
struct RegistryListener {
    global: unsafe extern "C" fn(*mut c_void, *mut c_void, u32, *const c_char, u32),
    global_remove: unsafe extern "C" fn(*mut c_void, *mut c_void, u32),
}

unsafe extern "C" fn on_global(
    data: *mut c_void,
    _registry: *mut c_void,
    _name: u32,
    interface: *const c_char,
    version: u32,
) {
    // SAFETY: `data` is the `*mut bool` registered in `compositor_offers_dmabuf`
    // and this runs only inside the roundtrip there, while that bool is live.
    let found = unsafe { &mut *(data as *mut bool) };
    // SAFETY: `wl_registry.global`'s interface argument is a NUL-terminated
    // string by protocol.
    if is_usable_dmabuf(unsafe { CStr::from_ptr(interface) }, version) {
        *found = true;
    }
}

unsafe extern "C" fn on_global_remove(_data: *mut c_void, _registry: *mut c_void, _name: u32) {}

static LISTENER: RegistryListener = RegistryListener { global: on_global, global_remove: on_global_remove };

/// Ask the compositor whether it advertises a dma-buf global Mesa can use.
/// `None` when it cannot be asked (no libwayland or no compositor on
/// `WAYLAND_DISPLAY`), which callers treat as "change nothing".
///
/// It opens a connection of its own, only to read the list of globals. The rule
/// in `wayland.rs` against `wl_display_connect` is about surfaces, which a second
/// connection could not present into GTK's window.
fn compositor_offers_dmabuf() -> Option<bool> {
    // SAFETY: the process's own libwayland-client, which GTK has loaded, so no
    // second copy. Each function is its documented export with its C signature,
    // and `wl_registry_interface` is data.
    let (connect, disconnect, roundtrip, marshal_flags, add_listener, registry_interface) = unsafe {
        let lib = HostLibrary::open(c"libwayland-client.so.0").ok()?;
        let connect: unsafe extern "C" fn(*const c_char) -> *mut c_void = lib.function(c"wl_display_connect").ok()?;
        let disconnect: unsafe extern "C" fn(*mut c_void) = lib.function(c"wl_display_disconnect").ok()?;
        let roundtrip: unsafe extern "C" fn(*mut c_void) -> c_int = lib.function(c"wl_display_roundtrip").ok()?;
        let marshal_flags: unsafe extern "C" fn(*mut c_void, u32, *const c_void, u32, u32, ...) -> *mut c_void =
            lib.function(c"wl_proxy_marshal_flags").ok()?;
        let add_listener: unsafe extern "C" fn(*mut c_void, *const c_void, *mut c_void) -> c_int =
            lib.function(c"wl_proxy_add_listener").ok()?;
        let registry_interface = lib.data::<c_void>(c"wl_registry_interface").ok()?;
        (connect, disconnect, roundtrip, marshal_flags, add_listener, registry_interface)
    };

    // SAFETY: a null name makes libwayland use `WAYLAND_DISPLAY`, as GTK did.
    let display = unsafe { connect(std::ptr::null()) };
    if display.is_null() {
        return None;
    }
    let mut found = false;
    // SAFETY: `display` is a live connection; the registry proxy dies with it,
    // so the listener's pointer to `found` is never used after `disconnect`.
    let ok = unsafe {
        let registry =
            marshal_flags(display, WL_DISPLAY_GET_REGISTRY, registry_interface, 1, 0, std::ptr::null_mut::<c_void>());
        !registry.is_null()
            && add_listener(
                registry,
                &LISTENER as *const RegistryListener as *const c_void,
                &mut found as *mut bool as *mut c_void,
            ) == 0
            && roundtrip(display) >= 0
    };
    // SAFETY: `display` came from `connect` above and is not used again.
    unsafe { disconnect(display) };
    ok.then_some(found)
}

/// The switch that keeps Vulkan on a compositor without dmabuf, for measuring
/// the failure this module avoids and for anyone who wants to see it.
pub const FORCE_ENV: &str = "CORDIAL_FORCE_VULKAN_WITHOUT_DMABUF";

/// What to do, given the facts. Separate from the probing so the decision is
/// what a test exercises.
fn withholds_vulkan(wayland: bool, automatic: bool, offers_dmabuf: Option<bool>, forced: bool) -> bool {
    // Only the Wayland backend has this problem: X11 presents through DRI3,
    // which needs no Wayland global. Only Automatic is overridden: a user who
    // asked for Vulkan by name gets what they asked for.
    wayland && automatic && !forced && offers_dmabuf == Some(false)
}

/// Whether to withhold the virtual `libvulkan` from the engine because a
/// hardware device cannot present to this compositor. Decided once and logged,
/// as it changes the graphics API. A probe that could not be asked leaves Vulkan
/// on.
pub fn withhold_vulkan() -> bool {
    static DECISION: OnceLock<bool> = OnceLock::new();
    *DECISION.get_or_init(|| {
        let wayland = super::backend() == super::Backend::Wayland;
        let automatic = crate::graphics::choice().backend == crate::graphics::Backend::Automatic;
        let forced = std::env::var_os(FORCE_ENV).is_some();
        if !wayland {
            return false;
        }
        let offers = compositor_offers_dmabuf();
        let withhold = withholds_vulkan(wayland, automatic, offers, forced);
        if withhold {
            tracing::warn!(
                target: "vulkan",
                "withheld: the compositor advertises no zwp_linux_dmabuf_v1, so a \
                 hardware Vulkan device cannot present to it (Mesa answers VK_ERROR_SURFACE_LOST_KHR) \
                 and the engine mishandles that at startup (issue #63); using OpenGL ES instead. \
                 {FORCE_ENV}=1 keeps Vulkan."
            );
        } else if offers == Some(false) {
            tracing::warn!(
                target: "vulkan",
                "the compositor advertises no zwp_linux_dmabuf_v1; Vulkan is kept \
                 as requested, and a hardware device will report VK_ERROR_SURFACE_LOST_KHR (issue #63)"
            );
        }
        withhold
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dmabuf_global_counts_only_from_the_version_mesa_binds() {
        assert!(is_usable_dmabuf(c"zwp_linux_dmabuf_v1", 4));
        assert!(is_usable_dmabuf(c"zwp_linux_dmabuf_v1", 3));
        // Version 2 is advertised by old compositors and Mesa ignores it, so a
        // hardware device still ends up with no way to present.
        assert!(!is_usable_dmabuf(c"zwp_linux_dmabuf_v1", 2));
        assert!(!is_usable_dmabuf(c"wl_shm", 1));
        assert!(!is_usable_dmabuf(c"zwp_linux_dmabuf_feedback_v1", 4));
    }

    #[test]
    fn vulkan_is_withheld_only_where_a_hardware_device_cannot_present() {
        // The case from the issue: Wayland, Automatic, no dmabuf.
        assert!(withholds_vulkan(true, true, Some(false), false));
        // A compositor that offers it, or a probe that could not tell, changes nothing.
        assert!(!withholds_vulkan(true, true, Some(true), false));
        assert!(!withholds_vulkan(true, true, None, false));
        // X11 never needed the global.
        assert!(!withholds_vulkan(false, true, Some(false), false));
        // A user who chose Vulkan, or set the switch, keeps it.
        assert!(!withholds_vulkan(true, false, Some(false), false));
        assert!(!withholds_vulkan(true, true, Some(false), true));
    }
}
