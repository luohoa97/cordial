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
//! swapchain's present mode is overridden ([`present_mode::with_present_mode`]), a
//! `VK_SUBOPTIMAL_KHR` acquire is reported as success
//! ([`vk_acquire_next_image_khr`]), and on Wayland the surface's
//! `currentExtent` is filled in.

use crate::android::hitch::{timed, Call};
use crate::ffi_util::{fn_from_address, HostFn};
use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::OnceLock;

mod device;
mod present_mode;
mod swapchain;
mod types;

pub(super) use device::card_id;
use device::{
    vk_create_device, vk_create_shader_module, vk_get_physical_device_format_properties, HOST_CREATE_DEVICE,
    HOST_CREATE_SHADER_MODULE, HOST_GET_FORMAT_PROPS,
};
use present_mode::{vk_get_physical_device_surface_present_modes_khr, HOST_GET_PRESENT_MODES};
pub use present_mode::{PRESENT_MODE_ENV, PRESENT_MODE_KEY};
#[cfg(feature = "vr")]
pub(super) use swapchain::recreate_mirror_swapchain;
use swapchain::{
    destroy_swapchain_entry, vk_create_swapchain_khr, vk_get_physical_device_surface_capabilities_khr,
    HOST_CREATE_SWAPCHAIN, HOST_GET_SURFACE_CAPS,
};
use types::{
    VkAndroidSurfaceCreateInfoKHR, VkExtensionProperties, VkInstanceCreateInfo, VkWaylandSurfaceCreateInfoKHR,
    VkXlibSurfaceCreateInfoKHR, VK_STRUCTURE_TYPE_WAYLAND_SURFACE_CREATE_INFO_KHR,
    VK_STRUCTURE_TYPE_XLIB_SURFACE_CREATE_INFO_KHR,
};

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
const VK_ERROR_SURFACE_LOST_KHR: i32 = -1_000_000_000;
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

unsafe extern "C" {
    // The host loader, not the bionic `dlopen` that this module exists to
    // answer.
    fn dlopen(filename: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}
use std::ffi::c_int;
const RTLD_NOW: c_int = 2;

/// Whether Cordial is keeping the host loader from the engine on purpose, which
/// is not the same as the host having none.
pub fn withheld() -> bool {
    // `CORDIAL_NO_VULKAN=1` behaves as a host with no Vulkan loader, so Roblox
    // falls back to GLES. Separate from the Graphics setting as a control that
    // does not go through `crate::graphics`.
    std::env::var_os("CORDIAL_NO_VULKAN").is_some()
        // The Graphics setting (and the plugin layer under Automatic): `GlEs`
        // withholds the loader, and the engine picks its own GLES path.
        || !crate::graphics::choice().backend.offers_vulkan()
        // A compositor with no dma-buf global cannot be presented to by a
        // hardware device, and the engine mishandles the failure (issue #63).
        // See `wl_dmabuf`.
        || super::wl_dmabuf::withhold_vulkan()
}

fn load_host() -> Option<HostVulkan> {
    if withheld() {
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
    // SAFETY: as above.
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
    // SAFETY: the host loader's own getter, asked for the caller's name. `instance`
    // is a real host `VkInstance` (see `vk_create_instance`) or null.
    let host = || unsafe { (h.get_instance_proc_addr)(instance, name) };
    // Which names are resolved says nothing about which are called (the engine
    // builds one static table), so do not add a trace here.
    match bytes {
        // A `vkGetInstanceProcAddr(instance, "vkGetInstanceProcAddr")` query
        // must return itself — the spec requires it, and code that
        // self-verifies its loader this way exists.
        b"vkGetInstanceProcAddr" => vk_get_instance_proc_addr as *const () as *mut c_void,
        b"vkCreateInstance" => vk_create_instance as *const () as *mut c_void,
        // Only to forget the handle, see [`vk_destroy_instance`].
        b"vkDestroyInstance" => {
            // SAFETY: as for the format properties.
            unsafe { HOST_DESTROY_INSTANCE.hook(host(), vk_destroy_instance as *const ()) }
        }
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
            let found = host();
            if found.is_null() {
                return found;
            }
            // SAFETY: the host's answer for this name, whose signature the slot has.
            unsafe { HOST_GET_FORMAT_PROPS.set(found) };
            vk_get_physical_device_format_properties as *const () as *mut c_void
        }
        // Device-level entry points come through `vkGetDeviceProcAddr`, so it has
        // to be intercepted, or the present counter never moves and a healthy
        // session reads as drawing nothing.
        b"vkGetDeviceProcAddr" => {
            // SAFETY: as for the format properties.
            unsafe { HOST_GET_DEVICE_PROC_ADDR.hook(host(), vk_get_device_proc_addr as *const ()) }
        }
        // Interposed for its first argument: the present-mode query needs a
        // `VkPhysicalDevice` and `vkCreateSwapchainKHR` only gets a `VkDevice`.
        // See [`vk_create_device`].
        b"vkCreateDevice" => {
            // SAFETY: as for the format properties.
            unsafe { HOST_CREATE_DEVICE.hook(host(), vk_create_device as *const ()) }
        }
        // Forwarded untouched on every GPU but NVIDIA's, and asked again on
        // NVIDIA's when it fails in the way hybrid laptops have been reported
        // to fail it -- see [`vk_get_physical_device_surface_present_modes_khr`].
        b"vkGetPhysicalDeviceSurfacePresentModesKHR" => {
            // SAFETY: as for the format properties.
            unsafe {
                HOST_GET_PRESENT_MODES.hook(host(), vk_get_physical_device_surface_present_modes_khr as *const ())
            }
        }
        // Patched: without it no swapchain is ever created on Wayland, see
        // [`vk_get_physical_device_surface_capabilities_khr`].
        b"vkGetPhysicalDeviceSurfaceCapabilitiesKHR" => {
            // SAFETY: as for the format properties.
            unsafe { HOST_GET_SURFACE_CAPS.hook(host(), vk_get_physical_device_surface_capabilities_khr as *const ()) }
        }
        // `vkGetInstanceProcAddr` must answer for device commands too. A caller
        // using this route would otherwise get the host's unpatched entry point
        // and silently stay on FIFO.
        _ => device_command(bytes, host(), std::ptr::null_mut()),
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
    // SAFETY: the host loader's own function and a NUL-terminated name. `instance` is
    // null or live: `vk_destroy_instance` clears the recorded ones, and any other is
    // the engine's own argument.
    unsafe { (h.get_instance_proc_addr)(instance, name.as_ptr()) }
}

/// The host's `vkGetDeviceProcAddr`, so device-level lookups can be forwarded
/// after the counted ones are peeled off.
static HOST_GET_DEVICE_PROC_ADDR: HostFn<extern "C" fn(u64, *const c_char) -> *mut c_void> = HostFn::new();

extern "C" fn vk_get_device_proc_addr(device: *mut c_void, name: *const c_char) -> *mut c_void {
    let Some(host) = HOST_GET_DEVICE_PROC_ADDR.get().filter(|_| !name.is_null()) else {
        return std::ptr::null_mut();
    };
    // SAFETY: Vulkan's contract is a NUL-terminated name.
    let bytes = unsafe { CStr::from_ptr(name) }.to_bytes();
    device_command(bytes, host(device as u64, name), device)
}

/// What the engine gets for the device command `name`: ours, which forwards to
/// `host`, or `host` itself. `device` is null when asked through the instance.
fn device_command(name: &[u8], host: *mut c_void, device: *mut c_void) -> *mut c_void {
    // SAFETY: `host` is the loader's answer for `name`, and each slot has the
    // specification's signature for the name of its arm.
    unsafe {
        match name {
            b"vkQueuePresentKHR" => HOST_QUEUE_PRESENT.hook(host, vk_queue_present_khr as *const ()),
            b"vkCreateSwapchainKHR" => HOST_CREATE_SWAPCHAIN.hook(host, vk_create_swapchain_khr as *const ()),
            b"vkDestroySwapchainKHR" => destroy_swapchain_entry(host),
            // Roblox compatibility wrapper; see [`vk_acquire_next_image_khr`].
            b"vkAcquireNextImageKHR" => HOST_ACQUIRE_NEXT_IMAGE.hook(host, vk_acquire_next_image_khr as *const ()),
            // Timed, not altered.
            b"vkWaitForFences" => HOST_WAIT_FOR_FENCES.hook(host, vk_wait_for_fences as *const ()),
            // Counted, not altered.
            b"vkCreateShaderModule" => HOST_CREATE_SHADER_MODULE.hook(host, vk_create_shader_module as *const ()),
            b"vkCreateGraphicsPipelines" => {
                HOST_CREATE_GRAPHICS_PIPELINES.hook(host, vk_create_graphics_pipelines as *const ())
            }
            b"vkCreateComputePipelines" => {
                HOST_CREATE_COMPUTE_PIPELINES.hook(host, vk_create_compute_pipelines as *const ())
            }
            // Around the texture emulation's own hook, where there is one.
            b"vkAllocateMemory" => {
                let host = super::etc_emulation::hook(name, host, device).unwrap_or(host);
                HOST_ALLOCATE_MEMORY.hook(host, vk_allocate_memory as *const ())
            }
            _ => super::etc_emulation::hook(name, host, device).unwrap_or(host),
        }
    }
}

/// Device, cache, count, create infos, allocator, pipelines.
type CreatePipelines = extern "C" fn(*mut c_void, u64, u32, *const c_void, *const c_void, *mut u64) -> i32;
static HOST_CREATE_GRAPHICS_PIPELINES: HostFn<CreatePipelines> = HostFn::new();
static HOST_CREATE_COMPUTE_PIPELINES: HostFn<CreatePipelines> = HostFn::new();
static HOST_ALLOCATE_MEMORY: HostFn<extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut u64) -> i32> =
    HostFn::new();

extern "C" fn vk_create_graphics_pipelines(
    device: *mut c_void,
    cache: u64,
    count: u32,
    infos: *const c_void,
    allocator: *const c_void,
    out: *mut u64,
) -> i32 {
    let Some(f) = HOST_CREATE_GRAPHICS_PIPELINES.get() else { return VK_ERROR_INITIALIZATION_FAILED };
    timed(Call::Pipelines, || f(device, cache, count, infos, allocator, out))
}

extern "C" fn vk_create_compute_pipelines(
    device: *mut c_void,
    cache: u64,
    count: u32,
    infos: *const c_void,
    allocator: *const c_void,
    out: *mut u64,
) -> i32 {
    let Some(f) = HOST_CREATE_COMPUTE_PIPELINES.get() else { return VK_ERROR_INITIALIZATION_FAILED };
    timed(Call::Pipelines, || f(device, cache, count, infos, allocator, out))
}

extern "C" fn vk_allocate_memory(
    device: *mut c_void,
    info: *const c_void,
    allocator: *const c_void,
    out: *mut u64,
) -> i32 {
    let Some(f) = HOST_ALLOCATE_MEMORY.get() else { return VK_ERROR_INITIALIZATION_FAILED };
    timed(Call::Allocation, || f(device, info, allocator, out))
}

/// `vkAcquireNextImageKHR`, interposed for one status code: `VK_SUBOPTIMAL_KHR`,
/// a successful acquire with a usable image, is returned as `VK_SUCCESS`. On a
/// Wayland fullscreen exit on RADV the engine answered it with a barrier on
/// `VK_NULL_HANDLE` that crashed the driver (issue #39,
/// `docs/analysis/log-window-graphics.md`). The lost "recreate me" hint is not
/// needed, since size changes reach the engine as a new surface extent through
/// [`swapchain::settle_resize_extent`] (`INFERRED` that the status there is a
/// presentation-hint change, not a size mismatch).
///
/// Deliberately not extended to `VK_ERROR_OUT_OF_DATE_KHR`, where no image was
/// acquired. Swallowed codes are logged ([`report_suboptimal_acquire`]).
/// `vkAcquireNextImage2KHR` is not interposed (`INFERRED` that the engine does
/// not use it).
static HOST_ACQUIRE_NEXT_IMAGE: HostFn<extern "C" fn(*mut c_void, u64, u64, u64, u64, *mut u32) -> i32> = HostFn::new();

extern "C" fn vk_acquire_next_image_khr(
    device: *mut c_void,
    swapchain: u64,
    timeout: u64,
    semaphore: u64,
    fence: u64,
    image_index: *mut u32,
) -> i32 {
    let Some(f) = HOST_ACQUIRE_NEXT_IMAGE.get() else { return VK_ERROR_INITIALIZATION_FAILED };
    let rc = timed(Call::Acquire, || f(device, swapchain, timeout, semaphore, fence, image_index));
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

static HOST_WAIT_FOR_FENCES: HostFn<extern "C" fn(*mut c_void, u32, *const u64, u32, u64) -> i32> = HostFn::new();

/// `vkWaitForFences`, timed for [`crate::android::hitch`] and `frame_spacing`.
extern "C" fn vk_wait_for_fences(device: *mut c_void, count: u32, fences: *const u64, all: u32, timeout: u64) -> i32 {
    let Some(f) = HOST_WAIT_FOR_FENCES.get() else { return VK_ERROR_INITIALIZATION_FAILED };
    timed(Call::Fence, || f(device, count, fences, all, timeout))
}

/// The real `vkQueuePresentKHR`, resolved on first request and then called
/// through unchanged.
static HOST_QUEUE_PRESENT: HostFn<extern "C" fn(*mut c_void, *const c_void) -> i32> = HostFn::new();

/// Whether the engine has been given a present function to call. False for the
/// whole of an OpenGL ES session.
pub fn can_present() -> bool {
    HOST_QUEUE_PRESENT.get().is_some()
}

extern "C" fn vk_queue_present_khr(queue: *mut c_void, info: *const c_void) -> i32 {
    crate::android::glcount::QUEUE_PRESENT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    // Before the clock below is read, so it times what is sent.
    crate::android::zoom_pacing::wait();
    crate::android::frame_spacing::wait();
    // How evenly, not just how often. A count is a mean and a mean hides
    // judder -- see `frame_pacing`.
    crate::android::frame_pacing::record_present();
    // Nothing can be shown without it, so not a success.
    let Some(f) = HOST_QUEUE_PRESENT.get() else { return VK_ERROR_SURFACE_LOST_KHR };
    // A capture, if one was asked for, before the present: the image is complete
    // and in `PRESENT_SRC_KHR` only until the present hands it to the driver.
    if super::capture::pending() {
        take_capture(queue, info);
    }
    let rc = timed(Call::Present, || crate::android::wayland::present_canvas(|| f(queue, info)));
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
        super::capture::abandon("the engine presented nothing");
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
            super::capture::abandon("the engine presented no swapchain");
            return;
        }
        (std::ptr::read_unaligned(chains), std::ptr::read_unaligned(indices))
    };
    let Some(h) = host() else {
        super::capture::abandon("no host Vulkan");
        return;
    };
    let Some(gdpa) = HOST_GET_DEVICE_PROC_ADDR.get() else {
        super::capture::abandon("vkGetDeviceProcAddr was never resolved");
        return;
    };
    let phys = PHYSICAL_DEVICE.load(std::sync::atomic::Ordering::Relaxed) as *mut c_void;
    if phys.is_null() {
        super::capture::abandon("vkCreateDevice never ran, so there is no physical device");
        return;
    }
    let name = c"vkGetPhysicalDeviceMemoryProperties";
    let inst = INSTANCE.load(std::sync::atomic::Ordering::Relaxed) as *mut c_void;
    // SAFETY: the instance getter is the host's, called with the engine's own
    // instance, for a core instance-level command.
    let gpdmp = unsafe { fn_from_address((h.get_instance_proc_addr)(inst, name.as_ptr())) };
    let Some(gpdmp) = gpdmp else {
        super::capture::abandon("vkGetPhysicalDeviceMemoryProperties is unavailable");
        return;
    };
    super::capture::capture(queue as u64, swapchain, image_index, gdpa, gpdmp, phys);
}

/// The capture for a frame that is never presented, as an OpenXR engine hands
/// its images to the runtime (`guest::xr`). The caller names the image, layout
/// and queue. The copy is submitted on the engine's own queue from the thread
/// releasing the image, which is when it is complete.
#[cfg(all(feature = "vr", target_arch = "x86_64"))]
pub(crate) fn capture_image(instance: u64, physical_device: u64, queue_index: u32, mut target: super::capture::Target) {
    let Some(h) = host() else {
        super::capture::abandon("no host Vulkan");
        return;
    };
    let inst = instance as *mut c_void;
    // SAFETY: the host getter, with the engine's instance, for a core command whose
    // signature the slot and the capture have.
    let (gdpa, gpdmp) = unsafe {
        let find = |name: &CStr| (h.get_instance_proc_addr)(inst, name.as_ptr());
        (
            HOST_GET_DEVICE_PROC_ADDR.get().or_else(|| fn_from_address(find(c"vkGetDeviceProcAddr"))),
            fn_from_address(find(c"vkGetPhysicalDeviceMemoryProperties")),
        )
    };
    let (Some(gdpa), Some(gpdmp)) = (gdpa, gpdmp) else {
        super::capture::abandon("vkGetDeviceProcAddr or vkGetPhysicalDeviceMemoryProperties is unavailable");
        return;
    };
    // SAFETY: resolved from the host for exactly this name.
    let gdq = unsafe { fn_from_address(gdpa(target.device, c"vkGetDeviceQueue".as_ptr())) };
    let Some(gdq): Option<extern "C" fn(u64, u32, u32, *mut u64)> = gdq else {
        super::capture::abandon("vkGetDeviceQueue is unavailable");
        return;
    };
    let mut queue = 0u64;
    gdq(target.device, target.queue_family, queue_index, &mut queue);
    target.queue = queue;
    super::capture::capture_target(&target, gdpa, gpdmp, physical_device as *mut c_void);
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

/// The `VkInstance` this shim created: `present_mode::supported_present_modes` needs a
/// command that a null instance cannot resolve.
static HOST_INSTANCE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The `VkPhysicalDevice` the engine created its logical device from. One slot,
/// since the engine creates one device; with two, a present-mode query could ask
/// the wrong GPU and `vkCreateSwapchainKHR` would fail loudly.
static PHYSICAL_DEVICE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The last device `vkCreateDevice` returned through this layer.
#[cfg(all(feature = "vr", target_arch = "x86_64"))]
static CREATED_DEVICE: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The host's `vkGetDeviceProcAddr`, once anything has asked for it.
#[cfg(feature = "vr")]
pub(crate) fn device_proc_getter() -> Option<extern "C" fn(u64, *const c_char) -> *mut c_void> {
    HOST_GET_DEVICE_PROC_ADDR.get()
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

extern "C" fn vk_create_instance(
    create_info: *const VkInstanceCreateInfo,
    allocator: *const c_void,
    instance_out: *mut *mut c_void,
) -> i32 {
    let Some(h) = host() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    // SAFETY: null, or the engine's own `VkInstanceCreateInfo`, valid for this call.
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
        // SAFETY: as above, and neither is zero or null.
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
            // SAFETY: not null, and the specification requires NUL-terminated names.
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

static HOST_DESTROY_INSTANCE: HostFn<extern "C" fn(*mut c_void, *const c_void)> = HostFn::new();

/// Forgets the instance before the host frees it: a later lookup through a recorded
/// handle would have the loader read freed memory.
extern "C" fn vk_destroy_instance(instance: *mut c_void, allocator: *const c_void) {
    crate::android::trace(format_args!("vkDestroyInstance: {instance:p}"));
    if !instance.is_null() {
        forget_instance(&HOST_INSTANCE, &INSTANCE, instance as usize);
    }
    if let Some(destroy) = HOST_DESTROY_INSTANCE.get() {
        destroy(instance, allocator);
    }
}

/// `looked_up` falls back to `created`, which is another instance still alive or none.
fn forget_instance(created: &AtomicUsize, looked_up: &AtomicUsize, gone: usize) {
    let _ = created.compare_exchange(gone, 0, Ordering::Relaxed, Ordering::Relaxed);
    let _ = looked_up.compare_exchange(gone, created.load(Ordering::Relaxed), Ordering::Relaxed, Ordering::Relaxed);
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
            type Fn_ = unsafe extern "C" fn(
                *mut c_void,
                *const VkWaylandSurfaceCreateInfoKHR,
                *const c_void,
                *mut *mut c_void,
            ) -> i32;
            // SAFETY: `instance` is the host `VkInstance` the engine is creating a
            // surface on, and `Fn_` is the specification's signature for this name.
            let f = unsafe {
                fn_from_address::<Fn_>((h.get_instance_proc_addr)(instance, c"vkCreateWaylandSurfaceKHR".as_ptr()))
            };
            let Some(f) = f else { return VK_ERROR_EXTENSION_NOT_PRESENT };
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
            let Some(win) = crate::android::x11::current() else {
                return VK_ERROR_INITIALIZATION_FAILED;
            };
            type Fn_ = unsafe extern "C" fn(
                *mut c_void,
                *const VkXlibSurfaceCreateInfoKHR,
                *const c_void,
                *mut *mut c_void,
            ) -> i32;
            // SAFETY: as above.
            let f = unsafe {
                fn_from_address::<Fn_>((h.get_instance_proc_addr)(instance, c"vkCreateXlibSurfaceKHR".as_ptr()))
            };
            let Some(f) = f else { return VK_ERROR_EXTENSION_NOT_PRESENT };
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
mod tests;
