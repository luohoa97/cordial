//! The Vulkan structs and constants this backend reads or writes.

use std::ffi::{c_char, c_ulong, c_void};

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct VkInstanceCreateInfo {
    s_type: i32,
    p_next: *const c_void,
    flags: u32,
    p_application_info: *const c_void,
    enabled_layer_count: u32,
    pp_enabled_layer_names: *const *const c_char,
    enabled_extension_count: u32,
    pp_enabled_extension_names: *const *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct VkExtensionProperties {
    extension_name: [c_char; 256],
    spec_version: u32,
}

impl VkExtensionProperties {
    fn zeroed() -> Self {
        Self { extension_name: [0; 256], spec_version: 0 }
    }

    fn named(name: &str, spec_version: u32) -> Self {
        let mut p = Self::zeroed();
        for (dst, &b) in p.extension_name.iter_mut().zip(name.as_bytes()) {
            *dst = b as c_char;
        }
        p.spec_version = spec_version;
        p
    }

    fn name_matches(&self, target: &[u8]) -> bool {
        self.extension_name.iter().map(|&c| c as u8).take_while(|&b| b != 0).eq(target.iter().copied())
    }
}

#[repr(C)]
pub(super) struct VkAndroidSurfaceCreateInfoKHR {
    s_type: i32,
    p_next: *const c_void,
    flags: u32,
    window: *mut c_void,
}

#[repr(C)]
pub(super) struct VkXlibSurfaceCreateInfoKHR {
    s_type: i32,
    p_next: *const c_void,
    flags: u32,
    dpy: *mut c_void,
    window: c_ulong,
}

/// `VK_STRUCTURE_TYPE_XLIB_SURFACE_CREATE_INFO_KHR`. Present in `vulkan_core.h`
/// unguarded (the `sType` enum is platform-independent even though the struct it
/// tags is declared behind `VK_USE_PLATFORM_XLIB_KHR`).
pub(super) const VK_STRUCTURE_TYPE_XLIB_SURFACE_CREATE_INFO_KHR: i32 = 1000004000;

#[repr(C)]
pub(super) struct VkWaylandSurfaceCreateInfoKHR {
    s_type: i32,
    p_next: *const c_void,
    flags: u32,
    display: *mut c_void,
    surface: *mut c_void,
}

/// `VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR`, same unguarded-`sType`
/// situation as the Xlib one above.
pub(super) const VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR: i32 = 1000006000;

/// `VkExtent2D` and `VkSurfaceCapabilitiesKHR`, read but never constructed, see
/// [`vk_get_physical_device_surface_capabilities_khr`].
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct VkExtent2D {
    width: u32,
    height: u32,
}

#[repr(C)]
pub(super) struct VkSurfaceCapabilitiesKHR {
    min_image_count: u32,
    max_image_count: u32,
    current_extent: VkExtent2D,
    min_image_extent: VkExtent2D,
    max_image_extent: VkExtent2D,
    max_image_array_layers: u32,
    supported_transforms: u32,
    current_transform: i32,
    supported_composite_alpha: u32,
    supported_usage_flags: u32,
}

/// `VkSwapchainCreateInfoKHR`, read and partly rewritten by
/// [`vk_create_swapchain_khr`]. The two non-dispatchable handles are `u64`, as
/// the specification defines them, so nothing can mistake them for pointers.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct VkSwapchainCreateInfoKHR {
    s_type: i32,
    p_next: *const c_void,
    flags: u32,
    surface: u64,
    min_image_count: u32,
    image_format: i32,
    image_color_space: i32,
    image_extent: VkExtent2D,
    image_array_layers: u32,
    image_usage: u32,
    image_sharing_mode: i32,
    queue_family_index_count: u32,
    p_queue_family_indices: *const u32,
    pre_transform: u32,
    composite_alpha: u32,
    present_mode: i32,
    clipped: u32,
    old_swapchain: u64,
}

/// `VkPresentModeKHR`. Only `FIFO` is guaranteed to exist.
pub(super) const VK_PRESENT_MODE_IMMEDIATE_KHR: i32 = 0;

pub(super) const VK_PRESENT_MODE_MAILBOX_KHR: i32 = 1;

pub(super) const VK_PRESENT_MODE_FIFO_KHR: i32 = 2;

pub(super) const VK_PRESENT_MODE_FIFO_RELAXED_KHR: i32 = 3;

pub(super) fn present_mode_name(mode: i32) -> &'static str {
    match mode {
        VK_PRESENT_MODE_IMMEDIATE_KHR => "IMMEDIATE",
        VK_PRESENT_MODE_MAILBOX_KHR => "MAILBOX",
        VK_PRESENT_MODE_FIFO_KHR => "FIFO",
        VK_PRESENT_MODE_FIFO_RELAXED_KHR => "FIFO_RELAXED",
        _ => "unknown",
    }
}
