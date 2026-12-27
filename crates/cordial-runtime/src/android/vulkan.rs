//! Roblox's Vulkan path, interposed onto the host loader.
//!
//! `libroblox.so` has no Vulkan in `DT_NEEDED`: it `dlopen`s `libvulkan.so` or
//! `libvulkan.so.1` through the bionic linker, where `symtab::build` registers
//! both as virtual libraries exporting only `vkGetInstanceProcAddr`. The engine
//! fetches everything else through it, so [`vk_get_instance_proc_addr`] is the
//! whole interposition surface, and names it does not recognise go to the real
//! loader.
//!
//! The changes that matter: `vkCreateAndroidSurfaceKHR` builds an Xlib or
//! Wayland surface from Cordial's own window
//! ([`vk_create_android_surface_khr`]). `VK_KHR_android_surface` is advertised
//! so the engine asks for it, and rewritten back before the host sees it. The
//! swapchain's present mode is overridden ([`vk_create_swapchain_inner`]), a
//! `VK_SUBOPTIMAL_KHR` acquire is reported as success
//! ([`vk_acquire_next_image_khr`]), and on Wayland the surface's
//! `currentExtent` is filled in.

use crate::ffi_util::fn_from_address;
use std::ffi::{c_char, c_ulong, c_void, CStr};
use std::sync::OnceLock;

// ------------------------------------------------------------------ layout
//
// Laid out as the Vulkan specification defines them. Vulkan's ABI is the same on
// Android and desktop Linux, which is why interposing it works.

#[repr(C)]
#[derive(Clone, Copy)]
struct VkInstanceCreateInfo {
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
struct VkExtensionProperties {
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
struct VkAndroidSurfaceCreateInfoKHR {
    s_type: i32,
    p_next: *const c_void,
    flags: u32,
    window: *mut c_void,
}

#[repr(C)]
struct VkXlibSurfaceCreateInfoKHR {
    s_type: i32,
    p_next: *const c_void,
    flags: u32,
    dpy: *mut c_void,
    window: c_ulong,
}

/// `VK_STRUCTURE_TYPE_XLIB_SURFACE_CREATE_INFO_KHR`. Present in `vulkan_core.h`
/// unguarded (the `sType` enum is platform-independent even though the struct it
/// tags is declared behind `VK_USE_PLATFORM_XLIB_KHR`).
const VK_STRUCTURE_TYPE_XLIB_SURFACE_CREATE_INFO_KHR: i32 = 1000004000;

#[repr(C)]
struct VkWaylandSurfaceCreateInfoKHR {
    s_type: i32,
    p_next: *const c_void,
    flags: u32,
    display: *mut c_void,
    surface: *mut c_void,
}

/// `VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR`, same unguarded-`sType`
/// situation as the Xlib one above.
const VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR: i32 = 1000006000;

/// `VkExtent2D` and `VkSurfaceCapabilitiesKHR`, read but never constructed, see
/// [`vk_get_physical_device_surface_capabilities_khr`].
#[repr(C)]
#[derive(Clone, Copy)]
struct VkExtent2D {
    width: u32,
    height: u32,
}

#[repr(C)]
struct VkSurfaceCapabilitiesKHR {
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
struct VkSwapchainCreateInfoKHR {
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
const VK_PRESENT_MODE_IMMEDIATE_KHR: i32 = 0;
const VK_PRESENT_MODE_MAILBOX_KHR: i32 = 1;
const VK_PRESENT_MODE_FIFO_KHR: i32 = 2;
const VK_PRESENT_MODE_FIFO_RELAXED_KHR: i32 = 3;

fn present_mode_name(mode: i32) -> &'static str {
    match mode {
        VK_PRESENT_MODE_IMMEDIATE_KHR => "IMMEDIATE",
        VK_PRESENT_MODE_MAILBOX_KHR => "MAILBOX",
        VK_PRESENT_MODE_FIFO_KHR => "FIFO",
        VK_PRESENT_MODE_FIFO_RELAXED_KHR => "FIFO_RELAXED",
        _ => "unknown",
    }
}

/// `VK_KHR_android_surface`'s spec version, per the Khronos extension registry.
/// Fixed at 6 since it was introduced; there is nothing to detect it against.
const ANDROID_SURFACE_SPEC_VERSION: u32 = 6;

/// The real surface extension `VK_KHR_android_surface` stands in for.
/// [`crate::android::backend`] is fixed before any window opens.
fn real_surface_extension_name() -> &'static CStr {
    match crate::android::backend() {
        crate::android::Backend::Wayland => c"VK_KHR_wayland_surface",
        crate::android::Backend::X11 => c"VK_KHR_xlib_surface",
    }
}

const VK_SUCCESS: i32 = 0;
pub(super) const VK_INCOMPLETE: i32 = 5;
pub(super) const VK_ERROR_INITIALIZATION_FAILED: i32 = -3;
const VK_ERROR_EXTENSION_NOT_PRESENT: i32 = -7;
/// The two the WSI returns when the swapchain no longer matches the surface —
/// the driver's own way of saying "you are painting at the wrong size". See
/// [`report_present_result`].
const VK_SUBOPTIMAL_KHR: i32 = 1_000_001_003;
const VK_ERROR_OUT_OF_DATE_KHR: i32 = -1_000_001_004;

// -------------------------------------------------------------- host loading

/// The real entry points, resolved from the host's Vulkan loader once.
struct HostVulkan {
    get_instance_proc_addr: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    create_instance: unsafe extern "C" fn(*const VkInstanceCreateInfo, *const c_void, *mut *mut c_void) -> i32,
    enumerate_instance_extension_properties:
        unsafe extern "C" fn(*const c_char, *mut u32, *mut VkExtensionProperties) -> i32,
}

static HOST: OnceLock<Option<HostVulkan>> = OnceLock::new();

fn host() -> Option<&'static HostVulkan> {
    HOST.get_or_init(load_host).as_ref()
}

extern "C" {
    // The host loader, not the bionic `dlopen` that this module exists to
    // answer.
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}
use std::ffi::c_int;
const RTLD_NOW: c_int = 2;

fn load_host() -> Option<HostVulkan> {
    // `CORDIAL_NO_VULKAN=1` behaves as a host with no Vulkan loader, so Roblox
    // falls back to GLES. Separate from the Graphics setting as a control that
    // does not go through `crate::graphics`.
    if std::env::var_os("CORDIAL_NO_VULKAN").is_some() {
        return None;
    }

    // The Graphics setting (and the plugin layer under Automatic): `GlEs`
    // withholds the loader, and the engine picks its own GLES path.
    if !crate::graphics::choice().backend.offers_vulkan() {
        return None;
    }

    // A compositor with no dma-buf global cannot be presented to by a hardware
    // device, and the engine mishandles the failure (issue #63). See `wl_dmabuf`.
    if super::wl_dmabuf::withhold_vulkan() {
        return None;
    }

    let mut handle = std::ptr::null_mut();
    // The Linux soname first, then the Android one Roblox actually asks for —
    // either is fine to load from, since what matters is which real library
    // answers, not which name found it.
    for name in [c"libvulkan.so.1", c"libvulkan.so"] {
        // SAFETY: literal, NUL-terminated sonames; the handle is never closed.
        handle = unsafe { dlopen(name.as_ptr(), RTLD_NOW) };
        if !handle.is_null() {
            break;
        }
    }
    if handle.is_null() {
        return None;
    }

    // SAFETY: `handle` is open, and the name is the Vulkan loader's own
    // documented export with the signature annotated here.
    let gipa: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void =
        unsafe { fn_from_address(dlsym(handle, c"vkGetInstanceProcAddr".as_ptr())) }?;

    // The global commands, resolved the documented way, with `instance = NULL`.
    // SAFETY: `gipa` came from the host loader and `instance = NULL` is its
    // documented way to ask for global commands.
    let create_instance = unsafe { gipa(std::ptr::null_mut(), c"vkCreateInstance".as_ptr()) };
    let enum_ext = unsafe { gipa(std::ptr::null_mut(), c"vkEnumerateInstanceExtensionProperties".as_ptr()) };
    // SAFETY: resolved from the host loader for exactly these names, and each
    // field of `HostVulkan` has the specification's signature for its own.
    unsafe {
        Some(HostVulkan {
            get_instance_proc_addr: gipa,
            create_instance: fn_from_address(create_instance)?,
            enumerate_instance_extension_properties: fn_from_address(enum_ext)?,
        })
    }
}

// --------------------------------------------------------------- registration

/// The sonames Roblox tries, in the order it tries them (per
/// `docs/framework-api-inventory.md`). Both are registered identically —
/// whichever one bionic's `dlopen` is asked for finds the same virtual library.
pub const LIBRARY_NAMES: [&str; 2] = ["libvulkan.so", "libvulkan.so.1"];

/// The one export of the virtual `libvulkan` libraries. `None` without host
/// Vulkan, so neither soname is registered and the engine falls back to GLES.
pub fn get_instance_proc_addr_symbol() -> Option<*mut c_void> {
    host().map(|_| vk_get_instance_proc_addr as *const () as *mut c_void)
}

// -------------------------------------------------------------- interposition

/// The engine's `VkInstance`, recorded here because every later lookup passes it.
/// A capture needs `vkGetPhysicalDeviceMemoryProperties`, which a null instance
/// does not resolve.
static INSTANCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

extern "C" fn vk_get_instance_proc_addr(instance: *mut c_void, name: *const c_char) -> *mut c_void {
    if !instance.is_null() {
        INSTANCE.store(instance as usize, std::sync::atomic::Ordering::Relaxed);
    }
    let Some(h) = host() else {
        return std::ptr::null_mut();
    };
    if name.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: bionic's `vkGetInstanceProcAddr` contract is a NUL-terminated name.
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    // Which names are resolved says nothing about which are called (the engine
    // builds one static table), so do not add a trace here.
    match bytes {
        // A `vkGetInstanceProcAddr(instance, "vkGetInstanceProcAddr")` query
        // must return itself — the spec requires it, and code that
        // self-verifies its loader this way exists.
        b"vkGetInstanceProcAddr" => vk_get_instance_proc_addr as *const () as *mut c_void,
        b"vkCreateInstance" => vk_create_instance as *const () as *mut c_void,
        // Only with a card chosen in Settings; see `gpu_choice`.
        b"vkEnumeratePhysicalDevices" if super::gpu_choice::active() => {
            super::gpu_choice::enumerate as *const () as *mut c_void
        }
        b"vkEnumerateInstanceExtensionProperties" => {
            vk_enumerate_instance_extension_properties as *const () as *mut c_void
        }
        b"vkCreateAndroidSurfaceKHR" => vk_create_android_surface_khr as *const () as *mut c_void,
        // Counted, not altered, see
        // [`vk_get_physical_device_format_properties`].
        b"vkGetPhysicalDeviceFormatProperties" => {
            // SAFETY: `h.get_instance_proc_addr` is the host loader's real
            // `vkGetInstanceProcAddr`, `instance` is a live `VkInstance` (see
            // `vk_create_instance`) and `name` is the NUL-terminated name this
            // arm matched.
            HOST_GET_FORMAT_PROPS.store(
                unsafe { (h.get_instance_proc_addr)(instance, name) } as usize,
                std::sync::atomic::Ordering::Relaxed,
            );
            vk_get_physical_device_format_properties as *const () as *mut c_void
        }
        // Counted, not altered. Device-level entry points come through
        // `vkGetDeviceProcAddr`, so it has to be intercepted, or the present
        // counter never moves and a healthy session reads as drawing nothing.
        b"vkGetDeviceProcAddr" => {
            HOST_GET_DEVICE_PROC_ADDR.store(
                unsafe { (h.get_instance_proc_addr)(instance, name) } as usize,
                std::sync::atomic::Ordering::Relaxed,
            );
            vk_get_device_proc_addr as *const () as *mut c_void
        }
        b"vkQueuePresentKHR" => {
            HOST_QUEUE_PRESENT.store(
                unsafe { (h.get_instance_proc_addr)(instance, name) } as usize,
                std::sync::atomic::Ordering::Relaxed,
            );
            vk_queue_present_khr as *const () as *mut c_void
        }
        // Interposed for its first argument: the present-mode query needs a
        // `VkPhysicalDevice` and `vkCreateSwapchainKHR` only gets a `VkDevice`.
        // See [`vk_create_device`].
        b"vkCreateDevice" => {
            HOST_CREATE_DEVICE.store(
                unsafe { (h.get_instance_proc_addr)(instance, name) } as usize,
                std::sync::atomic::Ordering::Relaxed,
            );
            vk_create_device as *const () as *mut c_void
        }
        // A device command, but `vkGetInstanceProcAddr` must answer for those
        // too, and a caller using this route would otherwise get the host's
        // unpatched entry point and silently stay on FIFO.
        b"vkCreateSwapchainKHR" => {
            HOST_CREATE_SWAPCHAIN.store(
                unsafe { (h.get_instance_proc_addr)(instance, name) } as usize,
                std::sync::atomic::Ordering::Relaxed,
            );
            vk_create_swapchain_khr as *const () as *mut c_void
        }
        b"vkDestroySwapchainKHR" => {
            let p = unsafe { (h.get_instance_proc_addr)(instance, name) };
            destroy_swapchain_entry(p)
        }
        // Roblox compatibility wrapper; see [`vk_acquire_next_image_khr`].
        b"vkAcquireNextImageKHR" => {
            HOST_ACQUIRE_NEXT_IMAGE.store(
                unsafe { (h.get_instance_proc_addr)(instance, name) } as usize,
                std::sync::atomic::Ordering::Relaxed,
            );
            vk_acquire_next_image_khr as *const () as *mut c_void
        }
        // Counted, not altered. Answered here as well as through
        // `vkGetDeviceProcAddr`, as for `vkCreateSwapchainKHR`.
        b"vkCreateShaderModule" => {
            // SAFETY: see the identical call in the `vkGetPhysicalDeviceFormatProperties`
            // arm above.
            HOST_CREATE_SHADER_MODULE.store(
                unsafe { (h.get_instance_proc_addr)(instance, name) } as usize,
                std::sync::atomic::Ordering::Relaxed,
            );
            vk_create_shader_module as *const () as *mut c_void
        }
        // Forwarded untouched on every GPU but NVIDIA's, and asked again on
        // NVIDIA's when it fails in the way hybrid laptops have been reported
        // to fail it -- see [`vk_get_physical_device_surface_present_modes_khr`].
        b"vkGetPhysicalDeviceSurfacePresentModesKHR" => {
            HOST_GET_PRESENT_MODES.store(
                unsafe { (h.get_instance_proc_addr)(instance, name) } as usize,
                std::sync::atomic::Ordering::Relaxed,
            );
            vk_get_physical_device_surface_present_modes_khr as *const () as *mut c_void
        }
        // Patched: without it no swapchain is ever created on Wayland, see
        // [`vk_get_physical_device_surface_capabilities_khr`].
        b"vkGetPhysicalDeviceSurfaceCapabilitiesKHR" => {
            HOST_GET_SURFACE_CAPS.store(
                unsafe { (h.get_instance_proc_addr)(instance, name) } as usize,
                std::sync::atomic::Ordering::Relaxed,
            );
            vk_get_physical_device_surface_capabilities_khr as *const () as *mut c_void
        }
        // Everything else is the host's own: `instance` is a real host
        // `VkInstance` (see `vk_create_instance`).
        _ => {
            let p = unsafe { (h.get_instance_proc_addr)(instance, name) };
            super::vulkan_etc::hook(bytes, p, std::ptr::null_mut()).unwrap_or(p)
        }
    }
}

pub(super) fn host_instance_proc(name: &CStr) -> *mut c_void {
    instance_proc(INSTANCE.load(std::sync::atomic::Ordering::Relaxed) as *mut c_void, name)
}

/// The host's command `name` for `instance`, or null.
pub(super) fn instance_proc(instance: *mut c_void, name: &CStr) -> *mut c_void {
    let Some(h) = host() else {
        return std::ptr::null_mut();
    };
    unsafe { (h.get_instance_proc_addr)(instance, name.as_ptr()) }
}

/// The host's `vkGetDeviceProcAddr`, so device-level lookups can be forwarded
/// after the counted ones are peeled off.
static HOST_GET_DEVICE_PROC_ADDR: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

extern "C" fn vk_get_device_proc_addr(device: *mut c_void, name: *const c_char) -> *mut c_void {
    let f = HOST_GET_DEVICE_PROC_ADDR.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 || name.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: resolved from the host loader for exactly this name.
    let host: extern "C" fn(*mut c_void, *const c_char) -> *mut c_void = unsafe { std::mem::transmute(f) };
    // SAFETY: Vulkan's contract is a NUL-terminated name.
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    match bytes {
        b"vkQueuePresentKHR" => {
            HOST_QUEUE_PRESENT.store(host(device, name) as usize, std::sync::atomic::Ordering::Relaxed);
            vk_queue_present_khr as *const () as *mut c_void
        }
        b"vkCreateSwapchainKHR" => {
            HOST_CREATE_SWAPCHAIN.store(host(device, name) as usize, std::sync::atomic::Ordering::Relaxed);
            vk_create_swapchain_khr as *const () as *mut c_void
        }
        b"vkDestroySwapchainKHR" => destroy_swapchain_entry(host(device, name)),
        b"vkAcquireNextImageKHR" => {
            HOST_ACQUIRE_NEXT_IMAGE.store(host(device, name) as usize, std::sync::atomic::Ordering::Relaxed);
            vk_acquire_next_image_khr as *const () as *mut c_void
        }
        b"vkCreateShaderModule" => {
            HOST_CREATE_SHADER_MODULE.store(host(device, name) as usize, std::sync::atomic::Ordering::Relaxed);
            vk_create_shader_module as *const () as *mut c_void
        }
        _ => {
            let p = host(device, name);
            super::vulkan_etc::hook(bytes, p, device).unwrap_or(p)
        }
    }
}

/// `vkAcquireNextImageKHR`, interposed for one status code: `VK_SUBOPTIMAL_KHR`,
/// a successful acquire with a usable image, is returned as `VK_SUCCESS`. On a
/// Wayland fullscreen exit on RADV the engine answered it with a barrier on
/// `VK_NULL_HANDLE` that crashed the driver (issue #39,
/// `docs/analysis/log-window-graphics.md`). The lost "recreate me" hint is not
/// needed, since size changes reach the engine as a new surface extent through
/// [`settle_resize_extent`] (`INFERRED` that the status there is a
/// presentation-hint change, not a size mismatch).
///
/// Deliberately not extended to `VK_ERROR_OUT_OF_DATE_KHR`, where no image was
/// acquired. Swallowed codes are logged ([`report_suboptimal_acquire`]).
/// `vkAcquireNextImage2KHR` is not interposed (`INFERRED` that the engine does
/// not use it).
static HOST_ACQUIRE_NEXT_IMAGE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

extern "C" fn vk_acquire_next_image_khr(
    device: *mut c_void,
    swapchain: u64,
    timeout: u64,
    semaphore: u64,
    fence: u64,
    image_index: *mut u32,
) -> i32 {
    let f = HOST_ACQUIRE_NEXT_IMAGE.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    type Fn_ = extern "C" fn(*mut c_void, u64, u64, u64, u64, *mut u32) -> i32;
    // SAFETY: resolved from the host loader for exactly vkAcquireNextImageKHR.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    let rc = f(device, swapchain, timeout, semaphore, fence, image_index);
    crate::android::looper::wake_input_pump_if_pending();

    if rc == VK_SUBOPTIMAL_KHR {
        report_suboptimal_acquire();
    }
    normalize_acquire_result(rc)
}

/// Log, at the first and then each power of ten, that a `VK_SUBOPTIMAL_KHR`
/// acquire was reported as success, so a log can tell it from a driver that
/// never said it.
fn report_suboptimal_acquire() {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SWALLOWED: AtomicU64 = AtomicU64::new(0);
    let n = SWALLOWED.fetch_add(1, Ordering::Relaxed) + 1;
    if is_first_or_power_of_ten(n) {
        tracing::debug!(
            target: "vulkan",
            "vkAcquireNextImageKHR returned VK_SUBOPTIMAL_KHR; \
             reported to the engine as VK_SUCCESS, {n} so far"
        );
    }
}

fn normalize_acquire_result(rc: i32) -> i32 {
    if rc == VK_SUBOPTIMAL_KHR {
        VK_SUCCESS
    } else {
        rc
    }
}

/// The real `vkQueuePresentKHR`, resolved on first request and then called
/// through unchanged.
static HOST_QUEUE_PRESENT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether the engine has been given a present function to call. False for the
/// whole of an OpenGL ES session.
pub fn can_present() -> bool {
    HOST_QUEUE_PRESENT.load(std::sync::atomic::Ordering::Relaxed) != 0
}

extern "C" fn vk_queue_present_khr(queue: *mut c_void, info: *const c_void) -> i32 {
    crate::android::glcount::QUEUE_PRESENT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Before the clock below is read, so it times what is sent.
    crate::android::frame_spacing::wait();
    // How evenly, not just how often. A count is a mean and a mean hides
    // judder -- see `frame_pacing`.
    crate::android::frame_pacing::record_present();
    let f = HOST_QUEUE_PRESENT.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        return 0;
    }
    // A capture, if one was asked for, before the present: the image is complete
    // and in `PRESENT_SRC_KHR` only until the present hands it to the driver.
    if super::capture::pending() {
        take_capture(queue, info);
    }
    // SAFETY: resolved from the host loader for exactly this name.
    let f: extern "C" fn(*mut c_void, *const c_void) -> i32 = unsafe { std::mem::transmute(f) };
    let rc = crate::android::wayland::present_canvas(|| f(queue, info));
    crate::android::looper::wake_input_pump_if_pending();
    if rc != VK_SUCCESS {
        report_present_result(rc);
    }
    rc
}

/// Pull the image index out of `VkPresentInfoKHR` and hand the copy off.
/// Fields are read unaligned, since the caller's alignment is not guaranteed.
fn take_capture(queue: *mut c_void, info: *const c_void) {
    if info.is_null() {
        return;
    }
    // SAFETY: the caller passes a valid `VkPresentInfoKHR`, and a present that
    // names a swapchain has a first element in each array.
    // Both the swapchain and image index come from the present: the swapchain
    // recorded at creation is wrong after a recreate or with two alive, and
    // capturing it gives a blank field. `pSwapchains` is at offset 40 and
    // `pImageIndices` at 48 (C layout).
    let (swapchain, image_index) = unsafe {
        let base = info as *const u8;
        let count = std::ptr::read_unaligned(base.add(32) as *const u32);
        let chains = std::ptr::read_unaligned(base.add(40) as *const *const u64);
        let indices = std::ptr::read_unaligned(base.add(48) as *const *const u32);
        if count == 0 || chains.is_null() || indices.is_null() {
            return;
        }
        (std::ptr::read_unaligned(chains), std::ptr::read_unaligned(indices))
    };
    let Some(h) = host() else { return };
    let gdpa = HOST_GET_DEVICE_PROC_ADDR.load(std::sync::atomic::Ordering::Relaxed);
    if gdpa == 0 {
        tracing::warn!(target: "vulkan", "capture needs vkGetDeviceProcAddr and it was never resolved");
        return;
    }
    let phys = PHYSICAL_DEVICE.load(std::sync::atomic::Ordering::Relaxed) as *mut c_void;
    if phys.is_null() {
        tracing::warn!(target: "vulkan", "capture needs the physical device and vkCreateDevice never ran");
        return;
    }
    let name = c"vkGetPhysicalDeviceMemoryProperties";
    let inst = INSTANCE.load(std::sync::atomic::Ordering::Relaxed) as *mut c_void;
    // SAFETY: the instance getter is the host's, called with the engine's own
    // instance, for a core instance-level command.
    let gpdmp = unsafe { (h.get_instance_proc_addr)(inst, name.as_ptr()) };
    if gpdmp.is_null() {
        // Once. This runs inside a present, so a per-frame complaint would
        // bury the run at sixty lines a second -- which is exactly what the
        // first version of this did.
        static SAID: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        if !SAID.swap(true, std::sync::atomic::Ordering::Relaxed) {
            tracing::warn!(target: "vulkan", "no vkGetPhysicalDeviceMemoryProperties, so no capture");
        }
        super::capture::abandon("vkGetPhysicalDeviceMemoryProperties is unavailable");
        return;
    }
    // SAFETY: both were resolved from the loader for exactly these names, and
    // are called with the signatures the specification gives them.
    let (gdpa, gpdmp) = unsafe {
        (
            std::mem::transmute::<usize, extern "C" fn(u64, *const c_char) -> *mut c_void>(gdpa),
            std::mem::transmute::<
                *mut c_void,
                extern "C" fn(*mut c_void, *mut super::capture::PhysicalDeviceMemoryProperties),
            >(gpdmp),
        )
    };
    super::capture::capture(queue as u64, swapchain, image_index, gdpa, gpdmp, phys);
}

/// The capture for a frame that is never presented, as an OpenXR engine hands
/// its images to the runtime (`guest_xr`). The caller names the image, layout
/// and queue. The copy is submitted on the engine's own queue from the thread
/// releasing the image, which is when it is complete.
#[cfg(all(feature = "vr", target_arch = "x86_64"))]
pub(crate) fn capture_image(instance: u64, physical_device: u64, queue_index: u32, mut target: super::capture::Target) {
    let Some(h) = host() else {
        super::capture::abandon("no host Vulkan");
        return;
    };
    let inst = instance as *mut c_void;
    let mut gdpa = HOST_GET_DEVICE_PROC_ADDR.load(std::sync::atomic::Ordering::Relaxed);
    if gdpa == 0 {
        // SAFETY: the host getter, with the engine's instance, for a core command.
        gdpa = unsafe { (h.get_instance_proc_addr)(inst, c"vkGetDeviceProcAddr".as_ptr()) } as usize;
    }
    // SAFETY: as above.
    let gpdmp = unsafe { (h.get_instance_proc_addr)(inst, c"vkGetPhysicalDeviceMemoryProperties".as_ptr()) };
    if gdpa == 0 || gpdmp.is_null() {
        super::capture::abandon("vkGetDeviceProcAddr or vkGetPhysicalDeviceMemoryProperties is unavailable");
        return;
    }
    // SAFETY: resolved from the host loader for exactly these names.
    let gdpa: extern "C" fn(u64, *const c_char) -> *mut c_void = unsafe { std::mem::transmute(gdpa) };
    let gdq = gdpa(target.device, c"vkGetDeviceQueue".as_ptr());
    if gdq.is_null() {
        super::capture::abandon("vkGetDeviceQueue is unavailable");
        return;
    }
    // SAFETY: as above; the family and index are the ones the session was
    // created with, which the device was created to have.
    let gdq: extern "C" fn(u64, u32, u32, *mut u64) = unsafe { std::mem::transmute(gdq) };
    let mut queue = 0u64;
    gdq(target.device, target.queue_family, queue_index, &mut queue);
    target.queue = queue;
    super::capture::capture_target(
        &target,
        gdpa,
        // SAFETY: as above.
        unsafe {
            std::mem::transmute::<
                *mut c_void,
                extern "C" fn(*mut c_void, *mut super::capture::PhysicalDeviceMemoryProperties),
            >(gpdmp)
        },
        physical_device as *mut c_void,
    );
}

/// The physical device `vkCreateDevice` was last called with, and the device
/// the engine's own path recorded, for the OpenXR bridge to check that the
/// handles the runtime hands back are the ones this layer saw created.
#[cfg(all(feature = "vr", target_arch = "x86_64"))]
pub(crate) fn created_device() -> (u64, u64) {
    (
        PHYSICAL_DEVICE.load(std::sync::atomic::Ordering::Relaxed) as u64,
        CREATED_DEVICE.load(std::sync::atomic::Ordering::Relaxed) as u64,
    )
}

/// Ask for the next presented frame to be written to `path`, and wait for it.
/// The wait is bounded so that a client that has stopped presenting does not
/// hang the harness that came to look at it.
pub fn request_capture(path: &str) -> Result<String, String> {
    super::capture::request(path);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    while std::time::Instant::now() < deadline {
        if let Some(r) = super::capture::take_result() {
            return r;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    Err("no frame was presented within three seconds (the engine may be wedged)".into())
}

/// The extent of the most recent swapchain, for callers reporting state.
pub fn last_extent() -> (u32, u32) {
    super::capture::extent()
}

/// Log a present that returned anything but `VK_SUCCESS`, at the first of each
/// code and then each power of ten. The code is forwarded untouched, and the log
/// tells an engine that ignores `VK_ERROR_OUT_OF_DATE_KHR` from a Cordial that
/// ate it.
fn report_present_result(rc: i32) {
    use std::sync::atomic::{AtomicU64, Ordering};
    static SUBOPTIMAL: AtomicU64 = AtomicU64::new(0);
    static OUT_OF_DATE: AtomicU64 = AtomicU64::new(0);
    static OTHER: AtomicU64 = AtomicU64::new(0);
    let (counter, name) = match rc {
        VK_SUBOPTIMAL_KHR => (&SUBOPTIMAL, "VK_SUBOPTIMAL_KHR"),
        VK_ERROR_OUT_OF_DATE_KHR => (&OUT_OF_DATE, "VK_ERROR_OUT_OF_DATE_KHR"),
        _ => (&OTHER, "a non-success code"),
    };
    let n = counter.fetch_add(1, Ordering::Relaxed) + 1;
    if is_first_or_power_of_ten(n) {
        tracing::warn!(target: "vulkan", "vkQueuePresentKHR returned {name} ({rc}), {n} so far");
    }
}

/// Log a `vkCreate*` call the driver refused, which the engine may not mention
/// before it exits. The code is forwarded untouched.
fn report_create_failure(function: &'static str, rc: i32) {
    if let Some(n) = create_failure_due(function, rc) {
        tracing::warn!(target: "vulkan", "{function} failed with VkResult {rc}, {n} so far");
    }
}

/// How often this call has failed with this code, when that is worth a line: an
/// engine retrying a swapchain can fail every frame. Counted per code so that a
/// device loss is not hidden behind an earlier, different failure.
fn create_failure_due(function: &'static str, rc: i32) -> Option<u64> {
    static SEEN: std::sync::Mutex<std::collections::BTreeMap<(&str, i32), u64>> =
        std::sync::Mutex::new(std::collections::BTreeMap::new());
    if rc == VK_SUCCESS {
        return None;
    }
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    let n = seen.entry((function, rc)).or_default();
    *n += 1;
    is_first_or_power_of_ten(*n).then_some(*n)
}

/// Whether a count is the first or a power of ten, the reporting cadence this
/// file and `input::report_unregistered` share.
fn is_first_or_power_of_ten(n: u64) -> bool {
    let mut p = 1u64;
    while p < n {
        let next = p.saturating_mul(10);
        if next == p {
            return false;
        }
        p = next;
    }
    p == n
}

// ------------------------------------------------------------- present mode
//
// The engine's own present mode is not a constant: older builds asked for FIFO,
// current ones have asked for IMMEDIATE, so `CORDIAL_PRESENT_MODE=off` is not a
// FIFO control on them (ADR-044). Read AGENTS.md on present counts before
// measuring any of this.

/// The `VkInstance` this shim created: [`supported_present_modes`] needs a
/// command that a null instance cannot resolve.
static HOST_INSTANCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The `VkPhysicalDevice` the engine created its logical device from. One slot,
/// since the engine creates one device; with two, a present-mode query could ask
/// the wrong GPU and `vkCreateSwapchainKHR` would fail loudly.
static PHYSICAL_DEVICE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

static HOST_CREATE_DEVICE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `vkCreateDevice`, forwarded unchanged after noting which physical device it
/// was called against.
extern "C" fn vk_create_device(
    physical_device: *mut c_void,
    create_info: *const c_void,
    allocator: *const c_void,
    device_out: *mut *mut c_void,
) -> i32 {
    let f = HOST_CREATE_DEVICE.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    PHYSICAL_DEVICE.store(physical_device as usize, std::sync::atomic::Ordering::Relaxed);
    announce_physical_device(physical_device);
    // The engine's queue family, because a capture's command pool is per family.
    // Offsets (C layout): `queueCreateInfoCount` at 20, the array pointer at 24,
    // `queueFamilyIndex` at 20 in the first element.
    if !create_info.is_null() {
        // SAFETY: the caller passes a valid `VkDeviceCreateInfo`, and only the
        // two documented fields are read.
        unsafe {
            let base = create_info as *const u8;
            let count = std::ptr::read_unaligned(base.add(20) as *const u32);
            let infos = std::ptr::read_unaligned(base.add(24) as *const *const u8);
            if count > 0 && !infos.is_null() {
                let family = std::ptr::read_unaligned(infos.add(20) as *const u32);
                super::capture::QUEUE_FAMILY.store(family as u64, std::sync::atomic::Ordering::Relaxed);
            }
        }
    }
    type Fn_ = extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut *mut c_void) -> i32;
    // SAFETY: resolved from the host loader for exactly this name, and called
    // with the caller's own arguments unchanged.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    let stripped = super::vulkan_etc::strip_device_features(physical_device, create_info);
    let info = stripped.as_ref().map_or(create_info, |s| s.as_ptr(create_info));
    let rc = f(physical_device, info, allocator, device_out);
    // Puts back anything cleared in the caller's own structures for the call.
    drop(stripped);
    report_create_failure("vkCreateDevice", rc);
    if rc == VK_SUCCESS && !device_out.is_null() {
        // SAFETY: the driver just wrote the handle there.
        let device = unsafe { *device_out };
        #[cfg(all(feature = "vr", target_arch = "x86_64"))]
        CREATED_DEVICE.store(device as usize, std::sync::atomic::Ordering::Relaxed);
        super::vulkan_etc::device_created(physical_device, device);
        STRIP_RELAXED_PRECISION.store(
            device_identity(physical_device)
                .is_some_and(|id| cordial_host_core::nvidia::relaxed_precision_crashes(&id.gate))
                && std::env::var_os("CORDIAL_KEEP_RELAXED_PRECISION").is_none(),
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    rc
}

/// The last device `vkCreateDevice` returned through this layer.
#[cfg(all(feature = "vr", target_arch = "x86_64"))]
static CREATED_DEVICE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// What the present-mode setting asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PresentModeChoice {
    /// Forward the engine's own mode (`CORDIAL_PRESENT_MODE=off`), the control
    /// for a measurement.
    Untouched,
    /// The first of these the driver advertises for this surface wins;
    /// if it advertises none of them, the engine's own choice stands.
    Prefer(&'static [i32]),
}

/// The flag-layer key that asks for a present mode. A `Cordial`-prefixed key
/// rides `flags.rs`'s precedence, and `client_settings.rs`'s `is_roblox_flag`
/// keeps it out of Roblox's settings.
///
/// It lets a plugin unlock the frame rate without being given the swapchain: the
/// effect, never the channel (ADR-007). It cannot name a mode the driver does
/// not advertise, and the user's `flags.json` beats every plugin's.
pub const PRESENT_MODE_KEY: &str = "CordialPresentMode";

/// `CORDIAL_PRESENT_MODE=off|auto|mailbox|immediate|fifo|fifo-relaxed`.
pub const PRESENT_MODE_ENV: &str = "CORDIAL_PRESENT_MODE";

/// One spelling of a present mode. `None` rather than a fallback, so
/// [`resolve_present_mode`] can say which setting was unreadable.
fn parse_present_mode(text: &str) -> Option<PresentModeChoice> {
    match text.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR])),
        "off" | "engine" => Some(PresentModeChoice::Untouched),
        "mailbox" => Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR])),
        "immediate" => Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_IMMEDIATE_KHR])),
        // MAILBOX uncaps without tearing where the driver has it, and IMMEDIATE
        // is the fallback.
        "uncapped" => Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR, VK_PRESENT_MODE_IMMEDIATE_KHR])),
        "fifo" => Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_FIFO_KHR])),
        "fifo-relaxed" | "fifo_relaxed" => Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_FIFO_RELAXED_KHR])),
        _ => None,
    }
}

/// The spellings a setting may use, for an error message that lists them.
const PRESENT_MODE_NAMES: &str = "off, auto, mailbox, immediate, uncapped, fifo, fifo-relaxed";

/// Which present mode is in force, and who asked: environment, then flag layers,
/// then `auto`, so a measurement run or the shell can overrule a plugin. Pure,
/// so it is testable without a driver.
fn resolve_present_mode(from_env: Option<String>, from_flags: Option<(String, String)>) -> (PresentModeChoice, String) {
    let auto = PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR]);

    if let Some(text) = from_env.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        match parse_present_mode(text) {
            // An explicit `auto` from the environment still lets a plugin have
            // its say, the same way `graphics.rs` treats `automatic`: the user
            // said "you decide", not "ignore everything".
            Some(choice) if choice == auto && text.eq_ignore_ascii_case("auto") => {}
            Some(choice) => return (choice, format!("{PRESENT_MODE_ENV}={text}")),
            None => {
                tracing::warn!(
                    target: "vulkan",
                    "{PRESENT_MODE_ENV}={text:?} is not a present mode; \
                     using auto. Known: {PRESENT_MODE_NAMES}"
                );
                return (auto, format!("auto, after an unusable {PRESENT_MODE_ENV}"));
            }
        }
    }

    if let Some((source, text)) = from_flags {
        match parse_present_mode(&text) {
            Some(choice) => return (choice, format!("{PRESENT_MODE_KEY}={text} from {source}")),
            None => {
                tracing::warn!(
                    target: "vulkan",
                    "{PRESENT_MODE_KEY}={text:?} from {source} is not a \
                     present mode; using auto. Known: {PRESENT_MODE_NAMES}"
                );
                return (auto, format!("auto, after an unusable {PRESENT_MODE_KEY}"));
            }
        }
    }

    (auto, "auto".to_string())
}

/// What the flag layers say about [`PRESENT_MODE_KEY`], if anything.
fn present_mode_from_flags() -> Option<(String, String)> {
    let resolved = crate::flags::resolve(crate::flags::collect());
    let entry = resolved.get(PRESENT_MODE_KEY)?;
    Some((entry.source.describe(), entry.value.clone()))
}

/// The present mode this process will ask for. `auto` is MAILBOX for latency:
/// FIFO queues presents against the display clock and the mouse feels floaty
/// (ADR-044). Decided once, because changing it needs a new swapchain, which the
/// engine controls.
fn present_mode_choice() -> PresentModeChoice {
    static CHOICE: OnceLock<PresentModeChoice> = OnceLock::new();
    *CHOICE.get_or_init(|| {
        let (choice, source) = resolve_present_mode(std::env::var(PRESENT_MODE_ENV).ok(), present_mode_from_flags());
        tracing::info!(target: "vulkan", "present mode setting is {source}");
        choice
    })
}

/// What the driver supports for this surface, or `None` if the query failed, in
/// which case the engine's present mode is left alone rather than guessed.
fn supported_present_modes(surface: u64) -> Option<Vec<i32>> {
    let h = host()?;
    let instance = HOST_INSTANCE.load(std::sync::atomic::Ordering::Relaxed);
    let physical_device = PHYSICAL_DEVICE.load(std::sync::atomic::Ordering::Relaxed);
    if instance == 0 || physical_device == 0 {
        return None;
    }
    // SAFETY: `instance` is the real host `VkInstance` this shim created, and
    // the name is the WSI extension's own documented export.
    let f = unsafe {
        (h.get_instance_proc_addr)(instance as *mut c_void, c"vkGetPhysicalDeviceSurfacePresentModesKHR".as_ptr())
    };
    if f.is_null() {
        return None;
    }
    type Fn_ = extern "C" fn(*mut c_void, u64, *mut u32, *mut i32) -> i32;
    // SAFETY: resolved from the host loader for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };

    // The two-call idiom, the same one
    // `vk_enumerate_instance_extension_properties` runs against the host above.
    let mut count: u32 = 0;
    if f(physical_device as *mut c_void, surface, &mut count, std::ptr::null_mut()) != VK_SUCCESS {
        return None;
    }
    let mut modes = vec![0i32; count as usize];
    if count > 0 && f(physical_device as *mut c_void, surface, &mut count, modes.as_mut_ptr()) != VK_SUCCESS {
        return None;
    }
    modes.truncate(count as usize);
    Some(modes)
}

/// The surface's `(minImageCount, maxImageCount)`, max 0 meaning no limit.
/// `None` when the question cannot be asked.
fn surface_image_count_limits(surface: u64) -> Option<(u32, u32)> {
    surface_capabilities(surface).map(|c| (c.min_image_count, c.max_image_count))
}

/// The sRGB format with the same layout as a UNORM one, for the two the
/// engine has asked for a window swapchain in.
#[cfg(feature = "vr")]
fn srgb_twin(format: i32) -> Option<i32> {
    match format {
        37 => Some(43), // R8G8B8A8_UNORM -> R8G8B8A8_SRGB
        44 => Some(50), // B8G8R8A8_UNORM -> B8G8R8A8_SRGB
        _ => None,
    }
}

/// Whether the host offers `format` in `color_space` for `surface`.
#[cfg(feature = "vr")]
fn surface_supports(surface: u64, format: i32, color_space: i32) -> bool {
    let Some(h) = host() else { return false };
    let instance = HOST_INSTANCE.load(std::sync::atomic::Ordering::Relaxed);
    let physical_device = PHYSICAL_DEVICE.load(std::sync::atomic::Ordering::Relaxed);
    if instance == 0 || physical_device == 0 {
        return false;
    }
    // SAFETY: `instance` is the real host `VkInstance` this shim created, and
    // the name is the WSI extension's own documented export.
    let f = unsafe {
        (h.get_instance_proc_addr)(instance as *mut c_void, c"vkGetPhysicalDeviceSurfaceFormatsKHR".as_ptr())
    };
    if f.is_null() {
        return false;
    }
    type Fn_ = extern "C" fn(*mut c_void, u64, *mut u32, *mut [i32; 2]) -> i32;
    // SAFETY: resolved from the host loader for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    let mut n = 0u32;
    if f(physical_device as *mut c_void, surface, &mut n, std::ptr::null_mut()) != VK_SUCCESS {
        return false;
    }
    let mut formats = vec![[0i32; 2]; n as usize];
    if f(physical_device as *mut c_void, surface, &mut n, formats.as_mut_ptr()) != VK_SUCCESS {
        return false;
    }
    formats.iter().take(n as usize).any(|&[fmt, cs]| fmt == format && cs == color_space)
}

/// The host's own answer for `surface`, unpatched.
fn surface_capabilities(surface: u64) -> Option<VkSurfaceCapabilitiesKHR> {
    let h = host()?;
    let instance = HOST_INSTANCE.load(std::sync::atomic::Ordering::Relaxed);
    let physical_device = PHYSICAL_DEVICE.load(std::sync::atomic::Ordering::Relaxed);
    if instance == 0 || physical_device == 0 {
        return None;
    }
    // SAFETY: `instance` is the real host `VkInstance` this shim created, and
    // the name is the WSI extension's own documented export.
    let f = unsafe {
        (h.get_instance_proc_addr)(instance as *mut c_void, c"vkGetPhysicalDeviceSurfaceCapabilitiesKHR".as_ptr())
    };
    if f.is_null() {
        return None;
    }
    type Fn_ = extern "C" fn(*mut c_void, u64, *mut VkSurfaceCapabilitiesKHR) -> i32;
    // SAFETY: resolved from the host loader for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    let mut caps = VkSurfaceCapabilitiesKHR {
        min_image_count: 0,
        max_image_count: 0,
        current_extent: VkExtent2D { width: 0, height: 0 },
        min_image_extent: VkExtent2D { width: 0, height: 0 },
        max_image_extent: VkExtent2D { width: 0, height: 0 },
        max_image_array_layers: 0,
        supported_transforms: 0,
        current_transform: 0,
        supported_composite_alpha: 0,
        supported_usage_flags: 0,
    };
    if f(physical_device as *mut c_void, surface, &mut caps) != VK_SUCCESS {
        return None;
    }
    Some(caps)
}

static HOST_CREATE_SWAPCHAIN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// What the engine's `vkCreateSwapchainKHR` reaches: a wrapper around
/// [`vk_create_swapchain_inner`] that records what a capture needs in one place,
/// because capturing against a stale handle crashes the driver.
/// `vkDestroySwapchainKHR` is interposed only for the XR mirror.
extern "C" fn vk_create_swapchain_khr(
    device: *mut c_void,
    create_info: *const VkSwapchainCreateInfoKHR,
    allocator: *const c_void,
    swapchain_out: *mut u64,
) -> i32 {
    // In an OpenXR session the window mirror (`xr_mirror`) blits into this
    // swapchain, which needs `TRANSFER_DST`. Added only with an XR session
    // (`xrCreateSession` has preceded this in every run logged) and if the
    // surface allows it.
    #[cfg(feature = "vr")]
    let mut widened;
    #[cfg_attr(not(feature = "vr"), allow(unused_mut))]
    let mut create_info = create_info;
    #[cfg(feature = "vr")]
    // SAFETY: the caller's struct, read only; a null one is forwarded as is.
    if let Some(info) = unsafe { create_info.as_ref() } {
        let want = super::xr_mirror::USAGE_TRANSFER_DST;
        if super::xr_mirror::SESSION.load(std::sync::atomic::Ordering::Relaxed)
            && super::xr_mirror::enabled()
            && info.image_usage & want == 0
        {
            match surface_capabilities(info.surface) {
                Some(c) if c.supported_usage_flags & want != 0 => {
                    tracing::debug!(
                        target: "vulkan",
                        "window swapchain usage {:#x} -> {:#x} for the XR mirror",
                        info.image_usage,
                        info.image_usage | want
                    );
                    widened = *info;
                    widened.image_usage |= want;
                    // The left eye is the sRGB twin of the engine's UNORM request
                    // (`guest_xr::create_swapchain`), so a blit decodes it to
                    // linear. Only an sRGB window image encodes it again; a UNORM
                    // one shows crushed shadows.
                    if let Some(t) = srgb_twin(info.image_format)
                        .filter(|&t| surface_supports(info.surface, t, info.image_color_space))
                    {
                        tracing::debug!(
                            target: "vulkan",
                            "window swapchain format {} -> {t} for the XR mirror, to match \
                             the sRGB left eye",
                            info.image_format
                        );
                        widened.image_format = t;
                    }
                    create_info = &widened;
                }
                _ => tracing::warn!(
                    target: "vulkan",
                    "window swapchain usage {:#x} left alone: the surface does not \
                     allow a transfer into it, so the XR mirror cannot write it",
                    info.image_usage
                ),
            }
        }
    }
    // The XR mirror may have recreated the engine's window swapchain. The
    // engine still holds the retired handle, which may not be passed as
    // `oldSwapchain` again, so the mirror's current one stands in.
    #[cfg(feature = "vr")]
    let mut relinked;
    #[cfg(feature = "vr")]
    let mut replaced_mirror = 0;
    #[cfg(feature = "vr")]
    // SAFETY: the caller's struct, read only.
    if let Some(info) = unsafe { create_info.as_ref() } {
        if info.old_swapchain != 0 {
            if let Some(current) = mirror_swapchain_for_retired(info.old_swapchain) {
                relinked = *info;
                relinked.old_swapchain = current;
                replaced_mirror = current;
                create_info = &relinked;
            }
        }
    }
    let rc = vk_create_swapchain_inner(device, create_info, allocator, swapchain_out);
    report_create_failure("vkCreateSwapchainKHR", rc);
    #[cfg(feature = "vr")]
    if rc == VK_SUCCESS && replaced_mirror != 0 {
        vk_destroy_swapchain_khr(device, replaced_mirror, std::ptr::null());
        MIRROR_RESIZE.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
    if rc == VK_SUCCESS && !create_info.is_null() && !swapchain_out.is_null() {
        // SAFETY: both pointers are the caller's, checked for null, and the
        // driver has just reported success so `swapchain_out` is written.
        unsafe {
            let info = &*create_info;
            super::capture::DEVICE.store(device as usize, std::sync::atomic::Ordering::Relaxed);
            super::capture::note_swapchain(
                *swapchain_out,
                info.image_extent.width,
                info.image_extent.height,
                info.image_format as u32,
            );
            #[cfg(feature = "vr")]
            if super::xr_mirror::SESSION.load(std::sync::atomic::Ordering::Relaxed) {
                let mut kept = *info;
                kept.p_next = std::ptr::null();
                kept.old_swapchain = 0;
                if kept.image_sharing_mode != 0 {
                    // Concurrent sharing names queue families through a
                    // pointer the caller owns; the mirror does not recreate
                    // a swapchain it cannot describe.
                    kept.queue_family_index_count = 0;
                }
                kept.p_queue_family_indices = std::ptr::null();
                *WINDOW_SHAPE.lock().unwrap_or_else(|e| e.into_inner()) = Some(SendShape(kept));
            }
            #[cfg(feature = "vr")]
            super::xr_mirror::note_window_swapchain(
                device as u64,
                info.surface,
                *swapchain_out,
                info.image_extent.width,
                info.image_extent.height,
                info.image_format as u32,
                info.image_usage,
            );
        }
    }
    rc
}

#[cfg(feature = "vr")]
static HOST_DESTROY_SWAPCHAIN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// What to hand back for `vkDestroySwapchainKHR`: without the XR mirror the
/// driver's own entry point, so a null stays null.
#[cfg(not(feature = "vr"))]
fn destroy_swapchain_entry(host: *mut c_void) -> *mut c_void {
    host
}

#[cfg(feature = "vr")]
fn destroy_swapchain_entry(host: *mut c_void) -> *mut c_void {
    if host.is_null() || crate::profile::build() != crate::profile::Build::Quest {
        return host;
    }
    HOST_DESTROY_SWAPCHAIN.store(host as usize, std::sync::atomic::Ordering::Relaxed);
    vk_destroy_swapchain_khr as *const () as *mut c_void
}

/// `vkDestroySwapchainKHR`, unchanged, after the XR mirror has let go of the
/// swapchain: the mirror presents to the engine's swapchain from the XR
/// thread, and the engine may destroy it from another.
#[cfg(feature = "vr")]
extern "C" fn vk_destroy_swapchain_khr(device: *mut c_void, swapchain: u64, allocator: *const c_void) {
    super::xr_mirror::forget_swapchain(swapchain);
    let f = HOST_DESTROY_SWAPCHAIN.load(std::sync::atomic::Ordering::Relaxed);
    if f != 0 {
        // SAFETY: resolved from the host loader for exactly this name.
        let f: extern "C" fn(*mut c_void, u64, *const c_void) = unsafe { std::mem::transmute(f) };
        f(device, swapchain, allocator);
    }
}

/// The engine's window swapchain create info, as last created in an XR
/// session: what the mirror recreates from when the window is resized.
#[cfg(feature = "vr")]
struct SendShape(VkSwapchainCreateInfoKHR);
// SAFETY: its pointers are nulled before it is stored.
#[cfg(feature = "vr")]
unsafe impl Send for SendShape {}
#[cfg(feature = "vr")]
static WINDOW_SHAPE: std::sync::Mutex<Option<SendShape>> = std::sync::Mutex::new(None);

/// `(the engine's retired handle, the mirror's current swapchain)` once the
/// mirror has resized the window swapchain under the engine.
#[cfg(feature = "vr")]
static MIRROR_RESIZE: std::sync::Mutex<Option<(u64, u64)>> = std::sync::Mutex::new(None);

#[cfg(feature = "vr")]
fn mirror_swapchain_for_retired(old: u64) -> Option<u64> {
    let g = MIRROR_RESIZE.lock().unwrap_or_else(|e| e.into_inner());
    g.filter(|&(retired, _)| retired == old).map(|(_, current)| current)
}

/// Recreate the window swapchain at `width`x`height` for the XR mirror, because
/// an engine rendering to OpenXR never presents to its window and so never
/// learns it is out of date. The engine's create info is reused with only the
/// extent changed. Call without the mirror's lock held: the create reports back
/// to the mirror through [`vk_create_swapchain_khr`].
#[cfg(feature = "vr")]
pub(super) fn recreate_mirror_swapchain(device: u64, old: u64, width: u32, height: u32) -> Result<u64, String> {
    let Some(SendShape(mut info)) =
        WINDOW_SHAPE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|s| SendShape(s.0))
    else {
        return Err("no window swapchain create info to recreate from".into());
    };
    if info.image_sharing_mode != 0 {
        return Err("the window swapchain uses concurrent sharing".into());
    }
    if let Some(c) = surface_capabilities(info.surface) {
        info.image_extent = VkExtent2D {
            width: width.clamp(c.min_image_extent.width.max(1), c.max_image_extent.width.max(1)),
            height: height.clamp(c.min_image_extent.height.max(1), c.max_image_extent.height.max(1)),
        };
    } else {
        info.image_extent = VkExtent2D { width: width.max(1), height: height.max(1) };
    }
    info.old_swapchain = old;
    let mut out = 0u64;
    let rc = vk_create_swapchain_khr(device as *mut c_void, &info, std::ptr::null(), &mut out);
    if rc != VK_SUCCESS {
        return Err(format!("vkCreateSwapchainKHR returned {rc}"));
    }
    let mut g = MIRROR_RESIZE.lock().unwrap_or_else(|e| e.into_inner());
    match *g {
        // A second resize: the previous one was the mirror's own, retired now.
        Some((retired, previous)) if previous == old => {
            *g = Some((retired, out));
            drop(g);
            vk_destroy_swapchain_khr(device as *mut c_void, old, std::ptr::null());
        }
        _ => *g = Some((old, out)),
    }
    Ok(out)
}

/// The host's `vkGetDeviceProcAddr`, once anything has asked for it.
#[cfg(feature = "vr")]
pub(crate) fn device_proc_getter() -> Option<extern "C" fn(u64, *const c_char) -> *mut c_void> {
    let f = HOST_GET_DEVICE_PROC_ADDR.load(std::sync::atomic::Ordering::Relaxed);
    // SAFETY: resolved from the host loader for exactly this name.
    (f != 0).then(|| unsafe { std::mem::transmute::<usize, extern "C" fn(u64, *const c_char) -> *mut c_void>(f) })
}

/// An instance-level command from the host loader, against the real host
/// instance.
#[cfg(feature = "vr")]
pub(crate) fn instance_fn(name: &CStr) -> Option<*mut c_void> {
    let h = host()?;
    let mut inst = HOST_INSTANCE.load(std::sync::atomic::Ordering::Relaxed);
    if inst == 0 {
        inst = INSTANCE.load(std::sync::atomic::Ordering::Relaxed);
    }
    // SAFETY: the host getter, with a host instance, for a documented name.
    let p = unsafe { (h.get_instance_proc_addr)(inst as *mut c_void, name.as_ptr()) };
    (!p.is_null()).then_some(p)
}

/// `vkCreateSwapchainKHR` with `presentMode` substituted when the driver has
/// something better than what the engine asked for. This overrides a choice the
/// engine made, so the chosen mode is always logged and
/// `CORDIAL_PRESENT_MODE=off` forwards the engine's own. FIFO is the fallback on
/// every path, the one mode the specification guarantees.
///
/// Sober #2180 is this renderer crashing on the first render-target resize on
/// NVIDIA 535 and 550 only (`docs/analysis/nvidia-support.md`), so it says
/// nothing about #35 or #39; `CORDIAL_GRAPHICS=gles` is something for those
/// reporters to try, not an established mitigation.
extern "C" fn vk_create_swapchain_inner(
    device: *mut c_void,
    create_info: *const VkSwapchainCreateInfoKHR,
    allocator: *const c_void,
    swapchain_out: *mut u64,
) -> i32 {
    let f = HOST_CREATE_SWAPCHAIN.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    type Fn_ = extern "C" fn(*mut c_void, *const VkSwapchainCreateInfoKHR, *const c_void, *mut u64) -> i32;
    // SAFETY: resolved from the host loader for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };

    // SAFETY: `create_info` is the caller's own `VkSwapchainCreateInfoKHR`; a
    // null one is the caller's bug, forwarded so the host reports it on its own
    // terms rather than being masked here.
    let Some(info) = (unsafe { create_info.as_ref() }) else {
        return f(device, create_info, allocator, swapchain_out);
    };
    // One line per swapchain: with a clipped or letterboxed client, the size it
    // was built at is the first thing to know.
    tracing::info!(
        target: "vulkan",
        "vkCreateSwapchainKHR extent {}x{}, minImageCount {} (old swapchain {})",
        info.image_extent.width,
        info.image_extent.height,
        info.min_image_count,
        if info.old_swapchain == 0 { "none" } else { "recreated" },
    );
    let asked = info.present_mode;

    let PresentModeChoice::Prefer(preferences) = present_mode_choice() else {
        tracing::info!(
            target: "vulkan",
            "swapchain present mode {} (the engine's own choice; \
             CORDIAL_PRESENT_MODE=off)",
            present_mode_name(asked)
        );
        return f(device, create_info, allocator, swapchain_out);
    };

    let Some(supported) = supported_present_modes(info.surface) else {
        tracing::info!(
            target: "vulkan",
            "swapchain present mode {} (could not ask the driver what it \
             supports, so the engine's own choice stands)",
            present_mode_name(asked)
        );
        return f(device, create_info, allocator, swapchain_out);
    };
    let advertised: Vec<&str> = supported.iter().map(|&m| present_mode_name(m)).collect();

    let chosen = preferences.iter().copied().find(|m| supported.contains(m)).unwrap_or(asked);
    if chosen == asked {
        tracing::info!(
            target: "vulkan",
            "swapchain present mode {} (unchanged; driver offers {})",
            present_mode_name(asked),
            advertised.join(", ")
        );
        return f(device, create_info, allocator, swapchain_out);
    }

    tracing::info!(
        target: "vulkan",
        "swapchain present mode {} -> {} (driver offers {})",
        present_mode_name(asked),
        present_mode_name(chosen),
        advertised.join(", ")
    );
    // FIFO works with two images, but MAILBOX and IMMEDIATE replace the pending
    // one, and with two the renderer stalls in `vkAcquireNextImageKHR`. Raised
    // to 3, never lowered, within `maxImageCount` (0 means no limit). The engine
    // has asked for 3 or 4 so far.
    let mut images = info.min_image_count;
    if !matches!(chosen, VK_PRESENT_MODE_FIFO_KHR | VK_PRESENT_MODE_FIFO_RELAXED_KHR) && images < 3 {
        match surface_image_count_limits(info.surface) {
            Some((_, max)) if max != 0 && max < 3 => tracing::debug!(
                target: "vulkan",
                "minImageCount stays {images}; {} wants three and the driver \
                 caps this surface at {max}",
                present_mode_name(chosen),
            ),
            Some(_) => {
                tracing::debug!(
                    target: "vulkan",
                    "minImageCount {images} -> 3 (a replacement mode needs a \
                     spare image; two would stall the renderer on the refresh {} exists to skip)",
                    present_mode_name(chosen),
                );
                images = 3;
            }
            None => tracing::debug!(
                target: "vulkan",
                "minImageCount stays {images}; could not ask the driver how \
                 many images this surface allows"
            ),
        }
    }
    let patched = VkSwapchainCreateInfoKHR { present_mode: chosen, min_image_count: images, ..*info };
    // SAFETY: `patched` differs from the caller's struct in two scalar fields
    // and matches the host's layout; its pointers are the caller's own and
    // outlive this call.
    f(device, &patched, allocator, swapchain_out)
}

// ------------------------------------------------------------------- NVIDIA
//
// Everything below runs only for NVIDIA's `vendorID` (or under
// `CORDIAL_FORCE_GPU_VENDOR`). **None of it has run against a real NVIDIA
// driver.** See `cordial_host_core::nvidia`, `docs/analysis/nvidia-support.md`
// and ADR-046.

/// The host's `vkGetPhysicalDeviceProperties` result buffer. The struct is 824
/// bytes on 64-bit Linux; 1024 is headroom so the host can never write past it.
const PROPS_BUFFER_BYTES: usize = 1024;

/// What one physical device is, as the gate sees it.
#[derive(Clone)]
struct DeviceIdentity {
    name: String,
    vendor_id: u32,
    device_id: u32,
    gate: cordial_host_core::nvidia::Gate,
}

static DEVICE_IDENTITIES: std::sync::Mutex<Vec<(usize, DeviceIdentity)>> = std::sync::Mutex::new(Vec::new());

/// The override, read once.
fn gpu_vendor_override() -> Option<cordial_host_core::nvidia::VendorOverride> {
    static OVERRIDE: OnceLock<Option<cordial_host_core::nvidia::VendorOverride>> = OnceLock::new();
    *OVERRIDE.get_or_init(cordial_host_core::nvidia::override_from_env)
}

/// Ask the driver what `physical_device` is, once. `None` when it cannot be
/// asked, which callers treat as "not NVIDIA": a gate that could not be read must
/// not switch a workaround on.
fn device_identity(physical_device: *mut c_void) -> Option<DeviceIdentity> {
    if physical_device.is_null() {
        return None;
    }
    if let Ok(known) = DEVICE_IDENTITIES.lock() {
        if let Some((_, id)) = known.iter().find(|(pd, _)| *pd == physical_device as usize) {
            return Some(id.clone());
        }
    }
    let h = host()?;
    let instance = HOST_INSTANCE.load(std::sync::atomic::Ordering::Relaxed);
    if instance == 0 {
        return None;
    }
    // SAFETY: `instance` is the real host `VkInstance` this shim created and the
    // name is core Vulkan 1.0's own documented export.
    let f = unsafe { (h.get_instance_proc_addr)(instance as *mut c_void, c"vkGetPhysicalDeviceProperties".as_ptr()) };
    if f.is_null() {
        return None;
    }
    type Fn_ = extern "C" fn(*mut c_void, *mut u8);
    // SAFETY: resolved from the host loader for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    // `u64` elements so the buffer is 8-aligned, which the struct's `limits`
    // member wants; only its first 276 bytes are ever read back.
    let mut buffer = [0u64; PROPS_BUFFER_BYTES / 8];
    f(physical_device, buffer.as_mut_ptr() as *mut u8);
    let bytes: Vec<u8> = buffer.iter().flat_map(|w| w.to_ne_bytes()).collect();
    // The spec's C layout: apiVersion 0, driverVersion 4, vendorID 8, deviceID
    // 12, deviceType 16, deviceName 20..276.
    let word = |at: usize| u32::from_ne_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let driver_version = word(4);
    let vendor_id = word(8);
    let device_id = word(12);
    let name_bytes = &bytes[20..276];
    let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(name_bytes.len());
    let name = String::from_utf8_lossy(&name_bytes[..end]).into_owned();
    let identity = DeviceIdentity {
        name,
        vendor_id,
        device_id,
        gate: cordial_host_core::nvidia::gate(vendor_id, driver_version, gpu_vendor_override()),
    };
    if let Ok(mut known) = DEVICE_IDENTITIES.lock() {
        known.push((physical_device as usize, identity.clone()));
    }
    Some(identity)
}

/// `vendorID:deviceID`, for what is remembered about one card (ADR-049).
pub(super) fn card_id(physical_device: *mut c_void) -> Option<String> {
    device_identity(physical_device).map(|id| format!("{:04x}:{:04x}", id.vendor_id, id.device_id))
}

/// Whether this physical device is one the NVIDIA behaviours apply to.
fn is_nvidia_device(physical_device: *mut c_void) -> bool {
    device_identity(physical_device).is_some_and(|id| id.gate.nvidia())
}

/// Log which device the engine renders on, for every vendor, and warn about a
/// driver reported to crash it. The launcher's crash page reads this line.
/// Called from [`vk_create_device`], so it is the device actually used.
fn announce_physical_device(physical_device: *mut c_void) {
    let Some(id) = device_identity(physical_device) else { return };
    tracing::info!(
        target: "vulkan",
        "{}",
        cordial_host_core::nvidia::identity_line(&id.name, id.vendor_id, id.device_id, &id.gate)
    );
    if id.gate.nvidia() {
        if let Some(text) = cordial_host_core::nvidia::driver_advisory(id.gate.driver.major) {
            tracing::warn!(target: "vulkan", "{} {text}", cordial_host_core::nvidia::ADVISORY_MARKER);
        }
        if let Some(host) = cordial_host_core::nvidia::host_driver_version() {
            tracing::info!(target: "vulkan", "NVIDIA kernel module {host}");
        }
    }
}

static HOST_GET_PRESENT_MODES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// How many more calls `CORDIAL_TEST_FAIL_PRESENT_MODES` will fail.
fn injected_failures_left() -> &'static std::sync::atomic::AtomicU32 {
    static LEFT: OnceLock<std::sync::atomic::AtomicU32> = OnceLock::new();
    LEFT.get_or_init(|| {
        let n = std::env::var(cordial_host_core::nvidia::FAIL_PRESENT_MODES_ENV)
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);
        std::sync::atomic::AtomicU32::new(n)
    })
}

/// `vkGetPhysicalDeviceSurfacePresentModesKHR`, retried on NVIDIA if it fails
/// the way hybrid laptops under Wayland have been reported to: `VK_ERROR_UNKNOWN`
/// on the first launch of a boot, fatal to the engine, cured by using the GPU
/// once. **`INFERRED` that a pause and a second ask helps.** See
/// [`cordial_host_core::nvidia::retry`].
extern "C" fn vk_get_physical_device_surface_present_modes_khr(
    physical_device: *mut c_void,
    surface: u64,
    count: *mut u32,
    modes: *mut i32,
) -> i32 {
    let f = HOST_GET_PRESENT_MODES.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    type Fn_ = extern "C" fn(*mut c_void, u64, *mut u32, *mut i32) -> i32;
    // SAFETY: resolved from the host loader for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    if !is_nvidia_device(physical_device) {
        return f(physical_device, surface, count, modes);
    }
    static ARMED: std::sync::Once = std::sync::Once::new();
    ARMED.call_once(|| {
        tracing::info!(target: "vulkan", "NVIDIA device: present-mode queries will be retried if the driver refuses them")
    });
    let injected = injected_failures_left();
    let result = cordial_host_core::nvidia::retry(
        || {
            // Test-only: fail the call while the counter lasts. `fetch_update` is
            // renamed `try_update` from Rust 1.95; the old name builds everywhere.
            #[allow(deprecated)]
            let took = injected.fetch_update(
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
                |n| n.checked_sub(1),
            );
            if took.is_ok() {
                -13
            } else {
                f(physical_device, surface, count, modes)
            }
        },
        |ms| std::thread::sleep(std::time::Duration::from_millis(ms)),
        cordial_host_core::nvidia::retryable_present_modes_error,
    );
    if result.attempts > 1 {
        tracing::warn!(
            target: "vulkan",
            "NVIDIA present-modes query took {} attempts and ended at {}",
            result.attempts, result.rc
        );
    }
    if cordial_host_core::nvidia::retryable_present_modes_error(result.rc) {
        tracing::warn!(
            target: "vulkan",
            "{} (last result {}); the engine will report it",
            cordial_host_core::nvidia::PRESENT_MODES_GAVE_UP_MARKER,
            result.rc
        );
    }
    result.rc
}

static HOST_GET_SURFACE_CAPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `currentExtent` of `0xFFFFFFFF` in both dimensions is Wayland's documented
/// "the swapchain decides the size": the surface has none of its own.
const VK_WHOLE_SIZE_UNDEFINED_EXTENT: u32 = 0xFFFF_FFFF;

/// How long a raw extent must be still before [`settle_resize_extent`] hands it
/// to the engine. A fullscreen transition has logged steps 48 ms apart (issue
/// #39), so 120 ms collapses the tail of a resize to one. `INFERRED`, not run
/// live against it. This is about rebuild cost, not #39's crash (see
/// [`vk_acquire_next_image_khr`]).
const RESIZE_SETTLE: std::time::Duration = std::time::Duration::from_millis(120);

/// The longest a changing extent is held back since the previous commit, or a
/// drag, which sends a new size every frame, would never commit under
/// [`RESIZE_SETTLE`]. 100 ms is about ten rebuilds a second and above the 48 ms
/// animation steps; below about 50 ms it limits nothing. A judgement, not a
/// measurement.
/// `CORDIAL_RESIZE_MAX_LAG_MS` overrides it.
const RESIZE_MAX_LAG: std::time::Duration = std::time::Duration::from_millis(100);

/// [`RESIZE_MAX_LAG`], or `CORDIAL_RESIZE_MAX_LAG_MS` if set, read once.
fn resize_max_lag() -> std::time::Duration {
    static LAG: OnceLock<std::time::Duration> = OnceLock::new();
    *LAG.get_or_init(|| {
        std::env::var("CORDIAL_RESIZE_MAX_LAG_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(std::time::Duration::from_millis)
            .unwrap_or(RESIZE_MAX_LAG)
    })
}

/// State for [`settle_resize_extent`]: the extent last handed to the engine
/// and when, the most recent raw extent observed, and when that raw extent
/// was first seen.
#[derive(Clone, Copy)]
struct ResizeSettleState {
    committed: (u32, u32),
    committed_at: std::time::Instant,
    pending: (u32, u32),
    pending_since: std::time::Instant,
}

/// The throttle state behind [`vk_get_physical_device_surface_capabilities_khr`].
/// `None` until the first call, so the very first extent this process ever
/// reports needs no settling.
static RESIZE_SETTLE_STATE: std::sync::Mutex<Option<ResizeSettleState>> = std::sync::Mutex::new(None);

/// Rate-limit the extents handed to the engine: one per settled size, and one
/// per `max_lag` while it keeps changing. A pure step so it is testable; the
/// caller owns the state ([`RESIZE_SETTLE_STATE`]).
///
/// The reported extent takes the newest one once it has been still for
/// [`RESIZE_SETTLE`] or `max_lag` has passed, so it always ends on the final size
/// and never reports one the window did not have. It only advances when the
/// engine asks for the surface capabilities.
fn settle_resize_extent(
    state: Option<ResizeSettleState>,
    raw: (u32, u32),
    now: std::time::Instant,
    max_lag: std::time::Duration,
) -> ((u32, u32), ResizeSettleState) {
    let mut state =
        state.unwrap_or(ResizeSettleState { committed: raw, committed_at: now, pending: raw, pending_since: now });
    if raw != state.pending {
        state.pending = raw;
        state.pending_since = now;
    }
    if state.pending != state.committed
        && (now.duration_since(state.pending_since) >= RESIZE_SETTLE
            || now.duration_since(state.committed_at) >= max_lag)
    {
        state.committed = state.pending;
        state.committed_at = now;
    }
    (state.committed, state)
}

/// The host's real `vkGetPhysicalDeviceFormatProperties`, resolved once.
static HOST_GET_FORMAT_PROPS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `CORDIAL_MASK_MOBILE_TEXTURE_FORMATS=1`, read once and cached. See
/// [`vk_get_physical_device_format_properties`] for what this is for and why
/// it defaults off.
fn mask_mobile_texture_formats() -> bool {
    static MASK: OnceLock<bool> = OnceLock::new();
    *MASK.get_or_init(|| std::env::var_os("CORDIAL_MASK_MOBILE_TEXTURE_FORMATS").is_some())
}

/// Laid out exactly as the Vulkan specification defines it — see the module
/// doc's note on why interposing rather than reimplementing is right for a
/// struct whose ABI does not differ between Android and desktop Linux.
#[repr(C)]
struct VkFormatProperties {
    linear_tiling_features: u32,
    optimal_tiling_features: u32,
    buffer_features: u32,
}

/// Which compressed family a `VkFormat` belongs to, for the report
/// (docs/analysis/mocktail-backlog.md).
fn format_family(format: u32) -> &'static str {
    // Core 1.0 enumerants from `vulkan_core.h`: BC1 to BC7 are 131..=146, ETC2
    // and EAC 147..=156, ASTC 157..=184. ASTC HDR (extension numbers) is "other".
    match format {
        131..=146 => "bc",
        147..=156 => "etc2",
        157..=184 => "astc",
        _ => "other",
    }
}

/// Observes what the engine asks about compressed texture formats, and only with
/// `CORDIAL_MASK_MOBILE_TEXTURE_FORMATS=1` reports ETC2 and ASTC as unsupported.
/// The mask stands in for hardware this project lacks (ADR-042,
/// `docs/analysis/nvidia-texture-manager2.md`). `CORDIAL_ANDROID_TRACE=1` prints
/// every call and `CORDIAL_COUNT_GL=1` the totals.
extern "C" fn vk_get_physical_device_format_properties(
    physical_device: *mut c_void,
    format: u32,
    out: *mut VkFormatProperties,
) {
    let f = HOST_GET_FORMAT_PROPS.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        return;
    }
    type Fn_ = extern "C" fn(*mut c_void, u32, *mut VkFormatProperties);
    // SAFETY: resolved from the host loader for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    f(physical_device, format, out);
    let raw: extern "C" fn(*mut c_void, u32, *mut c_void) = unsafe { std::mem::transmute(f) };
    super::vulkan_etc::patch_format_properties(physical_device, format, out as *mut c_void, raw);

    let family = format_family(format);
    if (family == "etc2" || family == "astc") && mask_mobile_texture_formats() {
        // SAFETY: `out` is the caller's out-parameter; the host call above
        // has just written a complete `VkFormatProperties` into it, and this
        // function has exclusive access to it for the remainder of the call.
        let props = unsafe { &mut *out };
        props.linear_tiling_features = 0;
        props.optimal_tiling_features = 0;
        props.buffer_features = 0;
        crate::android::trace(format_args!(
            "vkGetPhysicalDeviceFormatProperties(format={format}, family={family}): \
             MASKED to unsupported (CORDIAL_MASK_MOBILE_TEXTURE_FORMATS=1)"
        ));
    }
    match family {
        "etc2" => super::glcount::FORMAT_QUERY_ETC2.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        "astc" => super::glcount::FORMAT_QUERY_ASTC.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        "bc" => super::glcount::FORMAT_QUERY_BC.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        _ => super::glcount::FORMAT_QUERY_OTHER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    };
    // SAFETY: the host call above returns `void`, so it has always written a
    // complete `VkFormatProperties` to `out`.
    let props = unsafe { &*out };
    let unsupported = props.optimal_tiling_features == 0 && props.linear_tiling_features == 0;
    if unsupported {
        super::glcount::FORMAT_QUERY_UNSUPPORTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    if family != "other" || unsupported {
        crate::android::trace(format_args!(
            "vkGetPhysicalDeviceFormatProperties(format={format}, family={family}): \
             linearTiling=0x{:x} optimalTiling=0x{:x} buffer=0x{:x}{}",
            props.linear_tiling_features,
            props.optimal_tiling_features,
            props.buffer_features,
            if unsupported { " UNSUPPORTED" } else { "" },
        ));
    }
}

/// The host's real `vkCreateShaderModule`, resolved once. Fetched through
/// either `vkGetInstanceProcAddr` or `vkGetDeviceProcAddr`, whichever the
/// engine asks first — see the two call sites above.
static HOST_CREATE_SHADER_MODULE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Whether the engine's device needs [`without_relaxed_precision`]. One slot, as
/// for [`PHYSICAL_DEVICE`].
static STRIP_RELAXED_PRECISION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `VkShaderModuleCreateInfo`, laid out as the specification defines it.
#[repr(C)]
#[derive(Clone, Copy)]
struct VkShaderModuleCreateInfo {
    s_type: i32,
    p_next: *const c_void,
    flags: u32,
    code_size: usize,
    p_code: *const u32,
}

/// A copy of the shader for a driver that crashes on `RelaxedPrecision`
/// ([`cordial_host_core::nvidia::relaxed_precision_crashes`], ADR-046). The
/// `Vec` owns the code the returned structure points at. `None` leaves the
/// engine's own to be passed on.
fn without_relaxed_precision(create_info: *const c_void) -> Option<(VkShaderModuleCreateInfo, Vec<u32>)> {
    // SAFETY: the caller passes a valid `VkShaderModuleCreateInfo` or null.
    let info = unsafe { (create_info as *const VkShaderModuleCreateInfo).as_ref() }?;
    if info.p_code.is_null() || !info.p_code.is_aligned() || info.code_size % 4 != 0 {
        return None;
    }
    // SAFETY: `code_size` bytes at `p_code` are the caller's to promise, and the
    // alignment `u32` needs was checked above.
    let code = unsafe { std::slice::from_raw_parts(info.p_code, info.code_size / 4) };
    let (code, removed) = cordial_host_core::nvidia::strip_relaxed_precision(code)?;
    // Once, at the first shader: it is there to prove this ran, and the crash it
    // works around leaves no later moment to print a total.
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            target: "vulkan",
            "removing RelaxedPrecision from shaders, which this NVIDIA driver crashes on \
             ({removed} in the first one); CORDIAL_KEEP_RELAXED_PRECISION=1 turns this off"
        );
    });
    Some((VkShaderModuleCreateInfo { code_size: code.len() * 4, p_code: code.as_ptr(), ..*info }, code))
}

/// Counted, and altered only for a driver that crashes on what the engine sends:
/// see [`without_relaxed_precision`].
extern "C" fn vk_create_shader_module(
    device: *mut c_void,
    create_info: *const c_void,
    allocator: *const c_void,
    out: *mut u64,
) -> i32 {
    let f = HOST_CREATE_SHADER_MODULE.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    type Fn_ = extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut u64) -> i32;
    // SAFETY: resolved from the host loader for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    let stripped = STRIP_RELAXED_PRECISION
        .load(std::sync::atomic::Ordering::Relaxed)
        .then(|| without_relaxed_precision(create_info))
        .flatten();
    let info = stripped.as_ref().map_or(create_info, |(info, _code)| info as *const _ as *const c_void);
    let rc = f(device, info, allocator, out);
    if rc == VK_SUCCESS {
        super::glcount::CREATE_SHADER_MODULE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    rc
}

/// `vkGetPhysicalDeviceSurfaceCapabilitiesKHR`, patched on Wayland only. Mesa
/// reports `currentExtent` as `0xFFFFFFFF` there, and the engine, written for
/// Android where there is always a real size, never creates a swapchain and the
/// window stays blank (`docs/analysis/log-window-graphics.md`). Cordial reports
/// its own window's size instead. (A similar `Invalid currentExtent` line on X11
/// is a harmless periodic check.)
extern "C" fn vk_get_physical_device_surface_capabilities_khr(
    physical_device: *mut c_void,
    surface: *mut c_void,
    out: *mut VkSurfaceCapabilitiesKHR,
) -> i32 {
    let f = HOST_GET_SURFACE_CAPS.load(std::sync::atomic::Ordering::Relaxed);
    if f == 0 {
        return VK_ERROR_INITIALIZATION_FAILED;
    }
    type Fn_ = extern "C" fn(*mut c_void, *mut c_void, *mut VkSurfaceCapabilitiesKHR) -> i32;
    // SAFETY: resolved from the host loader for exactly this name.
    let f: Fn_ = unsafe { std::mem::transmute(f) };
    let rc = f(physical_device, surface, out);
    if rc != VK_SUCCESS || crate::android::backend() != crate::android::Backend::Wayland {
        return rc;
    }
    // SAFETY: `out` is the caller's out-parameter and on `VK_SUCCESS` Mesa has
    // written a complete `VkSurfaceCapabilitiesKHR` of this layout.
    let Some(caps) = (unsafe { out.as_mut() }) else {
        return rc;
    };
    if caps.current_extent.width == VK_WHOLE_SIZE_UNDEFINED_EXTENT
        && caps.current_extent.height == VK_WHOLE_SIZE_UNDEFINED_EXTENT
    {
        if let Some(w) = crate::android::wayland::current() {
            let (width, height, _) = w.geometry();
            // `CORDIAL_INSTR=1`: log the extent the swapchain is built from. If it
            // disagrees with the window after a fullscreen toggle, the content is
            // offset (issue #7).
            static INSTR: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            if *INSTR.get_or_init(|| std::env::var_os("CORDIAL_INSTR").is_some()) {
                tracing::info!(target: "instr", "surface_caps currentExtent <- geometry() {width}x{height}");
            }
            // Clamped into the advertised range, so the substitution cannot
            // return an out-of-range extent.
            let clamp = |v: i32, lo: u32, hi: u32| (v.max(0) as u32).clamp(lo, hi);
            let raw = (
                clamp(width, caps.min_image_extent.width, caps.max_image_extent.width),
                clamp(height, caps.min_image_extent.height, caps.max_image_extent.height),
            );
            // Throttled, see `settle_resize_extent` (issue #39).
            let settled = {
                let mut guard = RESIZE_SETTLE_STATE.lock().unwrap();
                let (reported, next) = settle_resize_extent(*guard, raw, std::time::Instant::now(), resize_max_lag());
                *guard = Some(next);
                reported
            };
            caps.current_extent.width = settled.0;
            caps.current_extent.height = settled.1;
            crate::android::trace(format_args!(
                "wayland: vkGetPhysicalDeviceSurfaceCapabilitiesKHR currentExtent was undefined \
                 (0xFFFFFFFF), reporting the window's own {}x{} (raw {}x{})",
                caps.current_extent.width, caps.current_extent.height, raw.0, raw.1,
            ));
            // Logged once per change: on Wayland this is the only source of the
            // surface size, and a per-call line would be unreadable.
            let packed = ((caps.current_extent.width as u64) << 32) | caps.current_extent.height as u64;
            static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            if LAST.swap(packed, std::sync::atomic::Ordering::Relaxed) != packed {
                tracing::debug!(
                    target: "vulkan",
                    "reporting surface extent {}x{} to the engine",
                    caps.current_extent.width, caps.current_extent.height,
                );
            }
        }
    }
    rc
}

extern "C" fn vk_create_instance(
    create_info: *const VkInstanceCreateInfo,
    allocator: *const c_void,
    instance_out: *mut *mut c_void,
) -> i32 {
    let Some(h) = host() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    let Some(info) = (unsafe { create_info.as_ref() }) else {
        // SAFETY: `create_info` is caller-supplied; a null pointer here is the
        // caller's bug, not this shim's — hand it to the host unchanged and let
        // it report `VK_ERROR_INITIALIZATION_FAILED` on its own terms.
        return unsafe { (h.create_instance)(create_info, allocator, instance_out) };
    };

    let count = info.enabled_extension_count as usize;
    // SAFETY: `count` and `pp_enabled_extension_names` are the caller's own
    // paired length and pointer, per the Vulkan struct contract.
    let names: &[*const c_char] = if count == 0 || info.pp_enabled_extension_names.is_null() {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(info.pp_enabled_extension_names, count) }
    };

    // `VK_KHR_android_surface` exists only in what Roblox sees, so rewrite it to
    // the backend's real extension before the host sees it. Everything else
    // passes through, and a host rejecting an extension it lacks is correct.
    let real_name = real_surface_extension_name();
    let mut swapped = false;
    let rewritten: Vec<*const c_char> = names
        .iter()
        .map(|&p| {
            if !p.is_null() && unsafe { CStr::from_ptr(p) }.to_bytes() == b"VK_KHR_android_surface" {
                swapped = true;
                real_name.as_ptr()
            } else {
                p
            }
        })
        .collect();

    crate::android::trace(format_args!(
        "vkCreateInstance: {count} extension(s) requested, VK_KHR_android_surface -> {}: {swapped}",
        real_name.to_string_lossy()
    ));

    let patched = VkInstanceCreateInfo {
        pp_enabled_extension_names: if rewritten.is_empty() {
            info.pp_enabled_extension_names
        } else {
            rewritten.as_ptr()
        },
        ..*info
    };
    // SAFETY: `patched` matches the host's `VkInstanceCreateInfo` layout exactly
    // (see the module doc); `rewritten` outlives this call.
    let rc = unsafe { (h.create_instance)(&patched, allocator, instance_out) };

    // Kept because instance-level commands cannot be reached without it:
    // `vkGetInstanceProcAddr(NULL, ...)` only answers for the three global
    // commands, and `supported_present_modes` needs one that is not among them.
    if rc == VK_SUCCESS {
        // SAFETY: `vkCreateInstance` returning `VK_SUCCESS` is its own contract
        // that it wrote a valid handle through `instance_out`.
        if let Some(&instance) = unsafe { instance_out.as_ref() } {
            HOST_INSTANCE.store(instance as usize, std::sync::atomic::Ordering::Relaxed);
        }
    }
    rc
}

extern "C" fn vk_enumerate_instance_extension_properties(
    layer_name: *const c_char,
    property_count: *mut u32,
    properties: *mut VkExtensionProperties,
) -> i32 {
    let Some(h) = host() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    if property_count.is_null() {
        return VK_ERROR_INITIALIZATION_FAILED;
    }

    // The two-call idiom, run once against the host to build the real list.
    let mut host_count: u32 = 0;
    // SAFETY: `layer_name` is the caller's own pointer, forwarded unchanged;
    // `host_count` is a valid local out-parameter.
    let rc = unsafe { (h.enumerate_instance_extension_properties)(layer_name, &mut host_count, std::ptr::null_mut()) };
    if rc != VK_SUCCESS {
        return rc;
    }
    let mut combined = vec![VkExtensionProperties::zeroed(); host_count as usize];
    if host_count > 0 {
        // SAFETY: `combined` has exactly `host_count` elements, matching the
        // count this same call just reported.
        let rc =
            unsafe { (h.enumerate_instance_extension_properties)(layer_name, &mut host_count, combined.as_mut_ptr()) };
        if rc != VK_SUCCESS {
            return rc;
        }
        combined.truncate(host_count as usize);
    }

    // Advertise `VK_KHR_android_surface`, the only surface extension Roblox asks
    // for, when the host has the one it stands for. A layer's list (`layer_name`
    // non-null) is left as reported.
    let real_name = real_surface_extension_name();
    let has_real = combined.iter().any(|p| p.name_matches(real_name.to_bytes()));
    let has_android = combined.iter().any(|p| p.name_matches(b"VK_KHR_android_surface"));
    if layer_name.is_null() && has_real && !has_android {
        combined.push(VkExtensionProperties::named("VK_KHR_android_surface", ANDROID_SURFACE_SPEC_VERSION));
        crate::android::trace(format_args!(
            "vkEnumerateInstanceExtensionProperties: advertising VK_KHR_android_surface (backing {})",
            real_name.to_string_lossy()
        ));
    }

    let combined_count = combined.len() as u32;
    if properties.is_null() {
        // SAFETY: caller-supplied out-parameter, per the Vulkan two-call idiom.
        unsafe { *property_count = combined_count };
        return VK_SUCCESS;
    }

    // SAFETY: the caller sets `*property_count` to the capacity of `properties`
    // before this call, per the Vulkan two-call idiom.
    let requested = unsafe { *property_count };
    let to_copy = requested.min(combined_count);
    // SAFETY: `properties` has room for at least `requested` entries per the
    // caller's own contract; `to_copy` is bounded by both that and `combined`'s
    // real length.
    unsafe {
        std::ptr::copy_nonoverlapping(combined.as_ptr(), properties, to_copy as usize);
        *property_count = to_copy;
    }
    if to_copy < combined_count {
        VK_INCOMPLETE
    } else {
        VK_SUCCESS
    }
}

/// `vkCreateAndroidSurfaceKHR`, answered with the Xlib or Wayland call for
/// [`crate::android::backend`]. The `ANativeWindow*` in `pCreateInfo` is not
/// read, since there is one window and the handles come from its singleton.
extern "C" fn vk_create_android_surface_khr(
    instance: *mut c_void,
    create_info: *const VkAndroidSurfaceCreateInfoKHR,
    allocator: *const c_void,
    surface_out: *mut *mut c_void,
) -> i32 {
    let _ = create_info;
    let Some(h) = host() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };

    match crate::android::backend() {
        crate::android::Backend::Wayland => {
            let Some(win) = crate::android::wayland::current() else {
                return VK_ERROR_INITIALIZATION_FAILED;
            };
            // SAFETY: `instance` is a real host `VkInstance` by the time the
            // engine can reach this call, and the name is Mesa's own
            // documented export.
            let f = unsafe { (h.get_instance_proc_addr)(instance, c"vkCreateWaylandSurfaceKHR".as_ptr()) };
            if f.is_null() {
                return VK_ERROR_EXTENSION_NOT_PRESENT;
            }
            type Fn_ = unsafe extern "C" fn(
                *mut c_void,
                *const VkWaylandSurfaceCreateInfoKHR,
                *const c_void,
                *mut *mut c_void,
            ) -> i32;
            // SAFETY: resolved from the host for exactly this name.
            let f: Fn_ = unsafe { std::mem::transmute(f) };
            let wayland_info = VkWaylandSurfaceCreateInfoKHR {
                s_type: VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR,
                p_next: std::ptr::null(),
                flags: 0,
                display: win.wl_display(),
                surface: win.wl_surface(),
            };
            crate::android::trace(format_args!("vkCreateAndroidSurfaceKHR -> vkCreateWaylandSurfaceKHR"));
            // SAFETY: `wayland_info` matches Mesa's
            // `VkWaylandSurfaceCreateInfoKHR` layout; the other arguments are the
            // caller's, unchanged.
            unsafe { f(instance, &wayland_info, allocator, surface_out) }
        }
        crate::android::Backend::X11 => {
            let Some(win) = crate::android::window::current() else {
                return VK_ERROR_INITIALIZATION_FAILED;
            };
            // SAFETY: as above.
            let f = unsafe { (h.get_instance_proc_addr)(instance, c"vkCreateXlibSurfaceKHR".as_ptr()) };
            if f.is_null() {
                return VK_ERROR_EXTENSION_NOT_PRESENT;
            }
            type Fn_ = unsafe extern "C" fn(
                *mut c_void,
                *const VkXlibSurfaceCreateInfoKHR,
                *const c_void,
                *mut *mut c_void,
            ) -> i32;
            // SAFETY: resolved from the host for exactly this name.
            let f: Fn_ = unsafe { std::mem::transmute(f) };
            let xlib_info = VkXlibSurfaceCreateInfoKHR {
                s_type: VK_STRUCTURE_TYPE_XLIB_SURFACE_CREATE_INFO_KHR,
                p_next: std::ptr::null(),
                flags: 0,
                dpy: win.egl_native_display(),
                window: win.egl_native_window(),
            };
            crate::android::trace(format_args!("vkCreateAndroidSurfaceKHR -> vkCreateXlibSurfaceKHR"));
            // SAFETY: `xlib_info` matches Mesa's `VkXlibSurfaceCreateInfoKHR`
            // layout; the other arguments are the caller's, unchanged.
            unsafe { f(instance, &xlib_info, allocator, surface_out) }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What nothing-set resolves to. Named rather than spelled out at each
    /// use, because the whole point of these tests is that the fallback is one
    /// decision made in one place.
    const DEFAULT: PresentModeChoice = PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR]);

    fn resolved(env: Option<&str>, flag: Option<(&str, &str)>) -> PresentModeChoice {
        resolve_present_mode(env.map(str::to_string), flag.map(|(s, v)| (s.to_string(), v.to_string()))).0
    }

    #[test]
    fn suboptimal_acquire_is_the_only_result_normalized_for_roblox() {
        assert_eq!(normalize_acquire_result(VK_SUBOPTIMAL_KHR), VK_SUCCESS);
        assert_eq!(normalize_acquire_result(VK_SUCCESS), VK_SUCCESS);
        assert_eq!(normalize_acquire_result(VK_ERROR_OUT_OF_DATE_KHR), VK_ERROR_OUT_OF_DATE_KHR);
        assert_eq!(normalize_acquire_result(VK_ERROR_INITIALIZATION_FAILED), VK_ERROR_INITIALIZATION_FAILED);
    }

    #[test]
    fn a_create_failure_is_reported_at_powers_of_ten_for_each_code() {
        // A name of its own, because the counts are the process's.
        let due = |rc| create_failure_due("vkCreateTest", rc);
        assert_eq!(due(VK_SUCCESS), None);
        let said: Vec<u64> = (0..20).filter_map(|_| due(VK_ERROR_INITIALIZATION_FAILED)).collect();
        assert_eq!(said, [1, 10]);
        assert_eq!(due(-4), Some(1), "a new code is not hidden by the old one's count");
    }

    /// MAILBOX by default, for latency: FIFO made the cursor lag (ADR-044). The
    /// power cost is unmeasured.
    #[test]
    fn nothing_set_is_mailbox_because_fifo_measured_floaty() {
        assert_eq!(resolved(None, None), DEFAULT);
        assert_eq!(resolved(Some(""), None), DEFAULT);
        assert_eq!(
            resolved(None, None),
            PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR]),
            "spelled out once, so a change to DEFAULT cannot make this test agree with itself"
        );
    }

    /// Every mode the settings row offers must be reachable by name, or the
    /// row is decoration. `fifo` especially: it is no longer the default, so
    /// nothing else in this file would notice if it stopped resolving.
    #[test]
    fn every_mode_the_settings_row_offers_is_reachable_by_name() {
        // `Prefer` holds a `&'static [i32]`, so the expected values are
        // statics rather than a temporary built in the loop.
        const FIFO: &[i32] = &[VK_PRESENT_MODE_FIFO_KHR];
        const MAILBOX: &[i32] = &[VK_PRESENT_MODE_MAILBOX_KHR];
        const IMMEDIATE: &[i32] = &[VK_PRESENT_MODE_IMMEDIATE_KHR];
        for (name, want) in [("fifo", FIFO), ("mailbox", MAILBOX), ("immediate", IMMEDIATE)] {
            assert_eq!(resolved(Some(name), None), PresentModeChoice::Prefer(want), "{name}");
        }
    }

    #[test]
    fn uncapped_takes_the_untearing_one_first_and_falls_back_to_the_tearing_one() {
        // A plugin asking for an uncapped frame rate should not have to know
        // which modes this particular surface advertises. MAILBOX uncaps
        // without tearing; IMMEDIATE always exists.
        assert_eq!(
            resolved(Some("uncapped"), None),
            PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR, VK_PRESENT_MODE_IMMEDIATE_KHR])
        );
    }

    #[test]
    fn a_plugin_can_ask_for_a_present_mode_without_being_given_the_swapchain() {
        // ADR-007 and ADR-020: the plugin contributes a value to a flag layer
        // and Cordial performs the effect. This is the whole of the mechanism
        // on the runtime's side.
        assert_eq!(
            resolved(None, Some(("plugin:fps-flex", "immediate"))),
            PresentModeChoice::Prefer(&[VK_PRESENT_MODE_IMMEDIATE_KHR])
        );
    }

    #[test]
    fn an_explicit_setting_beats_a_plugin_and_auto_does_not() {
        // The environment variable overrules a plugin; a plugin saying "auto"
        // means "you decide".
        assert_eq!(
            resolved(Some("fifo"), Some(("plugin:p", "immediate"))),
            PresentModeChoice::Prefer(&[VK_PRESENT_MODE_FIFO_KHR])
        );
        assert_eq!(
            resolved(Some("auto"), Some(("plugin:p", "immediate"))),
            PresentModeChoice::Prefer(&[VK_PRESENT_MODE_IMMEDIATE_KHR])
        );
    }

    #[test]
    fn the_control_for_a_measurement_is_still_reachable() {
        // `off` forwards whatever the engine asked for, which is the arm every
        // present-mode timing claim here needs beside it.
        assert_eq!(resolved(Some("off"), None), PresentModeChoice::Untouched);
        assert_eq!(resolved(Some("engine"), None), PresentModeChoice::Untouched);
    }

    #[test]
    fn a_value_nobody_understands_falls_back_rather_than_guessing() {
        // From either source. A misspelled mode must not silently become the
        // one whose name it is closest to.
        assert_eq!(resolved(Some("imediate"), None), DEFAULT);
        assert_eq!(resolved(None, Some(("plugin:p", "as-fast-as-possible"))), DEFAULT);
    }

    #[test]
    fn the_present_mode_key_is_cordials_own_and_never_reaches_roblox() {
        // `client_settings::is_roblox_flag` filters on the `Cordial` prefix,
        // so this name must keep it. A key that lost the prefix would be sent
        // to the engine as though it were a FastFlag.
        assert!(PRESENT_MODE_KEY.starts_with("Cordial"));
    }

    const LAG: std::time::Duration = RESIZE_MAX_LAG;

    /// Issue #39's storm, nine extents 48 ms apart, becomes a handful of sizes
    /// the window really had, ending on the final one.
    #[test]
    fn a_storm_of_extents_48ms_apart_collapses_to_a_handful() {
        let steps: [(u32, u32); 9] = [
            (1920, 1034),
            (1920, 1049),
            (1920, 1057),
            (1920, 1061),
            (1920, 1069),
            (1920, 1076),
            (1920, 1078),
            (1920, 1079),
            (1920, 1080),
        ];
        let start = std::time::Instant::now();
        let mut state = None;
        let mut reports = Vec::new();
        for (i, &extent) in steps.iter().enumerate() {
            let now = start + std::time::Duration::from_millis(48 * i as u64);
            let (reported, next) = settle_resize_extent(state, extent, now, LAG);
            state = Some(next);
            reports.push(reported);
        }
        assert!(reports.iter().all(|r| steps.contains(r)));
        let mut distinct = reports.clone();
        distinct.dedup();
        assert!(distinct.len() < steps.len() / 2 + 1, "reported {distinct:?}");

        let settle_time = start + std::time::Duration::from_millis(48 * (steps.len() as u64 - 1)) + RESIZE_SETTLE;
        let (reported, _) = settle_resize_extent(state, *steps.last().unwrap(), settle_time, LAG);
        assert_eq!(reported, *steps.last().unwrap());
    }

    /// A drag sends a new size every frame and must commit about every
    /// `max_lag`, newest size each time, ending on the final one.
    #[test]
    fn a_continuous_drag_commits_about_every_max_lag() {
        let start = std::time::Instant::now();
        let mut state = None;
        let mut last = (0, 0);
        let mut commits: Vec<(u64, (u32, u32))> = Vec::new();
        let mut final_raw = (0, 0);
        for i in 0..63u64 {
            let ms = 16 * i;
            final_raw = (800 + 8 * i as u32, 600);
            let now = start + std::time::Duration::from_millis(ms);
            let (reported, next) = settle_resize_extent(state, final_raw, now, LAG);
            state = Some(next);
            if reported != last {
                // The first call commits the starting size; only changes after
                // it are rebuilds the engine would be asked to do.
                if i > 0 {
                    commits.push((ms, reported));
                    // The newest size at the moment of commit, never a stale one.
                    assert_eq!(reported, final_raw);
                }
                last = reported;
            }
        }
        assert!((8..=10).contains(&commits.len()), "commits {commits:?}");
        for pair in commits.windows(2) {
            let gap = pair[1].0 - pair[0].0;
            assert!((100..=116).contains(&gap), "gap {gap} ms in {commits:?}");
        }
        let still = start + std::time::Duration::from_millis(16 * 62) + RESIZE_SETTLE;
        let (reported, _) = settle_resize_extent(state, final_raw, still, LAG);
        assert_eq!(reported, final_raw);
    }

    /// With the lag set far beyond a drag's length the throttle degenerates
    /// to the old debounce: nothing commits mid-drag. This is the control the
    /// `CORDIAL_RESIZE_MAX_LAG_MS` override exists to provide.
    #[test]
    fn an_enormous_max_lag_restores_the_pure_debounce() {
        let huge = std::time::Duration::from_secs(100_000);
        let start = std::time::Instant::now();
        let mut state = None;
        for i in 0..63u64 {
            let now = start + std::time::Duration::from_millis(16 * i);
            let (reported, next) = settle_resize_extent(state, (800 + 8 * i as u32, 600), now, huge);
            state = Some(next);
            assert_eq!(reported, (800, 600));
        }
    }

    /// The very first extent a process ever reports needs no settling --
    /// there is nothing to throttle against yet, and the engine's first
    /// swapchain must be built at the window's real starting size.
    #[test]
    fn the_first_extent_reports_immediately() {
        let (reported, _) = settle_resize_extent(None, (1280, 720), std::time::Instant::now(), LAG);
        assert_eq!(reported, (1280, 720));
    }

    /// A single deliberate resize that then holds still is reported once it
    /// has been still for `RESIZE_SETTLE`, and exactly once: a quarter of a
    /// second later it is still the same committed size, not a repeat.
    #[test]
    fn a_resize_that_holds_past_the_settle_window_is_reported() {
        let start = std::time::Instant::now();
        let (_, state) = settle_resize_extent(None, (1280, 720), start, LAG);
        let at = start + std::time::Duration::from_millis(10);
        let (held, state) = settle_resize_extent(Some(state), (1600, 900), at, LAG);
        assert_eq!(held, (1280, 720));
        let (reported, state) = settle_resize_extent(Some(state), (1600, 900), at + RESIZE_SETTLE, LAG);
        assert_eq!(reported, (1600, 900));
        let (again, _) = settle_resize_extent(
            Some(state),
            (1600, 900),
            at + RESIZE_SETTLE + std::time::Duration::from_millis(250),
            LAG,
        );
        assert_eq!(again, (1600, 900));
    }

    /// Boundaries of each `VkFormat` range `format_family` groups, so a real query
    /// is not mis-bucketed in the report.
    #[test]
    fn format_family_covers_the_ranges_roblox_ships() {
        assert_eq!(format_family(131), "bc"); // VK_FORMAT_BC1_RGB_UNORM_BLOCK
        assert_eq!(format_family(146), "bc"); // VK_FORMAT_BC7_SRGB_BLOCK
        assert_eq!(format_family(147), "etc2"); // VK_FORMAT_ETC2_R8G8B8_UNORM_BLOCK
        assert_eq!(format_family(153), "etc2"); // VK_FORMAT_EAC_R11_UNORM_BLOCK
        assert_eq!(format_family(156), "etc2"); // VK_FORMAT_EAC_R11G11_SNORM_BLOCK
        assert_eq!(format_family(157), "astc"); // VK_FORMAT_ASTC_4x4_UNORM_BLOCK
        assert_eq!(format_family(184), "astc"); // VK_FORMAT_ASTC_12x12_SRGB_BLOCK
        assert_eq!(format_family(130), "other"); // VK_FORMAT_D32_SFLOAT_S8_UINT, one below BC
        assert_eq!(format_family(185), "other"); // one above the ASTC LDR range
        assert_eq!(format_family(37), "other"); // VK_FORMAT_R8G8B8A8_UNORM, an everyday format
        assert_eq!(format_family(1_000_066_000), "other"); // ASTC HDR, deliberately not grouped in
    }

    /// The mask only ever narrows a real answer to "unsupported"; it must
    /// never touch a format it was not asked to mask, or a BC/other query
    /// would silently start lying too.
    #[test]
    fn mask_only_applies_to_etc2_and_astc_families() {
        for (format, expect_maskable) in [
            (131u32, false), // bc
            (146, false),    // bc
            (147, true),     // etc2
            (156, true),     // etc2
            (157, true),     // astc
            (184, true),     // astc
            (37, false),     // other
        ] {
            let family = format_family(format);
            let maskable = family == "etc2" || family == "astc";
            assert_eq!(maskable, expect_maskable, "format {format} (family {family}) maskability");
        }
    }
}
