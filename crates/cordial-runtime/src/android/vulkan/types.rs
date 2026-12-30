//! The Vulkan structs and constants this backend reads or writes.

use std::ffi::{c_char, c_ulong, c_void};

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct VkInstanceCreateInfo {
    pub(super) s_type: i32,
    pub(super) p_next: *const c_void,
    pub(super) flags: u32,
    pub(super) p_application_info: *const c_void,
    pub(super) enabled_layer_count: u32,
    pub(super) pp_enabled_layer_names: *const *const c_char,
    pub(super) enabled_extension_count: u32,
    pub(super) pp_enabled_extension_names: *const *const c_char,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct VkExtensionProperties {
    pub(super) extension_name: [c_char; 256],
    pub(super) spec_version: u32,
}

impl VkExtensionProperties {
    pub(super) fn zeroed() -> Self {
        Self { extension_name: [0; 256], spec_version: 0 }
    }

    pub(super) fn named(name: &str, spec_version: u32) -> Self {
        let mut p = Self::zeroed();
        for (dst, &b) in p.extension_name.iter_mut().zip(name.as_bytes()) {
            *dst = b as c_char;
        }
        p.spec_version = spec_version;
        p
    }

    pub(super) fn name_matches(&self, target: &[u8]) -> bool {
        self.extension_name.iter().map(|&c| c as u8).take_while(|&b| b != 0).eq(target.iter().copied())
    }
}

#[repr(C)]
pub(super) struct VkAndroidSurfaceCreateInfoKHR {
    pub(super) s_type: i32,
    pub(super) p_next: *const c_void,
    pub(super) flags: u32,
    pub(super) window: *mut c_void,
}

#[repr(C)]
pub(super) struct VkXlibSurfaceCreateInfoKHR {
    pub(super) s_type: i32,
    pub(super) p_next: *const c_void,
    pub(super) flags: u32,
    pub(super) dpy: *mut c_void,
    pub(super) window: c_ulong,
}

/// `VK_STRUCTURE_TYPE_XLIB_SURFACE_CREATE_INFO_KHR`. Present in `vulkan_core.h`
/// unguarded (the `sType` enum is platform-independent even though the struct it
/// tags is declared behind `VK_USE_PLATFORM_XLIB_KHR`).
pub(super) const VK_STRUCTURE_TYPE_XLIB_SURFACE_CREATE_INFO_KHR: i32 = 1000004000;

#[repr(C)]
pub(super) struct VkWaylandSurfaceCreateInfoKHR {
    pub(super) s_type: i32,
    pub(super) p_next: *const c_void,
    pub(super) flags: u32,
    pub(super) display: *mut c_void,
    pub(super) surface: *mut c_void,
}

/// `VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR`, same unguarded-`sType`
/// situation as the Xlib one above.
pub(super) const VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR: i32 = 1000006000;

/// `VkExtent2D` and `VkSurfaceCapabilitiesKHR`, read but never constructed, see
/// [`super::swapchain::vk_get_physical_device_surface_capabilities_khr`].
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct VkExtent2D {
    pub(super) width: u32,
    pub(super) height: u32,
}

#[repr(C)]
pub(super) struct VkSurfaceCapabilitiesKHR {
    pub(super) min_image_count: u32,
    pub(super) max_image_count: u32,
    pub(super) current_extent: VkExtent2D,
    pub(super) min_image_extent: VkExtent2D,
    pub(super) max_image_extent: VkExtent2D,
    pub(super) max_image_array_layers: u32,
    pub(super) supported_transforms: u32,
    pub(super) current_transform: i32,
    pub(super) supported_composite_alpha: u32,
    pub(super) supported_usage_flags: u32,
}

/// `VkSwapchainCreateInfoKHR`, read and partly rewritten by
/// [`super::swapchain::vk_create_swapchain_khr`]. The two non-dispatchable handles are `u64`, as
/// the specification defines them, so nothing can mistake them for pointers.
#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct VkSwapchainCreateInfoKHR {
    pub(super) s_type: i32,
    pub(super) p_next: *const c_void,
    pub(super) flags: u32,
    pub(super) surface: u64,
    pub(super) min_image_count: u32,
    pub(super) image_format: i32,
    pub(super) image_color_space: i32,
    pub(super) image_extent: VkExtent2D,
    pub(super) image_array_layers: u32,
    pub(super) image_usage: u32,
    pub(super) image_sharing_mode: i32,
    pub(super) queue_family_index_count: u32,
    pub(super) p_queue_family_indices: *const u32,
    pub(super) pre_transform: u32,
    pub(super) composite_alpha: u32,
    pub(super) present_mode: i32,
    pub(super) clipped: u32,
    pub(super) old_swapchain: u64,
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
