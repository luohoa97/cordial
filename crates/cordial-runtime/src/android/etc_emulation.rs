//! ETC2 and EAC on drivers that cannot sample them: images are created in another
//! format and uploads are decoded or re-encoded on the way (ADR-049).

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{
    AtomicI64, AtomicPtr, AtomicU64, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::Release,
};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, RwLock};

use super::etc_decode::EtcFormat;
use super::glcount;
use super::hitch::{timed, Call};
use crate::ffi_util::{fn_from_address, HostFn};
use copy::{
    cmd_blit_image, cmd_blit_image2, cmd_copy_buffer_to_image, cmd_copy_buffer_to_image2, cmd_copy_image,
    cmd_copy_image2, cmd_copy_image_to_buffer, cmd_copy_image_to_buffer2, copy_source_bytes, CopyBufferToImageFn,
};
use decode_pool::{hash, run_job};
use features::{
    bc_for, get_features, get_features2, get_format_props2, get_image_format_props, get_image_format_props2,
    host_features, image_request_ok, ImageFormatPropsFn,
};
pub use features::{emulate_for, patch_format_properties, strip_device_features, Stripped};

mod copy;
mod decode_pool;
mod features;
mod gpu;

const VK_SUCCESS: i32 = 0;
const VK_ERROR_OUT_OF_DEVICE_MEMORY: i32 = -2;
const VK_ERROR_INITIALIZATION_FAILED: i32 = -3;
const VK_ERROR_FORMAT_NOT_SUPPORTED: i32 = -11;

const ST_BUFFER_CREATE_INFO: u32 = 12;
const ST_MEMORY_ALLOCATE_INFO: u32 = 5;
const ST_IMAGE_FORMAT_LIST_CREATE_INFO: u32 = 1_000_147_000;
const ST_BUFFER_USAGE_FLAGS_2_CREATE_INFO: u32 = 1_000_470_000;

const FEATURE_BC: usize = 22;

const BUFFER_USAGE_TRANSFER_SRC: u32 = 0x1;
const MEMORY_DEVICE_LOCAL: u32 = 0x1;
const MEMORY_HOST_VISIBLE: u32 = 0x2;
const MEMORY_HOST_COHERENT: u32 = 0x4;
const MEMORY_HOST_CACHED: u32 = 0x8;
const WHOLE_SIZE: u64 = u64::MAX;

const STAGING_CHUNK: u64 = 8 << 20;
const STAGING_ALIGN: u64 = 16;
const MAX_POOLED_STAGING_BYTES: u64 = 64 << 20;
const MAX_POOLED_CHUNK_BYTES: u64 = 16 << 20;

pub fn disabled() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("CORDIAL_NO_ETC_EMULATION").is_some_and(|v| v != "0"))
}

/// `CORDIAL_FORCE_ETC_EMULATION=1`: emulate on a driver with native ETC2 too, to
/// compare native and decoded output without NVIDIA hardware.
/// `CORDIAL_NO_ETC_EMULATION` wins.
pub fn forced() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_FORCE_ETC_EMULATION").is_some_and(|v| v != "0"))
}

fn trace(args: std::fmt::Arguments<'_>) {
    crate::android::trace(format_args!("vulkan-etc: {args}"));
}

fn unhandled(args: std::fmt::Arguments<'_>) {
    glcount::ETC_UNHANDLED.fetch_add(1, Relaxed);
    trace(format_args!("UNHANDLED {args}"));
}

pub fn etc_format(format: u32) -> Option<(EtcFormat, u32, &'static str)> {
    Some(match format {
        147 => (EtcFormat::Rgb8, 37, "ETC2_R8G8B8_UNORM"),
        148 => (EtcFormat::Rgb8, 43, "ETC2_R8G8B8_SRGB"),
        149 => (EtcFormat::Rgb8A1, 37, "ETC2_R8G8B8A1_UNORM"),
        150 => (EtcFormat::Rgb8A1, 43, "ETC2_R8G8B8A1_SRGB"),
        151 => (EtcFormat::Rgba8, 37, "ETC2_R8G8B8A8_UNORM"),
        152 => (EtcFormat::Rgba8, 43, "ETC2_R8G8B8A8_SRGB"),
        153 => (EtcFormat::R11, 70, "EAC_R11_UNORM"),
        154 => (EtcFormat::R11Signed, 71, "EAC_R11_SNORM"),
        155 => (EtcFormat::Rg11, 77, "EAC_R11G11_UNORM"),
        156 => (EtcFormat::Rg11Signed, 78, "EAC_R11G11_SNORM"),
        _ => return None,
    })
}

/// The BC format an ETC2 format is re-encoded as when the driver has BC (issue
/// #292), each the same block size as the ETC2 it replaces. EAC stays on its
/// 16-bit substitute, because BC4 and BC5 would drop it from 11 bits to 8.
fn bc_format(format: u32) -> Option<u32> {
    Some(match format {
        147 => 131, // BC1_RGB_UNORM
        148 => 132, // BC1_RGB_SRGB
        149 => 133, // BC1_RGBA_UNORM
        150 => 134, // BC1_RGBA_SRGB
        151 => 137, // BC3_UNORM
        152 => 138, // BC3_SRGB
        _ => return None,
    })
}

/// [`etc_format`] with the substitute the device will actually be given.
fn etc_format_on(format: u32, bc: bool) -> Option<(EtcFormat, u32, &'static str)> {
    let (kind, sub, name) = etc_format(format)?;
    Some((kind, bc.then(|| bc_format(format)).flatten().unwrap_or(sub), name))
}

/// Holds the `vendor:device` of the card that last ran out of video memory, so
/// that another card does not inherit it. Deleting it forgets.
fn ran_out_marker() -> PathBuf {
    cordial_update::store::data_root().join("video-memory-ran-out")
}

fn remember_ran_out(marker: &Path, card: &str) -> std::io::Result<()> {
    if let Some(dir) = marker.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(marker, format!("{card}\n"))
}

/// `VkPhysicalDeviceMemoryProperties`: the type count, 32 eight-byte memory
/// types (flags, heap index), the heap count at 260 and sixteen 16-byte heaps
/// (size, flags) from 264.
type MemoryProperties = [u8; 520];

fn memory_properties(pd: *mut c_void) -> Option<MemoryProperties> {
    let f: extern "C" fn(*mut c_void, *mut c_void) =
        // SAFETY: the specification's signature for this name.
        unsafe { fn_from_address(super::vulkan::host_instance_proc(c"vkGetPhysicalDeviceMemoryProperties")) }?;
    let mut raw = [0u8; 520];
    f(pd, raw.as_mut_ptr() as *mut c_void);
    Some(raw)
}

/// The index and size of the largest device-local heap, which is the card's own
/// memory on a discrete GPU and the carve-out on an integrated one.
fn largest_device_local_heap(raw: &MemoryProperties) -> Option<(u32, u64)> {
    let base = raw.as_ptr() as *const c_void;
    let heaps = rd::<u32>(base, 260).min(16);
    (0..heaps)
        .filter(|&i| rd::<u32>(base, 264 + i as usize * 16 + 8) & 1 != 0) // VK_MEMORY_HEAP_DEVICE_LOCAL_BIT
        .map(|i| (i, rd::<u64>(base, 264 + i as usize * 16)))
        .max_by_key(|&(_, size)| size)
}

/// A bit for each memory type that lives in the card's own memory. The 256 MiB
/// window of a card without resizable BAR is a heap of its own, and filling it
/// is not running out of video memory.
fn video_memory_types(raw: &MemoryProperties) -> u32 {
    let Some((heap, _)) = largest_device_local_heap(raw) else { return 0 };
    let base = raw.as_ptr() as *const c_void;
    let types = rd::<u32>(base, 0).min(32) as usize;
    (0..types).filter(|i| rd::<u32>(base, 4 + i * 8 + 4) == heap).fold(0, |bits, i| bits | 1 << i)
}

fn rd<T: Copy>(base: *const c_void, offset: usize) -> T {
    // SAFETY: not checked here. Every caller must pass a Vulkan structure the engine or
    // the driver filled and an offset inside it, from the 64-bit layout in the Vulkan
    // headers.
    unsafe { std::ptr::read_unaligned((base as *const u8).add(offset) as *const T) }
}

fn slice<'a>(base: *const c_void, len: usize) -> &'a [u8] {
    // SAFETY: not checked here. Every caller must pass memory that stays mapped while it
    // uses the slice, and a length inside the mapping.
    unsafe { std::slice::from_raw_parts(base as *const u8, len) }
}

fn slice_mut<'a>(base: *mut c_void, len: usize) -> &'a mut [u8] {
    // SAFETY: as `slice`, and nothing else may touch the range meanwhile.
    unsafe { std::slice::from_raw_parts_mut(base as *mut u8, len) }
}

fn chain_find(mut node: *const c_void, s_type: u32) -> *const c_void {
    while !node.is_null() {
        if rd::<u32>(node, 0) == s_type {
            return node;
        }
        node = rd::<*const c_void>(node, 8);
    }
    std::ptr::null()
}

macro_rules! slots {
    ($($name:ident: $signature:ty),* $(,)?) => { $(static $name: HostFn<$signature> = HostFn::new();)* };
}

// Each has the specification's signature for the command it is named after.
slots!(
    H_FEATURES: extern "C" fn(*mut c_void, *mut u32),
    H_FEATURES2: extern "C" fn(*mut c_void, *mut c_void),
    H_FORMAT_PROPS2: extern "C" fn(*mut c_void, u32, *mut c_void),
    H_IMAGE_FORMAT_PROPS: ImageFormatPropsFn,
    H_IMAGE_FORMAT_PROPS2: extern "C" fn(*mut c_void, *const c_void, *mut c_void) -> i32,
    H_CREATE_IMAGE: extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut u64) -> i32,
    H_DEVICE_IMAGE_REQS: extern "C" fn(*mut c_void, *const c_void, *mut c_void),
    H_DEVICE_IMAGE_SPARSE_REQS: extern "C" fn(*mut c_void, *const c_void, *mut u32, *mut c_void),
    H_DESTROY_IMAGE: extern "C" fn(*mut c_void, u64, *const c_void),
    H_CREATE_IMAGE_VIEW: extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut u64) -> i32,
    H_CMD_COPY_BUFFER_TO_IMAGE: CopyBufferToImageFn,
    H_CMD_COPY_BUFFER_TO_IMAGE2: extern "C" fn(*mut c_void, *const c_void),
    H_CMD_COPY_IMAGE: extern "C" fn(*mut c_void, u64, i32, u64, i32, u32, *const c_void),
    H_CMD_COPY_IMAGE2: extern "C" fn(*mut c_void, *const c_void),
    H_CMD_BLIT_IMAGE: extern "C" fn(*mut c_void, u64, i32, u64, i32, u32, *const c_void, i32),
    H_CMD_BLIT_IMAGE2: extern "C" fn(*mut c_void, *const c_void),
    H_CMD_COPY_IMAGE_TO_BUFFER: extern "C" fn(*mut c_void, u64, i32, u64, u32, *const c_void),
    H_CMD_COPY_IMAGE_TO_BUFFER2: extern "C" fn(*mut c_void, *const c_void),
    H_CREATE_BUFFER: extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut u64) -> i32,
    H_BIND_BUFFER_MEMORY: extern "C" fn(*mut c_void, u64, u64, u64) -> i32,
    H_BIND_BUFFER_MEMORY2: extern "C" fn(*mut c_void, u32, *const c_void) -> i32,
    H_DESTROY_BUFFER: extern "C" fn(*mut c_void, u64, *const c_void),
    H_MAP_MEMORY: extern "C" fn(*mut c_void, u64, u64, u64, u32, *mut *mut c_void) -> i32,
    H_MAP_MEMORY2: extern "C" fn(*mut c_void, *const c_void, *mut *mut c_void) -> i32,
    H_UNMAP_MEMORY: extern "C" fn(*mut c_void, u64),
    H_ALLOCATE_MEMORY: extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut u64) -> i32,
    H_FREE_MEMORY: extern "C" fn(*mut c_void, u64, *const c_void),
    H_QUEUE_SUBMIT: extern "C" fn(*mut c_void, u32, *const c_void, u64) -> i32,
    H_QUEUE_SUBMIT2: extern "C" fn(*mut c_void, u32, *const c_void, u64) -> i32,
    H_CREATE_COMMAND_POOL: extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut u64) -> i32,
    H_ALLOCATE_COMMAND_BUFFERS: extern "C" fn(*mut c_void, *const c_void, *mut usize) -> i32,
    H_BEGIN_COMMAND_BUFFER: extern "C" fn(*mut c_void, *const c_void) -> i32,
    H_RESET_COMMAND_BUFFER: extern "C" fn(*mut c_void, u32) -> i32,
    H_FREE_COMMAND_BUFFERS: extern "C" fn(*mut c_void, u64, u32, *const usize),
    H_RESET_COMMAND_POOL: extern "C" fn(*mut c_void, u64, u32) -> i32,
    H_DESTROY_COMMAND_POOL: extern "C" fn(*mut c_void, u64, *const c_void),
    H_DESTROY_DEVICE: extern "C" fn(*mut c_void, *const c_void),
);

/// Devices created on an emulating physical device. Recorded even if the staging
/// calls could not be resolved: the engine was told ETC2 works, so a call that
/// cannot be served must fail, not reach the driver with an ETC format.
static EMULATING: Mutex<Vec<usize>> = Mutex::new(Vec::new());

fn emulating() -> MutexGuard<'static, Vec<usize>> {
    EMULATING.lock().unwrap_or_else(|e| e.into_inner())
}

fn device_emulates(device: *mut c_void) -> bool {
    !device.is_null() && emulating().contains(&(device as usize))
}

/// `device` is null from `vkGetInstanceProcAddr`, which cannot know which device
/// a pointer will serve, so it stays hooked and each hook forwards for a device
/// that is not emulating. A non-emulating device otherwise gets the driver's own
/// function.
///
/// # Safety
/// `host`, if not null, must be the loader's answer for `name`.
pub unsafe fn hook(name: &[u8], host: *mut c_void, device: *mut c_void) -> Option<*mut c_void> {
    if host.is_null() || (disabled() && !crate::android::tracing()) {
        return None;
    }
    if !device.is_null() && !device_emulates(device) && !crate::android::tracing() {
        return None;
    }
    // SAFETY: the caller's contract; each slot has the signature of its arm's name.
    let ours = unsafe {
        match name {
            b"vkGetPhysicalDeviceFeatures" => H_FEATURES.hook(host, get_features as *const ()),
            b"vkGetPhysicalDeviceFeatures2" | b"vkGetPhysicalDeviceFeatures2KHR" => {
                H_FEATURES2.hook(host, get_features2 as *const ())
            }
            b"vkGetPhysicalDeviceFormatProperties2" | b"vkGetPhysicalDeviceFormatProperties2KHR" => {
                H_FORMAT_PROPS2.hook(host, get_format_props2 as *const ())
            }
            b"vkGetPhysicalDeviceImageFormatProperties" => {
                H_IMAGE_FORMAT_PROPS.hook(host, get_image_format_props as *const ())
            }
            b"vkGetPhysicalDeviceImageFormatProperties2" | b"vkGetPhysicalDeviceImageFormatProperties2KHR" => {
                H_IMAGE_FORMAT_PROPS2.hook(host, get_image_format_props2 as *const ())
            }
            b"vkGetDeviceImageMemoryRequirements" | b"vkGetDeviceImageMemoryRequirementsKHR" => {
                H_DEVICE_IMAGE_REQS.hook(host, get_device_image_requirements as *const ())
            }
            b"vkGetDeviceImageSparseMemoryRequirements" | b"vkGetDeviceImageSparseMemoryRequirementsKHR" => {
                H_DEVICE_IMAGE_SPARSE_REQS.hook(host, get_device_image_sparse_requirements as *const ())
            }
            b"vkCreateImage" => H_CREATE_IMAGE.hook(host, create_image as *const ()),
            b"vkDestroyImage" => H_DESTROY_IMAGE.hook(host, destroy_image as *const ()),
            b"vkCreateImageView" => H_CREATE_IMAGE_VIEW.hook(host, create_image_view as *const ()),
            b"vkCmdCopyBufferToImage" => H_CMD_COPY_BUFFER_TO_IMAGE.hook(host, cmd_copy_buffer_to_image as *const ()),
            b"vkCmdCopyBufferToImage2" | b"vkCmdCopyBufferToImage2KHR" => {
                H_CMD_COPY_BUFFER_TO_IMAGE2.hook(host, cmd_copy_buffer_to_image2 as *const ())
            }
            b"vkCmdCopyImage" => H_CMD_COPY_IMAGE.hook(host, cmd_copy_image as *const ()),
            b"vkCmdCopyImage2" | b"vkCmdCopyImage2KHR" => H_CMD_COPY_IMAGE2.hook(host, cmd_copy_image2 as *const ()),
            b"vkCmdBlitImage" => H_CMD_BLIT_IMAGE.hook(host, cmd_blit_image as *const ()),
            b"vkCmdBlitImage2" | b"vkCmdBlitImage2KHR" => H_CMD_BLIT_IMAGE2.hook(host, cmd_blit_image2 as *const ()),
            b"vkCmdCopyImageToBuffer" => H_CMD_COPY_IMAGE_TO_BUFFER.hook(host, cmd_copy_image_to_buffer as *const ()),
            b"vkCmdCopyImageToBuffer2" | b"vkCmdCopyImageToBuffer2KHR" => {
                H_CMD_COPY_IMAGE_TO_BUFFER2.hook(host, cmd_copy_image_to_buffer2 as *const ())
            }
            b"vkCreateBuffer" => H_CREATE_BUFFER.hook(host, create_buffer as *const ()),
            b"vkBindBufferMemory" => H_BIND_BUFFER_MEMORY.hook(host, bind_buffer_memory as *const ()),
            b"vkBindBufferMemory2" | b"vkBindBufferMemory2KHR" => {
                H_BIND_BUFFER_MEMORY2.hook(host, bind_buffer_memory2 as *const ())
            }
            b"vkDestroyBuffer" => H_DESTROY_BUFFER.hook(host, destroy_buffer as *const ()),
            b"vkMapMemory" => H_MAP_MEMORY.hook(host, map_memory as *const ()),
            b"vkMapMemory2" | b"vkMapMemory2KHR" => H_MAP_MEMORY2.hook(host, map_memory2 as *const ()),
            b"vkUnmapMemory" => H_UNMAP_MEMORY.hook(host, unmap_memory as *const ()),
            b"vkAllocateMemory" => H_ALLOCATE_MEMORY.hook(host, allocate_memory as *const ()),
            b"vkFreeMemory" => H_FREE_MEMORY.hook(host, free_memory as *const ()),
            b"vkQueueSubmit" => H_QUEUE_SUBMIT.hook(host, queue_submit as *const ()),
            b"vkQueueSubmit2" | b"vkQueueSubmit2KHR" => H_QUEUE_SUBMIT2.hook(host, queue_submit2 as *const ()),
            b"vkCreateCommandPool" => H_CREATE_COMMAND_POOL.hook(host, create_command_pool as *const ()),
            b"vkAllocateCommandBuffers" => H_ALLOCATE_COMMAND_BUFFERS.hook(host, allocate_command_buffers as *const ()),
            b"vkBeginCommandBuffer" => H_BEGIN_COMMAND_BUFFER.hook(host, begin_command_buffer as *const ()),
            b"vkResetCommandBuffer" => H_RESET_COMMAND_BUFFER.hook(host, reset_command_buffer as *const ()),
            b"vkFreeCommandBuffers" => H_FREE_COMMAND_BUFFERS.hook(host, free_command_buffers as *const ()),
            b"vkResetCommandPool" => H_RESET_COMMAND_POOL.hook(host, reset_command_pool as *const ()),
            b"vkDestroyCommandPool" => H_DESTROY_COMMAND_POOL.hook(host, destroy_command_pool as *const ()),
            b"vkDestroyDevice" => H_DESTROY_DEVICE.hook(host, destroy_device as *const ()),
            _ => return None,
        }
    };
    Some(ours)
}

struct Dev {
    device: usize,
    create_buffer: extern "C" fn(usize, *const c_void, *const c_void, *mut u64) -> i32,
    destroy_buffer: extern "C" fn(usize, u64, *const c_void),
    buffer_requirements: extern "C" fn(usize, u64, *mut [u64; 3]),
    allocate_memory: extern "C" fn(usize, *const c_void, *const c_void, *mut u64) -> i32,
    free_memory: extern "C" fn(usize, u64, *const c_void),
    bind_buffer_memory: extern "C" fn(usize, u64, u64, u64) -> i32,
    map_memory: extern "C" fn(usize, u64, u64, u64, u32, *mut *mut c_void) -> i32,
    copy_buffer_to_image: extern "C" fn(*mut c_void, u64, u64, i32, u32, *const c_void),
    memory_types: Vec<u32>,
    chunk_pool: Mutex<Vec<Chunk>>,
    /// ETC2 images on this device are BC, see [`bc_for`].
    bc: bool,
    /// See [`video_memory_types`].
    video_memory_types: u32,
    /// Whether remembering would change the next start: the driver has BC and
    /// this device is not using it.
    bc_would_help: bool,
    /// The `vendor:device` to write to the marker, see [`ran_out_marker`].
    card: Option<String>,
    marker: PathBuf,
    said_ran_out: std::sync::Once,
    /// Compute-shader transcoder for GPU-side ETC2/EAC uploads.
    gpu: Option<gpu::GpuTranscoder>,
}

static DEV: AtomicPtr<Dev> = AtomicPtr::new(std::ptr::null_mut());

pub fn device_created(pd: *mut c_void, device: *mut c_void) {
    if !emulate_for(pd) {
        return;
    }
    if !device_emulates(device) {
        emulating().push(device as usize);
    }
    // SAFETY: the specification's signature for this name.
    let gdpa = unsafe { fn_from_address(super::vulkan::host_instance_proc(c"vkGetDeviceProcAddr")) };
    let Some(gdpa): Option<extern "C" fn(*mut c_void, *const c_char) -> *mut c_void> = gdpa else {
        unhandled(format_args!("no host vkGetDeviceProcAddr; ETC uploads cannot be decoded"));
        return;
    };
    let get = |n: &CStr| gdpa(device, n.as_ptr());
    let dev = (|| {
        let mut memory_types = Vec::new();
        let raw = memory_properties(pd)?;
        let count = u32::from_ne_bytes(raw[0..4].try_into().ok()?);
        for i in 0..count.min(32) as usize {
            let o = 4 + i * 8;
            memory_types.push(u32::from_ne_bytes(raw[o..o + 4].try_into().ok()?));
        }
        // SAFETY: each call has the specification's signature for the name it is looked
        // up by.
        unsafe {
            Some(Dev {
                device: device as usize,
                create_buffer: fn_from_address(get(c"vkCreateBuffer"))?,
                destroy_buffer: fn_from_address(get(c"vkDestroyBuffer"))?,
                buffer_requirements: fn_from_address(get(c"vkGetBufferMemoryRequirements"))?,
                allocate_memory: fn_from_address(get(c"vkAllocateMemory"))?,
                free_memory: fn_from_address(get(c"vkFreeMemory"))?,
                bind_buffer_memory: fn_from_address(get(c"vkBindBufferMemory"))?,
                map_memory: fn_from_address(get(c"vkMapMemory"))?,
                copy_buffer_to_image: fn_from_address(get(c"vkCmdCopyBufferToImage"))?,
                memory_types,
                chunk_pool: Mutex::new(Vec::new()),
                bc: bc_for(pd),
                video_memory_types: video_memory_types(&raw),
                bc_would_help: !bc_for(pd) && host_features(pd).is_some_and(|f| f[FEATURE_BC] != 0),
                card: super::vulkan::card_id(pd),
                marker: ran_out_marker(),
                said_ran_out: std::sync::Once::new(),
                gpu: gpu::GpuTranscoder::new(pd, device as usize, gdpa),
            })
        }
    })();
    match dev {
        Some(d) => {
            trace(format_args!(
                "device {device:p}: ETC2/EAC emulation active ({} memory types, gpu_compute={})",
                d.memory_types.len(),
                d.gpu.is_some()
            ));
            forget_device();
            DEV.store(Box::into_raw(Box::new(d)), Release);
        }
        None => unhandled(format_args!("device {device:p}: could not resolve the host calls staging needs")),
    }
}

fn active() -> Option<&'static Dev> {
    let p = DEV.load(Acquire);
    // SAFETY: null, or a box `forget_device` unpublishes but never frees.
    unsafe { p.as_ref() }
}

fn active_device(device: usize) -> Option<&'static Dev> {
    active().filter(|d| d.device == device)
}

fn device_bc(device: *mut c_void) -> bool {
    active_device(device as usize).is_some_and(|d| d.bc)
}

fn forget_device() {
    let Some(dev) = active() else { return };
    let st = state();
    st.images.write().unwrap_or_else(|e| e.into_inner()).clear();
    st.buffers.write().unwrap_or_else(|e| e.into_inner()).clear();
    st.gpu_src_buffers.write().unwrap_or_else(|e| e.into_inner()).clear();
    st.mapped.write().unwrap_or_else(|e| e.into_inner()).clear();
    st.pool_family.write().unwrap_or_else(|e| e.into_inner()).clear();
    st.cmd_pool.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let cmds: Vec<Arc<Mutex<CmdState>>> =
        st.cmds.lock().unwrap_or_else(|e| e.into_inner()).drain().map(|(_, c)| c).collect();
    LIVE_CMDS.store(0, Relaxed);
    LIVE_PENDING.store(0, Relaxed);
    LIVE_IMAGES.store(0, Relaxed);
    LIVE_BYTES.store(0, Relaxed);
    LIVE_RGBA_BYTES.store(0, Relaxed);
    let n = cmds.len();
    for cmd_arc in cmds {
        let c = std::mem::take(&mut *cmd_arc.lock().unwrap_or_else(|e| e.into_inner()));
        destroy_cmd_chunks(dev, c);
    }
    let pooled: Vec<Chunk> = std::mem::take(&mut *dev.chunk_pool.lock().unwrap_or_else(|e| e.into_inner()));
    for chunk in pooled {
        destroy_chunk(dev, chunk);
    }
    if let Some(gpu) = dev.gpu.as_ref() {
        gpu.destroy(dev);
    }
    DEV.store(std::ptr::null_mut(), Release);
    trace(format_args!("device 0x{:x}: emulation state dropped, {n} command buffer(s) of staging freed", dev.device));
}

extern "C" fn destroy_device(device: *mut c_void, alloc: *const c_void) {
    if active_device(device as usize).is_some() {
        forget_device();
    }
    emulating().retain(|&d| d != device as usize);
    if let Some(f) = H_DESTROY_DEVICE.get() {
        f(device, alloc);
    }
}

#[derive(Clone, Copy)]
struct EmuImage {
    format: EtcFormat,
    etc: u32,
    substitute: u32,
    width: u32,
    height: u32,
    /// Re-encoded as BC rather than decoded; see [`bc_format`].
    bc: bool,
    /// Bytes of texture this image holds as created, and as RGBA8 would have.
    bytes: u64,
    rgba_bytes: u64,
}

struct Chunk {
    buffer: u64,
    memory: u64,
    mapped: usize,
    size: u64,
    used: u64,
}

struct Pending {
    memory: u64,
    mem_offset: u64,
    len: usize,
    hash: u64,
    decoded: bool,
    job: Job,
}

#[derive(Clone, Copy)]
struct Job {
    format: EtcFormat,
    bc: bool,
    row_blocks: usize,
    rows_of_blocks: usize,
    layer_stride: usize,
    layers: usize,
    width: usize,
    height: usize,
    dst: usize,
    dst_len: usize,
}

#[derive(Default)]
struct CmdState {
    chunks: Vec<Chunk>,
    pending: Vec<Pending>,
    gpu: gpu::GpuCmdState,
}

#[derive(Default)]
struct State {
    images: RwLock<HashMap<u64, EmuImage>>,
    buffers: RwLock<HashMap<u64, (u64, u64)>>,
    gpu_src_buffers: RwLock<HashMap<u64, u64>>,
    mapped: RwLock<HashMap<u64, (usize, u64, u64)>>,
    pool_family: RwLock<HashMap<u64, u32>>,
    cmd_pool: Mutex<HashMap<usize, u64>>,
    cmds: Mutex<HashMap<usize, Arc<Mutex<CmdState>>>>,
}

fn state() -> &'static State {
    static STATE: OnceLock<State> = OnceLock::new();
    STATE.get_or_init(Default::default)
}

static LIVE_CMDS: AtomicUsize = AtomicUsize::new(0);
static LIVE_PENDING: AtomicUsize = AtomicUsize::new(0);
static DECODE_US: AtomicUsize = AtomicUsize::new(0);
static LIVE_IMAGES: AtomicUsize = AtomicUsize::new(0);

fn is_emulated(image: u64) -> Option<EmuImage> {
    if LIVE_IMAGES.load(Relaxed) == 0 {
        return None;
    }
    state().images.read().unwrap_or_else(|e| e.into_inner()).get(&image).copied()
}

/// The texel payload of an emulated image as created, and the same image as
/// RGBA8 (or the EAC substitute), summed over its mips and layers. Computed,
/// not asked of the driver, so it leaves out alignment and padding.
fn image_bytes(kind: EtcFormat, bc: bool, extent: [u32; 3], mips: u32, layers: u32) -> (u64, u64) {
    let (mut bytes, mut rgba) = (0u64, 0u64);
    for level in 0..mips.min(32) {
        let w = u64::from((extent[0] >> level).max(1));
        let h = u64::from((extent[1] >> level).max(1));
        let d = u64::from((extent[2] >> level).max(1));
        let texels = w * h * d * kind.texel_bytes() as u64;
        rgba += texels;
        bytes += if bc { w.div_ceil(4) * h.div_ceil(4) * d * kind.block_bytes() as u64 } else { texels };
    }
    (bytes * u64::from(layers), rgba * u64::from(layers))
}

static LIVE_BYTES: AtomicI64 = AtomicI64::new(0);
static LIVE_RGBA_BYTES: AtomicI64 = AtomicI64::new(0);
static REPORTED_PEAK_MIB: AtomicI64 = AtomicI64::new(0);
static CONVERTED_TEXELS: AtomicU64 = AtomicU64::new(0);

/// Keep a running total of emulated texture memory, logged each time its
/// high-water mark passes another 64 MiB (issue #292). The mark is the RGBA8
/// size, so runs with and without `CORDIAL_NO_ETC_BC` line up.
fn note_live(bytes: i64, rgba_bytes: i64) {
    let live = LIVE_BYTES.fetch_add(bytes, Relaxed) + bytes;
    let rgba = LIVE_RGBA_BYTES.fetch_add(rgba_bytes, Relaxed) + rgba_bytes;
    let mib = rgba >> 20;
    let mark = REPORTED_PEAK_MIB.load(Relaxed);
    if mib >= mark + 64 && REPORTED_PEAK_MIB.compare_exchange(mark, mib, Relaxed, Relaxed).is_ok() {
        let gpu_mtexels = gpu::GPU_TEXELS.load(Relaxed) as f64 / 1e6;
        tracing::info!(
            target: "vulkan",
            "vulkan-etc: emulated textures live: {} MiB as stored, {mib} MiB as RGBA8, {} images; \
             {:.1} Mtexels converted ({gpu_mtexels:.1} M on GPU, {} ms CPU)",
            live >> 20,
            LIVE_IMAGES.load(Relaxed),
            CONVERTED_TEXELS.load(Relaxed) as f64 / 1e6,
            DECODE_US.load(Relaxed) / 1000
        );
    }
}

/// A `VkDeviceImageMemoryRequirements` and the `VkImageCreateInfo` it points at,
/// copied with the format swapped for its substitute.
#[repr(C, align(8))]
struct SubstitutedImageInfo {
    info: [u8; 32],
    create: [u8; 88],
}

/// The copy, if `info` asks about an ETC2/EAC image: the requirements must be the
/// substitute's, as the driver does not support the raw format.
fn substitute_image_info(info: *const c_void, bc: bool) -> Option<Box<SubstitutedImageInfo>> {
    if info.is_null() {
        return None;
    }
    let create: *const c_void = rd(info, 16);
    if create.is_null() {
        return None;
    }
    let (_, sub, _) = etc_format_on(rd(create, 24), bc)?;
    let mut c = Box::new(SubstitutedImageInfo { info: rd(info, 0), create: rd(create, 0) });
    c.create[24..28].copy_from_slice(&sub.to_ne_bytes());
    let p = c.create.as_ptr() as usize;
    c.info[16..24].copy_from_slice(&p.to_ne_bytes());
    Some(c)
}

extern "C" fn get_device_image_requirements(device: *mut c_void, info: *const c_void, out: *mut c_void) {
    let Some(f) = H_DEVICE_IMAGE_REQS.get() else {
        return;
    };
    match device_emulates(device).then(|| substitute_image_info(info, device_bc(device))).flatten() {
        Some(c) => {
            trace(format_args!("vkGetDeviceImageMemoryRequirements: ETC2/EAC image sized as its substitute"));
            f(device, c.info.as_ptr() as *const c_void, out)
        }
        None => f(device, info, out),
    }
}

extern "C" fn get_device_image_sparse_requirements(
    device: *mut c_void,
    info: *const c_void,
    count: *mut u32,
    out: *mut c_void,
) {
    let Some(f) = H_DEVICE_IMAGE_SPARSE_REQS.get() else {
        return;
    };
    match device_emulates(device).then(|| substitute_image_info(info, device_bc(device))).flatten() {
        Some(c) => f(device, c.info.as_ptr() as *const c_void, count, out),
        None => f(device, info, count, out),
    }
}

extern "C" fn create_image(device: *mut c_void, info: *const c_void, alloc: *const c_void, out: *mut u64) -> i32 {
    let Some(f) = H_CREATE_IMAGE.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    if info.is_null() {
        return f(device, info, alloc, out);
    }
    let format: u32 = rd(info, 24);
    let bc = device_bc(device);
    let Some((kind, sub, name)) = etc_format_on(format, bc) else {
        return f(device, info, alloc, out);
    };
    let flags: u32 = rd(info, 16);
    let image_type: u32 = rd(info, 20);
    let extent: [u32; 3] = rd(info, 28);
    let (mips, layers, samples, tiling, usage): (u32, u32, u32, u32, u32) =
        (rd(info, 40), rd(info, 44), rd(info, 48), rd(info, 52), rd(info, 56));
    let describe = format!(
        "{name} type={image_type} {}x{}x{} mips={mips} layers={layers} samples={samples} tiling={tiling} usage=0x{usage:x} flags=0x{flags:x}",
        extent[0], extent[1], extent[2]
    );
    if active_device(device as usize).is_none() {
        if device_emulates(device) {
            // The engine was told ETC2 works here, but the state to serve it
            // is gone or never came up. Fail by name rather than ask a driver
            // that lacks the format to create the image.
            unhandled(format_args!(
                "vkCreateImage({describe}): device {device:p} is emulating ETC2/EAC but has no emulation state; refused"
            ));
            return VK_ERROR_FORMAT_NOT_SUPPORTED;
        }
        let rc = f(device, info, alloc, out);
        trace(format_args!("vkCreateImage({describe}): passthrough rc={rc}"));
        return rc;
    }
    if !image_request_ok(tiling, usage, flags) {
        unhandled(format_args!("vkCreateImage({describe}): usage/tiling/flags beyond what is advertised"));
    }
    if !chain_find(rd::<*const c_void>(info, 8), ST_IMAGE_FORMAT_LIST_CREATE_INFO).is_null() {
        unhandled(format_args!("vkCreateImage({describe}): VkImageFormatListCreateInfo is forwarded unchanged"));
    }
    let mut copy: [u8; 88] = rd(info, 0);
    copy[24..28].copy_from_slice(&sub.to_ne_bytes());
    let rc = f(device, copy.as_ptr() as *const c_void, alloc, out);
    if rc == VK_SUCCESS && !out.is_null() {
        let image: u64 = rd(out as *const c_void, 0);
        let (bytes, rgba_bytes) = image_bytes(kind, bc, extent, mips, layers);
        state().images.write().unwrap_or_else(|e| e.into_inner()).insert(
            image,
            EmuImage {
                format: kind,
                etc: format,
                substitute: sub,
                width: extent[0],
                height: extent[1],
                bc,
                bytes,
                rgba_bytes,
            },
        );
        LIVE_IMAGES.fetch_add(1, Relaxed);
        note_live(bytes as i64, rgba_bytes as i64);
        glcount::ETC_IMAGE_EMULATED.fetch_add(1, Relaxed);
        trace(format_args!("vkCreateImage({describe}): EMULATED as format {sub}, image=0x{image:x}"));
    } else {
        trace(format_args!("vkCreateImage({describe}): substitute format {sub} FAILED rc={rc}"));
    }
    rc
}

extern "C" fn destroy_image(device: *mut c_void, image: u64, alloc: *const c_void) {
    if LIVE_IMAGES.load(Relaxed) != 0
        && let Some(emu) = state().images.write().unwrap_or_else(|e| e.into_inner()).remove(&image)
    {
        LIVE_IMAGES.fetch_sub(1, Relaxed);
        note_live(-(emu.bytes as i64), -(emu.rgba_bytes as i64));
    }
    if let Some(f) = H_DESTROY_IMAGE.get() {
        f(device, image, alloc);
    }
}

extern "C" fn create_image_view(device: *mut c_void, info: *const c_void, alloc: *const c_void, out: *mut u64) -> i32 {
    let Some(f) = H_CREATE_IMAGE_VIEW.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    if info.is_null() {
        return f(device, info, alloc, out);
    }
    let image: u64 = rd(info, 24);
    let Some(emu) = is_emulated(image) else {
        return f(device, info, alloc, out);
    };
    let view_format: u32 = rd(info, 36);
    let view_type: u32 = rd(info, 32);
    let sub = match etc_format_on(view_format, emu.bc) {
        Some((kind, sub, _)) if kind == emu.format => sub,
        _ => {
            unhandled(format_args!(
                "vkCreateImageView on emulated image 0x{image:x} (format {}) with view format {view_format}; forwarded unchanged",
                emu.etc
            ));
            return f(device, info, alloc, out);
        }
    };
    let mut copy: [u8; 80] = rd(info, 0);
    copy[36..40].copy_from_slice(&sub.to_ne_bytes());
    let rc = f(device, copy.as_ptr() as *const c_void, alloc, out);
    trace(format_args!(
        "vkCreateImageView(image=0x{image:x}, viewType={view_type}, format {view_format} -> {sub}): rc={rc}"
    ));
    rc
}

fn select_staging_memory_type(memory_types: &[u32], type_bits: u32) -> Option<u32> {
    let wanted = MEMORY_HOST_VISIBLE | MEMORY_HOST_COHERENT;
    let pick = |require: u32, avoid: u32| {
        memory_types
            .iter()
            .enumerate()
            .find(|&(i, &f)| {
                i < 32
                    && (type_bits & (1u32 << i)) != 0
                    && f & (wanted | require) == (wanted | require)
                    && f & avoid == 0
            })
            .map(|(i, _)| i as u32)
    };
    // Prefer cached host RAM so sequential write-combined bursts aren't needed and
    // any CPU readback stays off uncached WC pages.
    pick(MEMORY_HOST_CACHED, MEMORY_DEVICE_LOCAL)
        .or_else(|| pick(MEMORY_HOST_CACHED, 0))
        .or_else(|| pick(0, MEMORY_DEVICE_LOCAL))
        .or_else(|| pick(0, 0))
}

fn staging(dev: &Dev, cmd: &mut CmdState, len: u64) -> Result<(u64, u64, usize), String> {
    if let Some(c) = cmd.chunks.last_mut() {
        let at = c.used.div_ceil(STAGING_ALIGN) * STAGING_ALIGN;
        if at + len <= c.size {
            c.used = at + len;
            return Ok((c.buffer, at, c.mapped + at as usize));
        }
    }
    {
        let mut pool = dev.chunk_pool.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(idx) = pool.iter().rposition(|c| c.size >= len) {
            let mut c = pool.swap_remove(idx);
            c.used = len;
            let res = (c.buffer, 0, c.mapped);
            cmd.chunks.push(c);
            return Ok(res);
        }
    }
    let size = len.max(STAGING_CHUNK);
    let mut bci = [0u8; 56];
    bci[0..4].copy_from_slice(&ST_BUFFER_CREATE_INFO.to_ne_bytes());
    bci[24..32].copy_from_slice(&size.to_ne_bytes());
    bci[32..36].copy_from_slice(&BUFFER_USAGE_TRANSFER_SRC.to_ne_bytes());
    let mut buffer = 0u64;
    let rc = (dev.create_buffer)(dev.device, bci.as_ptr() as *const c_void, std::ptr::null(), &mut buffer);
    if rc != VK_SUCCESS {
        return Err(format!("vkCreateBuffer({size}) rc={rc}"));
    }
    let mut req = [0u64; 3];
    (dev.buffer_requirements)(dev.device, buffer, &mut req);
    let bits = req[2] as u32;
    let Some(type_index) = select_staging_memory_type(&dev.memory_types, bits) else {
        (dev.destroy_buffer)(dev.device, buffer, std::ptr::null());
        return Err("no host-visible coherent memory type for staging".into());
    };
    let mut mai = [0u8; 32];
    mai[0..4].copy_from_slice(&ST_MEMORY_ALLOCATE_INFO.to_ne_bytes());
    mai[16..24].copy_from_slice(&req[0].to_ne_bytes());
    mai[24..28].copy_from_slice(&type_index.to_ne_bytes());
    let mut memory = 0u64;
    let rc = (dev.allocate_memory)(dev.device, mai.as_ptr() as *const c_void, std::ptr::null(), &mut memory);
    if rc != VK_SUCCESS {
        (dev.destroy_buffer)(dev.device, buffer, std::ptr::null());
        return Err(format!("vkAllocateMemory({}) rc={rc}", req[0]));
    }
    let mut mapped = std::ptr::null_mut();
    let rc_bind = (dev.bind_buffer_memory)(dev.device, buffer, memory, 0);
    let rc_map = (dev.map_memory)(dev.device, memory, 0, WHOLE_SIZE, 0, &mut mapped);
    if rc_bind != VK_SUCCESS || rc_map != VK_SUCCESS || mapped.is_null() {
        (dev.destroy_buffer)(dev.device, buffer, std::ptr::null());
        (dev.free_memory)(dev.device, memory, std::ptr::null());
        return Err(format!("staging bind rc={rc_bind} map rc={rc_map}"));
    }
    cmd.chunks.push(Chunk { buffer, memory, mapped: mapped as usize, size, used: len });
    Ok((buffer, 0, mapped as usize))
}

fn destroy_chunk(dev: &Dev, c: Chunk) {
    (dev.destroy_buffer)(dev.device, c.buffer, std::ptr::null());
    (dev.free_memory)(dev.device, c.memory, std::ptr::null());
}

/// Log once, and remember the card, when the engine is refused video memory.
/// Nothing is freed and retried: staging is system memory on a discrete card, so
/// destroying the spare chunks returns no video memory (ADR-049).
fn note_allocation(dev: &Dev, type_index: u32, rc: i32) {
    let video = dev.video_memory_types.checked_shr(type_index).unwrap_or(0) & 1 != 0;
    if rc != VK_ERROR_OUT_OF_DEVICE_MEMORY || !video {
        return;
    }
    dev.said_ran_out.call_once(|| {
        if !dev.bc_would_help {
            tracing::warn!(target: "vulkan", "vulkan-etc: video memory ran out");
            return;
        }
        let next = match dev.card.as_deref().map(|card| remember_ran_out(&dev.marker, card)) {
            Some(Ok(())) => format!(
                "From the next start textures are kept compressed unless CORDIAL_NO_ETC_BC=1 is set; \
                 deleting {} forgets this",
                dev.marker.display()
            ),
            Some(Err(e)) => format!("This could not be remembered in {}: {e}", dev.marker.display()),
            None => "This could not be remembered, the card could not be identified".to_string(),
        };
        tracing::warn!(target: "vulkan", "vulkan-etc: video memory ran out. {next}");
    });
}

fn destroy_cmd_chunks(dev: &Dev, cmd: CmdState) {
    for c in cmd.chunks {
        destroy_chunk(dev, c);
    }
    if let Some(gpu) = dev.gpu.as_ref() {
        gpu.destroy_cmd(dev, cmd.gpu);
    }
}

fn release_cmd(dev: &Dev, cmd: CmdState) {
    if !cmd.chunks.is_empty() {
        let mut pool = dev.chunk_pool.lock().unwrap_or_else(|e| e.into_inner());
        let mut pooled_bytes: u64 = pool.iter().map(|c| c.size).sum();
        for mut c in cmd.chunks {
            if c.size <= MAX_POOLED_CHUNK_BYTES && pooled_bytes + c.size <= MAX_POOLED_STAGING_BYTES {
                pooled_bytes += c.size;
                c.used = 0;
                pool.push(c);
            } else {
                destroy_chunk(dev, c);
            }
        }
    }
    if let Some(gpu) = dev.gpu.as_ref() {
        gpu.release_cmd(dev, cmd.gpu);
    }
}

fn release_cmds(cmds: &[usize]) {
    if LIVE_CMDS.load(Relaxed) == 0 {
        return;
    }
    let Some(dev) = active() else { return };
    let released: Vec<Arc<Mutex<CmdState>>> = {
        let mut cmds_map = state().cmds.lock().unwrap_or_else(|e| e.into_inner());
        cmds.iter().filter_map(|c| cmds_map.remove(c)).collect()
    };
    if released.is_empty() {
        return;
    }
    LIVE_CMDS.fetch_sub(released.len(), Relaxed);
    let mut taken = Vec::with_capacity(released.len());
    for cmd_arc in released {
        taken.push(std::mem::take(&mut *cmd_arc.lock().unwrap_or_else(|e| e.into_inner())));
    }
    let bytes: u64 = taken.iter().flat_map(|c| c.chunks.iter()).map(|c| c.size).sum();
    let regions: usize = taken.iter().map(|c| c.pending.len()).sum();
    if regions > 0 {
        LIVE_PENDING.fetch_sub(regions, Relaxed);
    }
    trace(format_args!(
        "staging released: {} command buffer(s), {regions} region(s), {} KiB; {} still holding staging",
        taken.len(),
        bytes / 1024,
        LIVE_CMDS.load(Relaxed)
    ));
    for s in taken {
        release_cmd(dev, s);
    }
}

#[repr(C, align(8))]
struct BufferCreateInfoCopy([u8; 56]);

extern "C" fn create_buffer(device: *mut c_void, info: *const c_void, alloc: *const c_void, out: *mut u64) -> i32 {
    let Some(f) = H_CREATE_BUFFER.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    if info.is_null() || !active_device(device as usize).is_some_and(|d| d.gpu.is_some()) {
        return f(device, info, alloc, out);
    }
    // `VkBufferUsageFlags2CreateInfo` overrides `VkBufferCreateInfo.usage`;
    // leave such buffers untouched so uploads from them fall back to the CPU.
    if !chain_find(rd::<*const c_void>(info, 8), ST_BUFFER_USAGE_FLAGS_2_CREATE_INFO).is_null() {
        return f(device, info, alloc, out);
    }
    let usage: u32 = rd(info, 32);
    if usage & BUFFER_USAGE_TRANSFER_SRC == 0 {
        return f(device, info, alloc, out);
    }
    let size: u64 = rd(info, 24);
    let (rc, has_storage) = if usage & gpu::BUFFER_USAGE_STORAGE_BUFFER != 0 {
        (f(device, info, alloc, out), true)
    } else {
        let mut copy = BufferCreateInfoCopy(rd(info, 0));
        copy.0[32..36].copy_from_slice(&(usage | gpu::BUFFER_USAGE_STORAGE_BUFFER).to_ne_bytes());
        let rc = f(device, copy.0.as_ptr() as *const c_void, alloc, out);
        if rc == VK_SUCCESS {
            (rc, true)
        } else {
            (f(device, info, alloc, out), false)
        }
    };
    if rc == VK_SUCCESS && has_storage && !out.is_null() {
        let buffer: u64 = rd(out as *const c_void, 0);
        state().gpu_src_buffers.write().unwrap_or_else(|e| e.into_inner()).insert(buffer, size);
    }
    rc
}

extern "C" fn bind_buffer_memory(device: *mut c_void, buffer: u64, memory: u64, offset: u64) -> i32 {
    let Some(f) = H_BIND_BUFFER_MEMORY.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    let rc = f(device, buffer, memory, offset);
    if rc == VK_SUCCESS && active_device(device as usize).is_some() {
        state().buffers.write().unwrap_or_else(|e| e.into_inner()).insert(buffer, (memory, offset));
    }
    rc
}

extern "C" fn bind_buffer_memory2(device: *mut c_void, count: u32, infos: *const c_void) -> i32 {
    let Some(f) = H_BIND_BUFFER_MEMORY2.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    let rc = f(device, count, infos);
    if rc == VK_SUCCESS && !infos.is_null() && active_device(device as usize).is_some() {
        let mut buffers = state().buffers.write().unwrap_or_else(|e| e.into_inner());
        for i in 0..count as usize {
            let base = (infos as *const u8).wrapping_add(i * 40) as *const c_void;
            buffers.insert(rd(base, 16), (rd(base, 24), rd(base, 32)));
        }
    }
    rc
}

extern "C" fn destroy_buffer(device: *mut c_void, buffer: u64, alloc: *const c_void) {
    if active_device(device as usize).is_some() {
        let st = state();
        st.buffers.write().unwrap_or_else(|e| e.into_inner()).remove(&buffer);
        st.gpu_src_buffers.write().unwrap_or_else(|e| e.into_inner()).remove(&buffer);
    }
    if let Some(f) = H_DESTROY_BUFFER.get() {
        f(device, buffer, alloc);
    }
}

extern "C" fn map_memory(
    device: *mut c_void,
    memory: u64,
    offset: u64,
    size: u64,
    flags: u32,
    out: *mut *mut c_void,
) -> i32 {
    let Some(f) = H_MAP_MEMORY.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    let rc = f(device, memory, offset, size, flags, out);
    if rc == VK_SUCCESS && !out.is_null() && active_device(device as usize).is_some() {
        let p: usize = rd(out as *const c_void, 0);
        state().mapped.write().unwrap_or_else(|e| e.into_inner()).insert(memory, (p, offset, size));
    }
    rc
}

extern "C" fn map_memory2(device: *mut c_void, info: *const c_void, out: *mut *mut c_void) -> i32 {
    let Some(f) = H_MAP_MEMORY2.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    let rc = f(device, info, out);
    if rc == VK_SUCCESS && !info.is_null() && !out.is_null() && active_device(device as usize).is_some() {
        let p: usize = rd(out as *const c_void, 0);
        state().mapped.write().unwrap_or_else(|e| e.into_inner()).insert(rd(info, 24), (p, rd(info, 32), rd(info, 40)));
    }
    rc
}

extern "C" fn unmap_memory(device: *mut c_void, memory: u64) {
    if active_device(device as usize).is_some() {
        state().mapped.write().unwrap_or_else(|e| e.into_inner()).remove(&memory);
    }
    if let Some(f) = H_UNMAP_MEMORY.get() {
        f(device, memory);
    }
}

extern "C" fn allocate_memory(device: *mut c_void, info: *const c_void, alloc: *const c_void, out: *mut u64) -> i32 {
    let Some(f) = H_ALLOCATE_MEMORY.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    let rc = f(device, info, alloc, out);
    if let Some(dev) = active_device(device as usize).filter(|_| !info.is_null()) {
        // `memoryTypeIndex` of the `VkMemoryAllocateInfo`.
        note_allocation(dev, rd(info, 24), rc);
    }
    rc
}

extern "C" fn free_memory(device: *mut c_void, memory: u64, alloc: *const c_void) {
    if active_device(device as usize).is_some() {
        state().mapped.write().unwrap_or_else(|e| e.into_inner()).remove(&memory);
    }
    if let Some(f) = H_FREE_MEMORY.get() {
        f(device, memory, alloc);
    }
}

fn check_pending(cmds: impl Iterator<Item = usize>) {
    if LIVE_CMDS.load(Relaxed) == 0 {
        return;
    }
    let st = state();
    let cmd_arcs: Vec<Arc<Mutex<CmdState>>> = {
        let map = st.cmds.lock().unwrap_or_else(|e| e.into_inner());
        cmds.filter_map(|c| map.get(&c).cloned()).collect()
    };
    if cmd_arcs.is_empty() {
        return;
    }
    let (mut same, mut gone) = (0usize, 0usize);
    std::thread_local! {
        static SUBMIT_BUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    SUBMIT_BUF.with(|cell| {
        let mut src_buf = cell.borrow_mut();
        for cmd_arc in cmd_arcs {
            let mut cs = cmd_arc.lock().unwrap_or_else(|e| e.into_inner());
            for p in &mut cs.pending {
                if let Err(e) = copy_source_bytes(&st.mapped, p.memory, p.mem_offset, p.len, &mut src_buf) {
                    gone += 1;
                    if !p.decoded {
                        unhandled(format_args!("submit: deferred ETC region still unreadable ({e}); texels stay zero"));
                        p.decoded = true;
                    }
                    continue;
                }
                let h = hash(&src_buf);
                if p.decoded && h == p.hash {
                    same += 1;
                    continue;
                }
                match run_job(&p.job, &src_buf) {
                    Ok(()) => {
                        if p.decoded {
                            glcount::ETC_LATE_WRITE.fetch_add(1, Relaxed);
                        }
                        trace(format_args!(
                            "submit: ETC region re-decoded ({}), mem 0x{:x}+{} {} B",
                            if p.decoded { "source changed after recording" } else { "deferred at record" },
                            p.memory,
                            p.mem_offset,
                            p.len
                        ));
                        p.decoded = true;
                        p.hash = h;
                    }
                    Err(e) => unhandled(format_args!("submit: decode failed: {e}")),
                }
            }
        }
    });
    if same + gone > 0 {
        trace(format_args!(
            "submit: {same} ETC region(s) verified unchanged since recording, {gone} whose source was no longer mapped"
        ));
    }
}

extern "C" fn queue_submit(queue: *mut c_void, count: u32, submits: *const c_void, fence: u64) -> i32 {
    let Some(f) = H_QUEUE_SUBMIT.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    if LIVE_PENDING.load(Relaxed) != 0 && !submits.is_null() {
        let cmds = (0..count as usize).flat_map(|i| {
            let s = (submits as *const u8).wrapping_add(i * 72) as *const c_void;
            let n: u32 = rd(s, 40);
            let p: *const c_void = rd(s, 48);
            (0..n as usize).map(move |j| rd::<usize>(p, j * 8))
        });
        timed(Call::Textures, || check_pending(cmds));
    }
    f(queue, count, submits, fence)
}

extern "C" fn queue_submit2(queue: *mut c_void, count: u32, submits: *const c_void, fence: u64) -> i32 {
    let Some(f) = H_QUEUE_SUBMIT2.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    if LIVE_PENDING.load(Relaxed) != 0 && !submits.is_null() {
        let cmds = (0..count as usize).flat_map(|i| {
            let s = (submits as *const u8).wrapping_add(i * 64) as *const c_void;
            let n: u32 = rd(s, 32);
            let p: *const c_void = rd(s, 40);
            (0..n as usize).map(move |j| rd::<usize>(p, j * 32 + 16))
        });
        timed(Call::Textures, || check_pending(cmds));
    }
    f(queue, count, submits, fence)
}

extern "C" fn create_command_pool(
    device: *mut c_void,
    info: *const c_void,
    alloc: *const c_void,
    out: *mut u64,
) -> i32 {
    let Some(f) = H_CREATE_COMMAND_POOL.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    let rc = f(device, info, alloc, out);
    if rc == VK_SUCCESS && !info.is_null() && !out.is_null() && active_device(device as usize).is_some() {
        let family: u32 = rd(info, 20);
        let pool: u64 = rd(out as *const c_void, 0);
        state().pool_family.write().unwrap_or_else(|e| e.into_inner()).insert(pool, family);
    }
    rc
}

extern "C" fn allocate_command_buffers(device: *mut c_void, info: *const c_void, out: *mut usize) -> i32 {
    let Some(f) = H_ALLOCATE_COMMAND_BUFFERS.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    let rc = f(device, info, out);
    if rc == VK_SUCCESS && !info.is_null() && !out.is_null() && active_device(device as usize).is_some() {
        let pool: u64 = rd(info, 16);
        let n: u32 = rd(info, 28);
        let mut cmd_pool = state().cmd_pool.lock().unwrap_or_else(|e| e.into_inner());
        for i in 0..n as usize {
            cmd_pool.insert(rd(out as *const c_void, i * 8), pool);
        }
    }
    rc
}

extern "C" fn begin_command_buffer(cmd: *mut c_void, info: *const c_void) -> i32 {
    let Some(f) = H_BEGIN_COMMAND_BUFFER.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    release_cmds(&[cmd as usize]);
    f(cmd, info)
}

extern "C" fn reset_command_buffer(cmd: *mut c_void, flags: u32) -> i32 {
    let Some(f) = H_RESET_COMMAND_BUFFER.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    release_cmds(&[cmd as usize]);
    f(cmd, flags)
}

extern "C" fn free_command_buffers(device: *mut c_void, pool: u64, count: u32, cmds: *const usize) {
    let Some(f) = H_FREE_COMMAND_BUFFERS.get() else {
        return;
    };
    if !cmds.is_null() && active_device(device as usize).is_some() {
        let list: Vec<usize> = (0..count as usize).map(|i| rd(cmds as *const c_void, i * 8)).collect();
        release_cmds(&list);
        let mut cmd_pool = state().cmd_pool.lock().unwrap_or_else(|e| e.into_inner());
        for c in &list {
            cmd_pool.remove(c);
        }
    }
    f(device, pool, count, cmds);
}

fn cmds_of_pool(pool: u64, forget: bool) -> Vec<usize> {
    let mut cmd_pool = state().cmd_pool.lock().unwrap_or_else(|e| e.into_inner());
    let list: Vec<usize> = cmd_pool.iter().filter(|&(_, &p)| p == pool).map(|(&c, _)| c).collect();
    if forget {
        for c in &list {
            cmd_pool.remove(c);
        }
    }
    list
}

extern "C" fn reset_command_pool(device: *mut c_void, pool: u64, flags: u32) -> i32 {
    let Some(f) = H_RESET_COMMAND_POOL.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    if LIVE_CMDS.load(Relaxed) != 0 && active_device(device as usize).is_some() {
        release_cmds(&cmds_of_pool(pool, false));
    }
    f(device, pool, flags)
}

extern "C" fn destroy_command_pool(device: *mut c_void, pool: u64, alloc: *const c_void) {
    let Some(f) = H_DESTROY_COMMAND_POOL.get() else {
        return;
    };
    if active_device(device as usize).is_some() {
        release_cmds(&cmds_of_pool(pool, true));
        state().pool_family.write().unwrap_or_else(|e| e.into_inner()).remove(&pool);
    }
    f(device, pool, alloc);
}

#[cfg(test)]
mod tests;
