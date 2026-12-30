//! Reads the frame the engine just presented out of the swapchain itself, the
//! one way to photograph a native Wayland window (ADR-019), and unaffected by
//! occlusion or the compositor's colour management.
//!
//! The copy runs inside `vkQueuePresentKHR`, before the frame is handed on:
//! the one moment the image is complete and its layout known
//! (`VK_IMAGE_LAYOUT_PRESENT_SRC_KHR`). Everything is created and destroyed per
//! capture, so nothing can leak into a run that never takes one.

use std::ffi::{c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Mutex;

use crate::ffi_util::fn_from_address;

// ---------------------------------------------------------------- constants
const VK_SUCCESS: i32 = 0;
const ST_SUBMIT_INFO: u32 = 4;
const ST_MEMORY_ALLOCATE_INFO: u32 = 5;
const ST_BUFFER_CREATE_INFO: u32 = 12;
const ST_IMAGE_MEMORY_BARRIER: u32 = 45;
const ST_COMMAND_POOL_CREATE_INFO: u32 = 39;
const ST_COMMAND_BUFFER_ALLOCATE_INFO: u32 = 40;
const ST_COMMAND_BUFFER_BEGIN_INFO: u32 = 42;

const BUFFER_USAGE_TRANSFER_SRC: u32 = 0x0000_0001;
const BUFFER_USAGE_TRANSFER_DST: u32 = 0x0000_0002;
const ST_FENCE_CREATE_INFO: u32 = 8;
const FENCE_SIGNALED: u32 = 1;
const LAYOUT_UNDEFINED: i32 = 0;
const LAYOUT_TRANSFER_DST_OPTIMAL: i32 = 7;
const ACCESS_TRANSFER_WRITE: u32 = 0x0000_1000;
const MEMORY_HOST_VISIBLE: u32 = 0x0000_0002;
const MEMORY_HOST_COHERENT: u32 = 0x0000_0004;
const CMD_BUFFER_ONE_TIME_SUBMIT: u32 = 0x0000_0001;
const POOL_TRANSIENT: u32 = 0x0000_0001;

const LAYOUT_PRESENT_SRC_KHR: i32 = 1_000_001_002;
const LAYOUT_TRANSFER_SRC_OPTIMAL: i32 = 6;
const ACCESS_TRANSFER_READ: u32 = 0x0000_0800;
const ACCESS_MEMORY_READ: u32 = 0x0000_8000;
const STAGE_TRANSFER: u32 = 0x0000_1000;
const STAGE_ALL_COMMANDS: u32 = 0x0001_0000;
pub const LAYOUT_COLOR_ATTACHMENT_OPTIMAL: i32 = 2;
pub const ACCESS_COLOR_ATTACHMENT_WRITE: u32 = 0x0000_0100;
const ASPECT_COLOR: u32 = 0x0000_0001;
const QUEUE_FAMILY_IGNORED: u32 = u32::MAX;

// ------------------------------------------------------------------ structs
//
// Laid out by hand to the Vulkan specification's C layout: a dozen calls do not
// justify a generated crate.

#[repr(C)]
struct BufferCreateInfo {
    s_type: u32,
    _pad: u32,
    next: *const c_void,
    flags: u32,
    _pad2: u32,
    size: u64,
    usage: u32,
    sharing_mode: u32,
    queue_family_index_count: u32,
    _pad3: u32,
    queue_family_indices: *const u32,
}

#[repr(C)]
struct MemoryRequirements {
    size: u64,
    alignment: u64,
    memory_type_bits: u32,
    _pad: u32,
}

#[repr(C)]
struct MemoryAllocateInfo {
    s_type: u32,
    _pad: u32,
    next: *const c_void,
    allocation_size: u64,
    memory_type_index: u32,
    _pad2: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
pub struct MemoryType {
    property_flags: u32,
    heap_index: u32,
}

#[repr(C)]
pub struct PhysicalDeviceMemoryProperties {
    memory_type_count: u32,
    memory_types: [MemoryType; 32],
    memory_heap_count: u32,
    memory_heaps: [[u64; 2]; 16],
}

#[repr(C)]
struct CommandPoolCreateInfo {
    s_type: u32,
    _pad: u32,
    next: *const c_void,
    flags: u32,
    queue_family_index: u32,
}

#[repr(C)]
struct CommandBufferAllocateInfo {
    s_type: u32,
    _pad: u32,
    next: *const c_void,
    command_pool: u64,
    level: u32,
    command_buffer_count: u32,
}

#[repr(C)]
struct CommandBufferBeginInfo {
    s_type: u32,
    _pad: u32,
    next: *const c_void,
    flags: u32,
    _pad2: u32,
    inheritance_info: *const c_void,
}

#[repr(C)]
struct ImageSubresourceRange {
    aspect_mask: u32,
    base_mip_level: u32,
    level_count: u32,
    base_array_layer: u32,
    layer_count: u32,
}

#[repr(C)]
struct ImageMemoryBarrier {
    s_type: u32,
    _pad: u32,
    next: *const c_void,
    src_access_mask: u32,
    dst_access_mask: u32,
    old_layout: i32,
    new_layout: i32,
    src_queue_family_index: u32,
    dst_queue_family_index: u32,
    image: u64,
    subresource: ImageSubresourceRange,
    _pad2: u32,
}

#[repr(C)]
struct ImageSubresourceLayers {
    aspect_mask: u32,
    mip_level: u32,
    base_array_layer: u32,
    layer_count: u32,
}

#[repr(C)]
struct BufferImageCopy {
    buffer_offset: u64,
    buffer_row_length: u32,
    buffer_image_height: u32,
    image_subresource: ImageSubresourceLayers,
    image_offset: [i32; 3],
    image_extent: [u32; 3],
}

#[repr(C)]
struct SubmitInfo {
    s_type: u32,
    _pad: u32,
    next: *const c_void,
    wait_semaphore_count: u32,
    _pad2: u32,
    wait_semaphores: *const u64,
    wait_dst_stage_mask: *const u32,
    command_buffer_count: u32,
    _pad3: u32,
    command_buffers: *const u64,
    signal_semaphore_count: u32,
    _pad4: u32,
    signal_semaphores: *const u64,
}

// -------------------------------------------------------- recorded per swapchain
//
// Filled by `vulkan.rs` as `vkCreateDevice` and `vkCreateSwapchainKHR` pass
// through it.

pub static DEVICE: AtomicUsize = AtomicUsize::new(0);
pub static QUEUE_FAMILY: AtomicU64 = AtomicU64::new(0);
pub static SWAPCHAIN: AtomicU64 = AtomicU64::new(0);
/// Width in the high half, height in the low half, so one atomic carries both.
pub static EXTENT: AtomicU64 = AtomicU64::new(0);
pub static FORMAT: AtomicU64 = AtomicU64::new(0);

pub fn note_swapchain(swapchain: u64, width: u32, height: u32, format: u32) {
    SWAPCHAIN.store(swapchain, Ordering::Relaxed);
    EXTENT.store(((width as u64) << 32) | height as u64, Ordering::Relaxed);
    FORMAT.store(format as u64, Ordering::Relaxed);
}

pub fn extent() -> (u32, u32) {
    let v = EXTENT.load(Ordering::Relaxed);
    ((v >> 32) as u32, (v & 0xffff_ffff) as u32)
}

/// A capture asked for and not yet taken. One at a time: a second request
/// while one is pending replaces it, because a harness that asks twice wants
/// the newer frame.
static PENDING: Mutex<Option<String>> = Mutex::new(None);
/// Lock-free hint for the per-frame present path. The request itself remains
/// behind `PENDING`; this only prevents taking that mutex on every ordinary
/// frame when no capture was requested.
static PENDING_FAST: AtomicBool = AtomicBool::new(false);
/// Set once the pending capture finishes, so the requester can be told.
static RESULT: Mutex<Option<Result<String, String>>> = Mutex::new(None);

pub fn request(path: &str) {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    *RESULT.lock().unwrap_or_else(|e| e.into_inner()) = None;
    *pending = Some(path.to_string());
    PENDING_FAST.store(true, Ordering::Release);
}

pub fn take_result() -> Option<Result<String, String>> {
    RESULT.lock().unwrap_or_else(|e| e.into_inner()).take()
}

/// Give up on the pending capture and tell the requester why, so a setup failure
/// does not look like a wedged engine.
pub fn abandon(why: &str) {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let had_request = pending.take().is_some();
    PENDING_FAST.store(false, Ordering::Release);
    drop(pending);
    if had_request {
        finish(Err(why.to_string()));
    }
}

fn finish(r: Result<String, String>) {
    *RESULT.lock().unwrap_or_else(|e| e.into_inner()) = Some(r);
}

/// Whether a capture is waiting, checked once per present: one atomic load, so
/// presenting never contends on the request's mutex.
pub fn pending() -> bool {
    PENDING_FAST.load(Ordering::Acquire)
}

#[repr(C)]
struct FenceCreateInfo {
    s_type: u32,
    next: *const c_void,
    flags: u32,
}

/// Device-level entry points, resolved through the host's
/// `vkGetDeviceProcAddr` once per capture.
struct DeviceFns {
    create_buffer: extern "C" fn(u64, *const BufferCreateInfo, *const c_void, *mut u64) -> i32,
    get_buffer_memory_requirements: extern "C" fn(u64, u64, *mut MemoryRequirements),
    allocate_memory: extern "C" fn(u64, *const MemoryAllocateInfo, *const c_void, *mut u64) -> i32,
    bind_buffer_memory: extern "C" fn(u64, u64, u64, u64) -> i32,
    create_command_pool: extern "C" fn(u64, *const CommandPoolCreateInfo, *const c_void, *mut u64) -> i32,
    reset_command_pool: extern "C" fn(u64, u64, u32) -> i32,
    allocate_command_buffers: extern "C" fn(u64, *const CommandBufferAllocateInfo, *mut u64) -> i32,
    begin_command_buffer: extern "C" fn(u64, *const CommandBufferBeginInfo) -> i32,
    cmd_pipeline_barrier:
        extern "C" fn(u64, u32, u32, u32, u32, *const c_void, u32, *const c_void, u32, *const ImageMemoryBarrier),
    cmd_copy_image_to_buffer: extern "C" fn(u64, u64, i32, u64, u32, *const BufferImageCopy),
    end_command_buffer: extern "C" fn(u64) -> i32,
    queue_submit: extern "C" fn(u64, u32, *const SubmitInfo, u64) -> i32,
    queue_wait_idle: extern "C" fn(u64) -> i32,
    cmd_copy_buffer_to_image: extern "C" fn(u64, u64, u64, i32, u32, *const BufferImageCopy),
    create_fence: extern "C" fn(u64, *const FenceCreateInfo, *const c_void, *mut u64) -> i32,
    get_fence_status: extern "C" fn(u64, u64) -> i32,
    reset_fences: extern "C" fn(u64, u32, *const u64) -> i32,
    wait_for_fences: extern "C" fn(u64, u32, *const u64, u32, u64) -> i32,
    destroy_fence: extern "C" fn(u64, u64, *const c_void),
    map_memory: extern "C" fn(u64, u64, u64, u64, u32, *mut *mut c_void) -> i32,
    unmap_memory: extern "C" fn(u64, u64),
    destroy_buffer: extern "C" fn(u64, u64, *const c_void),
    free_memory: extern "C" fn(u64, u64, *const c_void),
    destroy_command_pool: extern "C" fn(u64, u64, *const c_void),
}

/// One device-level entry point from the driver.
///
/// # Safety
/// `F` must be the signature the Vulkan specification gives `name`.
unsafe fn load<F: Copy>(
    gdpa: extern "C" fn(u64, *const std::ffi::c_char) -> *mut c_void,
    device: u64,
    name: &CStr,
) -> Result<F, String> {
    // SAFETY: the loader answers with a function for exactly this name, and
    // its type is the caller's contract.
    unsafe { fn_from_address(gdpa(device, name.as_ptr())) }
        .ok_or_else(|| format!("driver has no {}", name.to_string_lossy()))
}

/// Do the copy. Called from inside `vkQueuePresentKHR`, with the queue the
/// engine is presenting on and the image it is presenting.
pub fn capture(
    queue: u64,
    swapchain: u64,
    image_index: u32,
    get_device_proc_addr: extern "C" fn(u64, *const std::ffi::c_char) -> *mut c_void,
    get_physical_device_memory_properties: extern "C" fn(*mut c_void, *mut PhysicalDeviceMemoryProperties),
    physical_device: *mut c_void,
) {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let path = pending.take();
    PENDING_FAST.store(false, Ordering::Release);
    drop(pending);
    let Some(path) = path else { return };
    let r = do_capture(
        queue,
        swapchain,
        image_index,
        get_device_proc_addr,
        get_physical_device_memory_properties,
        physical_device,
        &path,
    );
    if let Err(ref e) = r {
        tracing::warn!(target: "vulkan", "capture failed: {e}");
    }
    finish(r);
}

fn do_capture(
    queue: u64,
    swapchain: u64,
    image_index: u32,
    gdpa: extern "C" fn(u64, *const std::ffi::c_char) -> *mut c_void,
    gpdmp: extern "C" fn(*mut c_void, *mut PhysicalDeviceMemoryProperties),
    physical_device: *mut c_void,
    path: &str,
) -> Result<String, String> {
    let target = frame_target(queue, swapchain, image_index, gdpa)?;
    copy_to_png(&target, gdpa, gpdmp, physical_device, path)
}

/// The image the engine is presenting, as a [`Target`]: the swapchain's own
/// list of images indexed by the present's `pImageIndices`, in the layout the
/// engine leaves it in.
pub fn frame_target(
    queue: u64,
    swapchain: u64,
    image_index: u32,
    gdpa: extern "C" fn(u64, *const std::ffi::c_char) -> *mut c_void,
) -> Result<Target, String> {
    let device = DEVICE.load(Ordering::Relaxed) as u64;
    let (width, height) = extent();
    if device == 0 || swapchain == 0 || width == 0 || height == 0 {
        return Err("no swapchain has been created yet".into());
    }

    // SAFETY: the annotation is this command's signature in the specification.
    let get_swapchain_images: extern "C" fn(u64, u64, *mut u32, *mut u64) -> i32 =
        unsafe { load(gdpa, device, c"vkGetSwapchainImagesKHR") }?;

    // The image being presented, by index into the swapchain's own list.
    let mut count = 0u32;
    if get_swapchain_images(device, swapchain, &mut count, std::ptr::null_mut()) != VK_SUCCESS {
        return Err("vkGetSwapchainImagesKHR failed to count".into());
    }
    let mut images = vec![0u64; count as usize];
    if get_swapchain_images(device, swapchain, &mut count, images.as_mut_ptr()) != VK_SUCCESS {
        return Err("vkGetSwapchainImagesKHR failed".into());
    }
    let image = *images
        .get(image_index as usize)
        .ok_or_else(|| format!("image index {image_index} is outside {count} swapchain images"))?;
    Ok(Target {
        device,
        queue,
        queue_family: QUEUE_FAMILY.load(Ordering::Relaxed) as u32,
        image,
        layout: LAYOUT_PRESENT_SRC_KHR,
        src_access: ACCESS_MEMORY_READ,
        layer: 0,
        rect: (0, 0, width, height),
        format: FORMAT.load(Ordering::Relaxed) as u32,
    })
}

/// One image to read back: where it is, the layout it is in and must be
/// left in, and which layer and rectangle of it.
pub struct Target {
    pub device: u64,
    pub queue: u64,
    pub queue_family: u32,
    pub image: u64,
    /// The layout the image is in now, and is put back into after the copy.
    pub layout: i32,
    /// What last touched it, for the barrier into the copy.
    pub src_access: u32,
    pub layer: u32,
    /// x, y, width, height.
    pub rect: (i32, i32, u32, u32),
    pub format: u32,
}

/// The capture an OpenXR frame takes (`guest::xr`): an image the engine has
/// just finished rendering into, read before it is released to the runtime.
/// Same one-at-a-time request as the present path's.
#[cfg(all(feature = "vr", target_arch = "x86_64"))]
pub fn capture_target(
    target: &Target,
    gdpa: extern "C" fn(u64, *const std::ffi::c_char) -> *mut c_void,
    gpdmp: extern "C" fn(*mut c_void, *mut PhysicalDeviceMemoryProperties),
    physical_device: *mut c_void,
) {
    let mut pending = PENDING.lock().unwrap_or_else(|e| e.into_inner());
    let path = pending.take();
    PENDING_FAST.store(false, Ordering::Release);
    drop(pending);
    let Some(path) = path else { return };
    let r = copy_to_png(target, gdpa, gpdmp, physical_device, &path);
    if let Err(ref e) = r {
        tracing::warn!(target: "vulkan", "capture failed: {e}");
    }
    finish(r);
}

/// Reads one image back into host memory, keeping what it allocated to do it:
/// [`Readback::new`] allocates and [`Readback::read`] records and submits.
///
/// Sized for one extent. A swapchain recreated at another size needs a new
/// `Readback`; reading a different rectangle is refused rather than overrun.
pub struct Readback {
    f: DeviceFns,
    device: u64,
    buffer: u64,
    memory: u64,
    pool: u64,
    cb: u64,
    /// The last [`Readback::write`]'s, 0 until there has been one.
    fence: u64,
    mapped: *const u8,
    size: usize,
    width: u32,
    height: u32,
}

// SAFETY: `mapped` points into device memory this value owns for its whole
// life and is only ever read through `&mut self`, so moving the value to
// another thread moves the only handle to it.
unsafe impl Send for Readback {}

impl Drop for Readback {
    fn drop(&mut self) {
        // Frees whatever `new` got as far as creating, in reverse. Handles are
        // zero until made, so a failure half way through allocation cleans up
        // exactly what exists and nothing else.
        if self.fence != 0 {
            // A write may still be running: at most a second, then free anyway.
            (self.f.wait_for_fences)(self.device, 1, &self.fence, 1, 1_000_000_000);
            (self.f.destroy_fence)(self.device, self.fence, std::ptr::null());
        }
        if !self.mapped.is_null() {
            (self.f.unmap_memory)(self.device, self.memory);
        }
        if self.pool != 0 {
            (self.f.destroy_command_pool)(self.device, self.pool, std::ptr::null());
        }
        if self.memory != 0 {
            (self.f.free_memory)(self.device, self.memory, std::ptr::null());
        }
        if self.buffer != 0 {
            (self.f.destroy_buffer)(self.device, self.buffer, std::ptr::null());
        }
    }
}

impl Readback {
    pub fn new(
        t: &Target,
        gdpa: extern "C" fn(u64, *const std::ffi::c_char) -> *mut c_void,
        gpdmp: extern "C" fn(*mut c_void, *mut PhysicalDeviceMemoryProperties),
        physical_device: *mut c_void,
    ) -> Result<Self, String> {
        let device = t.device;
        let (_, _, width, height) = t.rect;
        if device == 0 || t.image == 0 || width == 0 || height == 0 {
            return Err("no image to read".into());
        }
        // SAFETY: each field of `DeviceFns` is declared with the signature the
        // specification gives the command it is loaded from.
        let f = unsafe {
            DeviceFns {
                create_buffer: load(gdpa, device, c"vkCreateBuffer")?,
                get_buffer_memory_requirements: load(gdpa, device, c"vkGetBufferMemoryRequirements")?,
                allocate_memory: load(gdpa, device, c"vkAllocateMemory")?,
                bind_buffer_memory: load(gdpa, device, c"vkBindBufferMemory")?,
                create_command_pool: load(gdpa, device, c"vkCreateCommandPool")?,
                reset_command_pool: load(gdpa, device, c"vkResetCommandPool")?,
                allocate_command_buffers: load(gdpa, device, c"vkAllocateCommandBuffers")?,
                begin_command_buffer: load(gdpa, device, c"vkBeginCommandBuffer")?,
                cmd_pipeline_barrier: load(gdpa, device, c"vkCmdPipelineBarrier")?,
                cmd_copy_image_to_buffer: load(gdpa, device, c"vkCmdCopyImageToBuffer")?,
                end_command_buffer: load(gdpa, device, c"vkEndCommandBuffer")?,
                queue_submit: load(gdpa, device, c"vkQueueSubmit")?,
                queue_wait_idle: load(gdpa, device, c"vkQueueWaitIdle")?,
                map_memory: load(gdpa, device, c"vkMapMemory")?,
                unmap_memory: load(gdpa, device, c"vkUnmapMemory")?,
                destroy_buffer: load(gdpa, device, c"vkDestroyBuffer")?,
                free_memory: load(gdpa, device, c"vkFreeMemory")?,
                destroy_command_pool: load(gdpa, device, c"vkDestroyCommandPool")?,
                cmd_copy_buffer_to_image: load(gdpa, device, c"vkCmdCopyBufferToImage")?,
                create_fence: load(gdpa, device, c"vkCreateFence")?,
                get_fence_status: load(gdpa, device, c"vkGetFenceStatus")?,
                reset_fences: load(gdpa, device, c"vkResetFences")?,
                wait_for_fences: load(gdpa, device, c"vkWaitForFences")?,
                destroy_fence: load(gdpa, device, c"vkDestroyFence")?,
            }
        };
        let mut rb = Readback {
            f,
            device,
            buffer: 0,
            memory: 0,
            pool: 0,
            cb: 0,
            fence: 0,
            mapped: std::ptr::null(),
            // Four bytes a pixel: every swapchain format on this path is 32-bit
            // BGRA or RGBA, and `FORMAT` says which.
            size: width as usize * height as usize * 4,
            width,
            height,
        };
        let bci = BufferCreateInfo {
            s_type: ST_BUFFER_CREATE_INFO,
            _pad: 0,
            next: std::ptr::null(),
            flags: 0,
            _pad2: 0,
            size: rb.size as u64,
            usage: BUFFER_USAGE_TRANSFER_SRC | BUFFER_USAGE_TRANSFER_DST,
            sharing_mode: 0,
            queue_family_index_count: 0,
            _pad3: 0,
            queue_family_indices: std::ptr::null(),
        };
        let mut buffer = 0u64;
        if (rb.f.create_buffer)(device, &bci, std::ptr::null(), &mut buffer) != VK_SUCCESS {
            return Err("vkCreateBuffer failed".into());
        }
        rb.buffer = buffer;

        let mut req = MemoryRequirements { size: 0, alignment: 0, memory_type_bits: 0, _pad: 0 };
        (rb.f.get_buffer_memory_requirements)(device, buffer, &mut req);

        let mut props = PhysicalDeviceMemoryProperties {
            memory_type_count: 0,
            memory_types: [MemoryType { property_flags: 0, heap_index: 0 }; 32],
            memory_heap_count: 0,
            memory_heaps: [[0; 2]; 16],
        };
        (gpdmp)(physical_device, &mut props);
        let wanted = MEMORY_HOST_VISIBLE | MEMORY_HOST_COHERENT;
        let type_index = (0..props.memory_type_count)
            .find(|i| {
                req.memory_type_bits & (1 << i) != 0
                    && props.memory_types[*i as usize].property_flags & wanted == wanted
            })
            .ok_or("no host-visible coherent memory type accepts this buffer")?;

        let mai = MemoryAllocateInfo {
            s_type: ST_MEMORY_ALLOCATE_INFO,
            _pad: 0,
            next: std::ptr::null(),
            allocation_size: req.size,
            memory_type_index: type_index,
            _pad2: 0,
        };
        let mut memory = 0u64;
        if (rb.f.allocate_memory)(device, &mai, std::ptr::null(), &mut memory) != VK_SUCCESS {
            return Err("vkAllocateMemory failed".into());
        }
        rb.memory = memory;
        if (rb.f.bind_buffer_memory)(device, buffer, memory, 0) != VK_SUCCESS {
            return Err("vkBindBufferMemory failed".into());
        }

        let pool_ci = CommandPoolCreateInfo {
            s_type: ST_COMMAND_POOL_CREATE_INFO,
            _pad: 0,
            next: std::ptr::null(),
            flags: POOL_TRANSIENT,
            queue_family_index: t.queue_family,
        };
        let mut pool = 0u64;
        if (rb.f.create_command_pool)(device, &pool_ci, std::ptr::null(), &mut pool) != VK_SUCCESS {
            return Err("vkCreateCommandPool failed".into());
        }
        rb.pool = pool;

        let cb_ai = CommandBufferAllocateInfo {
            s_type: ST_COMMAND_BUFFER_ALLOCATE_INFO,
            _pad: 0,
            next: std::ptr::null(),
            command_pool: pool,
            level: 0,
            command_buffer_count: 1,
        };
        let mut cb = 0u64;
        if (rb.f.allocate_command_buffers)(device, &cb_ai, &mut cb) != VK_SUCCESS {
            return Err("vkAllocateCommandBuffers failed".into());
        }
        rb.cb = cb;

        // Mapped once and left mapped. The memory is host-coherent, so nothing
        // needs invalidating between reads.
        let mut ptr: *mut c_void = std::ptr::null_mut();
        if (rb.f.map_memory)(device, memory, 0, rb.size as u64, 0, &mut ptr) != VK_SUCCESS || ptr.is_null() {
            return Err("vkMapMemory failed".into());
        }
        rb.mapped = ptr as *const u8;
        Ok(rb)
    }

    /// Copy `t` into the mapped buffer and return the pixels, which are valid
    /// until the next call.
    pub fn read(&mut self, queue: u64, t: &Target) -> Result<&[u8], String> {
        let (x, y, width, height) = t.rect;
        if (width, height) != (self.width, self.height) {
            return Err(format!(
                "readback was sized {}x{} and was asked for {width}x{height}",
                self.width, self.height
            ));
        }
        let (image, cb) = (t.image, self.cb);
        let f = &self.f;
        // Transient pool and one-time-submit buffer, so reset before recording
        // again. A driver may tolerate the invalid reuse only the first time.
        if (f.reset_command_pool)(self.device, self.pool, 0) != VK_SUCCESS {
            return Err("vkResetCommandPool failed".into());
        }

        let begin = CommandBufferBeginInfo {
            s_type: ST_COMMAND_BUFFER_BEGIN_INFO,
            _pad: 0,
            next: std::ptr::null(),
            flags: CMD_BUFFER_ONE_TIME_SUBMIT,
            _pad2: 0,
            inheritance_info: std::ptr::null(),
        };
        if (f.begin_command_buffer)(cb, &begin) != VK_SUCCESS {
            return Err("vkBeginCommandBuffer failed".into());
        }

        // The image arrives in PRESENT_SRC and must go back to it, because the
        // present this capture sits inside is about to use it.
        let to_src = ImageMemoryBarrier {
            s_type: ST_IMAGE_MEMORY_BARRIER,
            _pad: 0,
            next: std::ptr::null(),
            src_access_mask: t.src_access,
            dst_access_mask: ACCESS_TRANSFER_READ,
            old_layout: t.layout,
            new_layout: LAYOUT_TRANSFER_SRC_OPTIMAL,
            src_queue_family_index: QUEUE_FAMILY_IGNORED,
            dst_queue_family_index: QUEUE_FAMILY_IGNORED,
            image,
            subresource: ImageSubresourceRange {
                aspect_mask: ASPECT_COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: t.layer,
                layer_count: 1,
            },
            _pad2: 0,
        };
        (f.cmd_pipeline_barrier)(
            cb,
            // All commands rather than transfer: on the OpenXR path the last
            // writer is the engine's colour attachment output, not a transfer.
            STAGE_ALL_COMMANDS,
            STAGE_TRANSFER,
            0,
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            1,
            &to_src,
        );

        let region = BufferImageCopy {
            buffer_offset: 0,
            buffer_row_length: 0,
            buffer_image_height: 0,
            image_subresource: ImageSubresourceLayers {
                aspect_mask: ASPECT_COLOR,
                mip_level: 0,
                base_array_layer: t.layer,
                layer_count: 1,
            },
            image_offset: [x, y, 0],
            image_extent: [width, height, 1],
        };
        (f.cmd_copy_image_to_buffer)(cb, image, LAYOUT_TRANSFER_SRC_OPTIMAL, self.buffer, 1, &region);

        let back = ImageMemoryBarrier {
            src_access_mask: ACCESS_TRANSFER_READ,
            dst_access_mask: ACCESS_MEMORY_READ,
            old_layout: LAYOUT_TRANSFER_SRC_OPTIMAL,
            new_layout: t.layout,
            ..to_src
        };
        (f.cmd_pipeline_barrier)(
            cb,
            STAGE_TRANSFER,
            STAGE_TRANSFER,
            0,
            0,
            std::ptr::null(),
            0,
            std::ptr::null(),
            1,
            &back,
        );
        if (f.end_command_buffer)(cb) != VK_SUCCESS {
            return Err("vkEndCommandBuffer failed".into());
        }

        let submit = SubmitInfo {
            s_type: ST_SUBMIT_INFO,
            _pad: 0,
            next: std::ptr::null(),
            wait_semaphore_count: 0,
            _pad2: 0,
            wait_semaphores: std::ptr::null(),
            wait_dst_stage_mask: std::ptr::null(),
            command_buffer_count: 1,
            _pad3: 0,
            command_buffers: &cb,
            signal_semaphore_count: 0,
            _pad4: 0,
            signal_semaphores: std::ptr::null(),
        };
        if (f.queue_submit)(queue, 1, &submit, 0) != VK_SUCCESS {
            return Err("vkQueueSubmit failed".into());
        }
        if (f.queue_wait_idle)(queue) != VK_SUCCESS {
            return Err("vkQueueWaitIdle failed, so the copy may not be there".into());
        }
        // SAFETY: `mapped` is `size` bytes of host-coherent memory that this
        // value keeps mapped, and the copy above has completed because the
        // queue was waited on.
        Ok(unsafe { std::slice::from_raw_parts(self.mapped, self.size) })
    }

    /// The other way: copy `pixels` over the whole of `t`, which is left in
    /// `t.layout`. Unlike [`Self::read`] it never waits on the queue: false, and
    /// nothing done, while the last write is still running. Not to be mixed with
    /// `read` on one `Readback`, which does not wait for a write's fence before
    /// resetting the pool.
    pub fn write(&mut self, queue: u64, t: &Target, pixels: &[u8]) -> Result<bool, String> {
        let (x, y, width, height) = t.rect;
        if (width, height) != (self.width, self.height) || pixels.len() != self.size {
            return Err(format!("staging was sized {}x{}", self.width, self.height));
        }
        let (device, cb, f) = (self.device, self.cb, &self.f);
        if self.fence == 0 {
            let info = FenceCreateInfo { s_type: ST_FENCE_CREATE_INFO, next: std::ptr::null(), flags: FENCE_SIGNALED };
            if (f.create_fence)(device, &info, std::ptr::null(), &mut self.fence) != VK_SUCCESS {
                return Err("vkCreateFence failed".into());
            }
        }
        if (f.get_fence_status)(device, self.fence) != VK_SUCCESS {
            return Ok(false);
        }
        (f.reset_fences)(device, 1, &self.fence);
        // SAFETY: `mapped` is `size` bytes of host-coherent memory, and the fence
        // says nothing on the GPU is reading it.
        unsafe { std::ptr::copy_nonoverlapping(pixels.as_ptr(), self.mapped as *mut u8, self.size) };
        (f.reset_command_pool)(device, self.pool, 0);
        let begin = CommandBufferBeginInfo {
            s_type: ST_COMMAND_BUFFER_BEGIN_INFO,
            _pad: 0,
            next: std::ptr::null(),
            flags: CMD_BUFFER_ONE_TIME_SUBMIT,
            _pad2: 0,
            inheritance_info: std::ptr::null(),
        };
        (f.begin_command_buffer)(cb, &begin);
        // All of it is overwritten, so what it held is not kept.
        let to_dst = ImageMemoryBarrier {
            s_type: ST_IMAGE_MEMORY_BARRIER,
            _pad: 0,
            next: std::ptr::null(),
            src_access_mask: t.src_access,
            dst_access_mask: ACCESS_TRANSFER_WRITE,
            old_layout: LAYOUT_UNDEFINED,
            new_layout: LAYOUT_TRANSFER_DST_OPTIMAL,
            src_queue_family_index: QUEUE_FAMILY_IGNORED,
            dst_queue_family_index: QUEUE_FAMILY_IGNORED,
            image: t.image,
            subresource: ImageSubresourceRange {
                aspect_mask: ASPECT_COLOR,
                base_mip_level: 0,
                level_count: 1,
                base_array_layer: t.layer,
                layer_count: 1,
            },
            _pad2: 0,
        };
        let barrier = |from, to, b: &ImageMemoryBarrier| {
            (f.cmd_pipeline_barrier)(cb, from, to, 0, 0, std::ptr::null(), 0, std::ptr::null(), 1, b);
        };
        barrier(STAGE_ALL_COMMANDS, STAGE_TRANSFER, &to_dst);
        let region = BufferImageCopy {
            buffer_offset: 0,
            buffer_row_length: 0,
            buffer_image_height: 0,
            image_subresource: ImageSubresourceLayers {
                aspect_mask: ASPECT_COLOR,
                mip_level: 0,
                base_array_layer: t.layer,
                layer_count: 1,
            },
            image_offset: [x, y, 0],
            image_extent: [width, height, 1],
        };
        (f.cmd_copy_buffer_to_image)(cb, self.buffer, t.image, LAYOUT_TRANSFER_DST_OPTIMAL, 1, &region);
        let back = ImageMemoryBarrier {
            src_access_mask: ACCESS_TRANSFER_WRITE,
            dst_access_mask: ACCESS_MEMORY_READ,
            old_layout: LAYOUT_TRANSFER_DST_OPTIMAL,
            new_layout: t.layout,
            ..to_dst
        };
        barrier(STAGE_TRANSFER, STAGE_ALL_COMMANDS, &back);
        (f.end_command_buffer)(cb);
        let submit = SubmitInfo {
            s_type: ST_SUBMIT_INFO,
            _pad: 0,
            next: std::ptr::null(),
            wait_semaphore_count: 0,
            _pad2: 0,
            wait_semaphores: std::ptr::null(),
            wait_dst_stage_mask: std::ptr::null(),
            command_buffer_count: 1,
            _pad3: 0,
            command_buffers: &cb,
            signal_semaphore_count: 0,
            _pad4: 0,
            signal_semaphores: std::ptr::null(),
        };
        if (f.queue_submit)(queue, 1, &submit, self.fence) != VK_SUCCESS {
            // Reset above and now never signalled, so the next write makes its own.
            (f.destroy_fence)(device, self.fence, std::ptr::null());
            self.fence = 0;
            return Err("vkQueueSubmit failed".into());
        }
        Ok(true)
    }
}

fn copy_to_png(
    t: &Target,
    gdpa: extern "C" fn(u64, *const std::ffi::c_char) -> *mut c_void,
    gpdmp: extern "C" fn(*mut c_void, *mut PhysicalDeviceMemoryProperties),
    physical_device: *mut c_void,
    path: &str,
) -> Result<String, String> {
    let (_, _, width, height) = t.rect;
    let mut rb = Readback::new(t, gdpa, gpdmp, physical_device)?;
    let pixels = rb.read(t.queue, t)?;
    write_png(path, width, height, pixels, t.format).map(|_| format!("{path} {width}x{height}"))
}

/// Whether a swapchain format stores blue first. 44/50 are
/// B8G8R8A8_UNORM/SRGB, 37/43 are R8G8B8A8_UNORM/SRGB; anything else is
/// reported, since swapped red and blue would look plausible.
pub fn is_bgra(format: u32) -> Result<bool, String> {
    match format {
        44 | 50 => Ok(true),
        37 | 43 => Ok(false),
        other => Err(format!("unhandled swapchain format {other}")),
    }
}

/// Write the pixels out as a PNG. It uses zlib's "stored" block form, which
/// needs no deflate dependency (about 9 MB at 1920x1200).
fn write_png(path: &str, width: u32, height: u32, pixels: &[u8], format: u32) -> Result<(), String> {
    let bgra = is_bgra(format)?;

    let mut raw = Vec::with_capacity((width as usize * 3 + 1) * height as usize);
    for y in 0..height as usize {
        raw.push(0u8); // filter: none
        let row = &pixels[y * width as usize * 4..][..width as usize * 4];
        for px in row.as_chunks::<4>().0 {
            if bgra {
                raw.extend_from_slice(&[px[2], px[1], px[0]]);
            } else {
                raw.extend_from_slice(&[px[0], px[1], px[2]]);
            }
        }
    }

    let mut png = Vec::new();
    png.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit, truecolour
    chunk(&mut png, b"IHDR", &ihdr);
    chunk(&mut png, b"IDAT", &zlib_stored(&raw));
    chunk(&mut png, b"IEND", &[]);
    std::fs::write(path, png).map_err(|e| format!("writing {path}: {e}"))
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut c = crc32(kind);
    c = crc32_continue(c, data);
    out.extend_from_slice(&c.to_be_bytes());
}

/// zlib stream whose deflate blocks are all "stored", i.e. uncompressed.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01];
    let mut i = 0;
    while i < data.len() {
        let n = usize::min(65535, data.len() - i);
        let last = if i + n >= data.len() { 1 } else { 0 };
        out.push(last);
        out.extend_from_slice(&(n as u16).to_le_bytes());
        out.extend_from_slice(&(!(n as u16)).to_le_bytes());
        out.extend_from_slice(&data[i..i + n]);
        i += n;
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for &x in data {
        a = (a + x as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn crc_table() -> &'static [u32; 256] {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut t = [0u32; 256];
        for (n, e) in t.iter_mut().enumerate() {
            let mut c = n as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *e = c;
        }
        t
    })
}

fn crc32(data: &[u8]) -> u32 {
    // `prev` is a finished CRC, so a first call passes 0.
    crc32_continue(0, data)
}

/// PNG's CRC is over the type and the data together, so it has to be resumable.
fn crc32_continue(prev: u32, data: &[u8]) -> u32 {
    let t = crc_table();
    let mut c = prev ^ 0xffff_ffff;
    for &x in data {
        c = t[((c ^ x as u32) & 0xff) as usize] ^ (c >> 8);
    }
    c ^ 0xffff_ffff
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The published check values, so the checksums are held to the standards
    /// rather than to themselves.
    #[test]
    fn the_checksums_are_the_standard_ones() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(crc32_continue(crc32(b"1234"), b"56789"), 0xcbf4_3926);
        assert_eq!(adler32(b"Wikipedia"), 0x11e6_0398);
    }

    /// Split a PNG into its chunks, checking each one's length and CRC.
    fn chunks(png: &[u8]) -> Vec<(&[u8], &[u8])> {
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let (mut rest, mut out) = (&png[8..], Vec::new());
        while !rest.is_empty() {
            let n = u32::from_be_bytes(rest[..4].try_into().unwrap()) as usize;
            assert_eq!(rest[8 + n..12 + n], crc32(&rest[4..8 + n]).to_be_bytes());
            out.push((&rest[4..8], &rest[8..8 + n]));
            rest = &rest[12 + n..];
        }
        out
    }

    /// Undo a zlib stream of stored blocks.
    fn unstore(z: &[u8]) -> Vec<u8> {
        assert_eq!(u16::from_be_bytes([z[0], z[1]]) % 31, 0, "zlib header check");
        let (mut i, mut out) = (2, Vec::new());
        loop {
            let last = z[i];
            assert!(last <= 1, "not a stored block");
            let n = u16::from_le_bytes([z[i + 1], z[i + 2]]);
            assert_eq!(!n, u16::from_le_bytes([z[i + 3], z[i + 4]]));
            out.extend_from_slice(&z[i + 5..][..n as usize]);
            i += 5 + n as usize;
            if last == 1 {
                break;
            }
        }
        assert_eq!(z[i..], adler32(&out).to_be_bytes(), "the checksum ends the stream");
        out
    }

    /// Both channel orders must give the same picture, at a size past the
    /// 65,535 bytes one stored block holds, which every real frame is.
    #[test]
    fn a_frame_larger_than_one_block_is_written_with_its_colours_right() {
        let (w, h) = (200u32, 120u32);
        let rgb = |x: u32, y: u32| [x as u8, y as u8, 200];
        let mut want = Vec::new();
        let (mut rgba, mut bgra) = (Vec::new(), Vec::new());
        for y in 0..h {
            want.push(0);
            for x in 0..w {
                let [r, g, b] = rgb(x, y);
                want.extend_from_slice(&[r, g, b]);
                rgba.extend_from_slice(&[r, g, b, 7]);
                bgra.extend_from_slice(&[b, g, r, 7]);
            }
        }
        assert!(want.len() > 65535);

        let path = std::env::temp_dir().join(format!("cordial-capture-{}.png", std::process::id()));
        let path = path.to_str().unwrap();
        for (format, pixels) in [(37, &rgba), (43, &rgba), (44, &bgra), (50, &bgra)] {
            write_png(path, w, h, pixels, format).unwrap();
            let png = std::fs::read(path).unwrap();
            let parts = chunks(&png);
            assert_eq!(parts.iter().map(|p| p.0).collect::<Vec<_>>(), [b"IHDR", b"IDAT", b"IEND"]);
            assert_eq!(parts[0].1, [0, 0, 0, 200, 0, 0, 0, 120, 8, 2, 0, 0, 0]);
            assert!(unstore(parts[1].1) == want, "format {format} changed the picture");
        }
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn an_unknown_format_is_refused_and_writes_nothing() {
        let path = std::env::temp_dir().join(format!("cordial-capture-bad-{}.png", std::process::id()));
        assert!(write_png(path.to_str().unwrap(), 1, 1, &[0; 4], 64).is_err());
        assert!(!path.exists());
    }
}
