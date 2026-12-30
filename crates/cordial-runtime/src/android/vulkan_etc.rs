use std::collections::{HashMap, VecDeque};
use std::ffi::{c_char, c_void, CStr};
use std::path::{Path, PathBuf};
use std::sync::atomic::{
    AtomicI64, AtomicPtr, AtomicU64, AtomicUsize, Ordering::Acquire, Ordering::Relaxed, Ordering::Release,
};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, RwLock};

use super::etc_decode::{self, EtcFormat, Surface};
use super::glcount;
use crate::ffi_util::{fn_from_address, HostFn};

const VK_SUCCESS: i32 = 0;
const VK_ERROR_OUT_OF_DEVICE_MEMORY: i32 = -2;
const VK_ERROR_INITIALIZATION_FAILED: i32 = -3;
const VK_ERROR_FORMAT_NOT_SUPPORTED: i32 = -11;

const ST_BUFFER_CREATE_INFO: u32 = 12;
const ST_MEMORY_ALLOCATE_INFO: u32 = 5;
const ST_PHYSICAL_DEVICE_FEATURES_2: u32 = 1_000_059_000;
const ST_FORMAT_PROPERTIES_3: u32 = 1_000_360_000;
const ST_IMAGE_FORMAT_LIST_CREATE_INFO: u32 = 1_000_147_000;

const FEATURE_COUNT: usize = 55;
const FEATURE_ETC2: usize = 20;
const FEATURE_ASTC_LDR: usize = 21;
const FEATURE_BC: usize = 22;

const FORMAT_FEATURE_SAMPLED_IMAGE: u32 = 0x1;
const FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR: u32 = 0x1000;
const FORMAT_FEATURE_TRANSFER_DST: u32 = 0x8000;
const EMULATED_FORMAT_FEATURES: u32 =
    FORMAT_FEATURE_SAMPLED_IMAGE | FORMAT_FEATURE_SAMPLED_IMAGE_FILTER_LINEAR | FORMAT_FEATURE_TRANSFER_DST;

const IMAGE_USAGE_TRANSFER_SRC: u32 = 0x1;
const IMAGE_USAGE_TRANSFER_DST: u32 = 0x2;
const IMAGE_USAGE_SAMPLED: u32 = 0x4;
const EMULATED_USAGE: u32 = IMAGE_USAGE_TRANSFER_SRC | IMAGE_USAGE_TRANSFER_DST | IMAGE_USAGE_SAMPLED;
const IMAGE_CREATE_MUTABLE_FORMAT: u32 = 0x8;
const IMAGE_CREATE_CUBE_COMPATIBLE: u32 = 0x10;
const EMULATED_CREATE_FLAGS: u32 = IMAGE_CREATE_MUTABLE_FORMAT | IMAGE_CREATE_CUBE_COMPATIBLE;
const IMAGE_TILING_OPTIMAL: u32 = 0;
const SAMPLE_COUNT_1: u32 = 0x1;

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

/// Whether to emulate on a device whose `textureCompressionETC2` is `native`.
/// Gated on that bit, which the engine reads, not on the vendor id as ADR-046's
/// NVIDIA workarounds are (ADR-049).
fn should_emulate(native: bool, forced: bool) -> bool {
    !native || forced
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

fn env_on(name: &str) -> bool {
    std::env::var_os(name).is_some_and(|v| v != "0")
}

/// Below this much device-local memory, ETC2 is re-encoded as BC by default. BC
/// costs about twice the CPU time of RGBA8 while textures load (ADR-049), so it
/// is for 2 to 6 GB cards. 7 GiB keeps 8 GB cards, which report a little under
/// 8 GiB, on the faster path.
const BC_BELOW_VRAM: u64 = 7 << 30;

/// Whether to re-encode as BC on a device that emulates ETC2 and has BC.
/// `CORDIAL_NO_ETC_BC` wins; otherwise `CORDIAL_FORCE_ETC_BC`, a card that has
/// run out of video memory before, or a small one turns it on. An unknown size
/// counts as small, because running out is the worse failure.
fn bc_wanted(vram: Option<u64>, force: bool, off: bool, ran_out: bool) -> bool {
    !off && (force || ran_out || vram.is_none_or(|v| v < BC_BELOW_VRAM))
}

/// Holds the `vendor:device` of the card that last ran out of video memory, so
/// that another card does not inherit it. Deleting it forgets.
fn ran_out_marker() -> PathBuf {
    cordial_update::store::data_root().join("video-memory-ran-out")
}

fn ran_out_before(marker: &Path, card: &str) -> bool {
    std::fs::read_to_string(marker).is_ok_and(|s| s.trim() == card)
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
    unsafe { std::ptr::read_unaligned((base as *const u8).add(offset) as *const T) }
}

fn wr<T: Copy>(base: *mut c_void, offset: usize, value: T) {
    unsafe { std::ptr::write_unaligned((base as *mut u8).add(offset) as *mut T, value) }
}

fn slice<'a>(base: *const c_void, len: usize) -> &'a [u8] {
    unsafe { std::slice::from_raw_parts(base as *const u8, len) }
}

fn slice_mut<'a>(base: *mut c_void, len: usize) -> &'a mut [u8] {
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

fn host_features(pd: *mut c_void) -> Option<[u32; FEATURE_COUNT]> {
    let f: extern "C" fn(*mut c_void, *mut u32) =
        // SAFETY: the specification's signature for this name.
        unsafe { fn_from_address(super::vulkan::host_instance_proc(c"vkGetPhysicalDeviceFeatures")) }?;
    let mut feats = [0u32; FEATURE_COUNT];
    f(pd, feats.as_mut_ptr());
    Some(feats)
}

pub fn emulate_for(pd: *mut c_void) -> bool {
    decide(pd).0
}

/// Whether ETC2 on this physical device is re-encoded as BC rather than
/// decoded to RGBA8. Only ever true where it is emulated at all.
fn bc_for(pd: *mut c_void) -> bool {
    decide(pd).1
}

fn decide(pd: *mut c_void) -> (bool, bool) {
    if disabled() || pd.is_null() {
        return (false, false);
    }
    static SEEN: Mutex<Vec<(usize, bool, bool)>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&(_, e, bc)) = seen.iter().find(|(p, _, _)| *p == pd as usize) {
        return (e, bc);
    }
    let decision = match host_features(pd) {
        Some(f) => {
            let e = should_emulate(f[FEATURE_ETC2] != 0, forced());
            let vram = if e { memory_properties(pd).and_then(|m| largest_device_local_heap(&m)) } else { None };
            let vram = vram.map(|(_, size)| size);
            let (force_bc, no_bc) = (env_on("CORDIAL_FORCE_ETC_BC"), env_on("CORDIAL_NO_ETC_BC"));
            let marker = ran_out_marker();
            let ran_out = e && super::vulkan::card_id(pd).is_some_and(|card| ran_out_before(&marker, &card));
            let bc = e && f[FEATURE_BC] != 0 && bc_wanted(vram, force_bc, no_bc, ran_out);
            trace(format_args!(
                "physical device {pd:p}: host textureCompressionETC2={} ASTC_LDR={} BC={}; {}",
                f[FEATURE_ETC2],
                f[FEATURE_ASTC_LDR],
                f[FEATURE_BC],
                match (e, f[FEATURE_ETC2] != 0) {
                    (true, true) => "native ETC2 present, emulation FORCED (CORDIAL_FORCE_ETC_EMULATION)",
                    (true, false) => "ETC2/EAC will be emulated",
                    _ => "native ETC2, emulation off",
                }
            ));
            static SAID: std::sync::Once = std::sync::Once::new();
            if e {
                let mib = vram.map_or("unknown".to_string(), |v| format!("{} MiB", v >> 20));
                let why = if f[FEATURE_BC] == 0 {
                    "the driver has no BC".to_string()
                } else if no_bc {
                    "CORDIAL_NO_ETC_BC is set".to_string()
                } else if force_bc {
                    "CORDIAL_FORCE_ETC_BC is set".to_string()
                } else if ran_out {
                    format!("this card ran out of video memory before; delete {} to undo", marker.display())
                } else {
                    format!("{mib} of video memory, BC below {} MiB", BC_BELOW_VRAM >> 20)
                };
                SAID.call_once(|| {
                    tracing::info!(
                        target: "vulkan",
                        "vulkan-etc: ETC2 textures are {} ({why})",
                        if bc { "re-encoded as BC1/BC3" } else { "decoded to RGBA8" }
                    )
                });
            }
            if e && f[FEATURE_ETC2] != 0 {
                tracing::info!(
                    target: "vulkan",
                    "vulkan-etc: CORDIAL_FORCE_ETC_EMULATION is set; decoding ETC2/EAC on the CPU \
                     although this driver has it natively"
                );
            }
            (e, bc)
        }
        None => {
            trace(format_args!("physical device {pd:p}: no vkGetPhysicalDeviceFeatures, emulation off"));
            (false, false)
        }
    };
    seen.push((pd as usize, decision.0, decision.1));
    decision
}

extern "C" fn get_features(pd: *mut c_void, out: *mut u32) {
    let Some(f) = H_FEATURES.get() else {
        return;
    };
    f(pd, out);
    if out.is_null() {
        return;
    }
    patch_features(pd, out as *mut c_void, "vkGetPhysicalDeviceFeatures");
}

extern "C" fn get_features2(pd: *mut c_void, out: *mut c_void) {
    let Some(f) = H_FEATURES2.get() else {
        return;
    };
    f(pd, out);
    if out.is_null() {
        return;
    }
    let features = (out as *mut u8).wrapping_add(16) as *mut c_void;
    patch_features(pd, features, "vkGetPhysicalDeviceFeatures2");
}

fn patch_features(pd: *mut c_void, features: *mut c_void, via: &str) {
    let off = FEATURE_ETC2 * 4;
    let native: u32 = rd(features, off);
    let emulate = native == 0 && emulate_for(pd);
    if emulate {
        wr::<u32>(features, off, 1);
    }
    trace(format_args!(
        "{via}({pd:p}): textureCompressionETC2 host={native} reported={} ASTC_LDR={} BC={}",
        u32::from(emulate) | native,
        rd::<u32>(features, FEATURE_ASTC_LDR * 4),
        rd::<u32>(features, FEATURE_BC * 4),
    ));
}

pub fn patch_format_properties(
    pd: *mut c_void,
    format: u32,
    out: *mut c_void,
    host: extern "C" fn(*mut c_void, u32, *mut c_void),
) {
    let Some((_, sub, name)) = etc_format_on(format, bc_for(pd)) else { return };
    if out.is_null() || !emulate_for(pd) {
        return;
    }
    let mut s = [0u32; 3];
    host(pd, sub, s.as_mut_ptr() as *mut c_void);
    let optimal = s[1] & EMULATED_FORMAT_FEATURES;
    wr::<[u32; 3]>(out, 0, [0, optimal, 0]);
    trace(format_args!(
        "vkGetPhysicalDeviceFormatProperties({name}): EMULATED from format {sub}, optimalTiling=0x{optimal:x}"
    ));
}

extern "C" fn get_format_props2(pd: *mut c_void, format: u32, out: *mut c_void) {
    let Some(f) = H_FORMAT_PROPS2.get() else {
        return;
    };
    let etc = etc_format_on(format, bc_for(pd));
    let emulate = etc.is_some() && emulate_for(pd);
    let Some((_, sub, name)) = etc.filter(|_| emulate) else {
        f(pd, format, out);
        if let Some((_, _, name)) = etc
            && !out.is_null()
        {
            let p: [u32; 3] = rd(out, 16);
            trace(format_args!(
                "vkGetPhysicalDeviceFormatProperties2({name}): passthrough linear=0x{:x} optimal=0x{:x} buffer=0x{:x}",
                p[0], p[1], p[2]
            ));
        }
        return;
    };
    f(pd, sub, out);
    if out.is_null() {
        return;
    }
    let p: [u32; 3] = rd(out, 16);
    let optimal = p[1] & EMULATED_FORMAT_FEATURES;
    wr::<[u32; 3]>(out, 16, [0, optimal, 0]);
    let p3 = chain_find(rd::<*const c_void>(out, 8), ST_FORMAT_PROPERTIES_3) as *mut c_void;
    if !p3.is_null() {
        let o: u64 = rd(p3, 24);
        wr::<[u64; 3]>(p3, 16, [0, o & u64::from(EMULATED_FORMAT_FEATURES), 0]);
    }
    trace(format_args!(
        "vkGetPhysicalDeviceFormatProperties2({name}): EMULATED from format {sub}, optimalTiling=0x{optimal:x}{}",
        if p3.is_null() { "" } else { " (+FormatProperties3)" }
    ));
}

fn image_request_ok(tiling: u32, usage: u32, flags: u32) -> bool {
    tiling == IMAGE_TILING_OPTIMAL && usage & !EMULATED_USAGE == 0 && flags & !EMULATED_CREATE_FLAGS == 0
}

type ImageFormatPropsFn = extern "C" fn(*mut c_void, u32, u32, u32, u32, u32, *mut c_void) -> i32;

extern "C" fn get_image_format_props(
    pd: *mut c_void,
    format: u32,
    kind: u32,
    tiling: u32,
    usage: u32,
    flags: u32,
    out: *mut c_void,
) -> i32 {
    let Some(f) = H_IMAGE_FORMAT_PROPS.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    let Some((_, sub, name)) = etc_format_on(format, bc_for(pd)) else {
        return f(pd, format, kind, tiling, usage, flags, out);
    };
    if !emulate_for(pd) {
        let rc = f(pd, format, kind, tiling, usage, flags, out);
        trace(format_args!(
            "vkGetPhysicalDeviceImageFormatProperties({name}, type={kind}, tiling={tiling}, usage=0x{usage:x}, flags=0x{flags:x}): passthrough rc={rc}"
        ));
        return rc;
    }
    let rc = if image_request_ok(tiling, usage, flags) {
        let rc = f(pd, sub, kind, tiling, usage, flags, out);
        if rc == VK_SUCCESS && !out.is_null() {
            wr::<u32>(out, 20, SAMPLE_COUNT_1);
        }
        rc
    } else {
        VK_ERROR_FORMAT_NOT_SUPPORTED
    };
    trace(format_args!(
        "vkGetPhysicalDeviceImageFormatProperties({name}, type={kind}, tiling={tiling}, usage=0x{usage:x}, flags=0x{flags:x}): EMULATED rc={rc}"
    ));
    rc
}

extern "C" fn get_image_format_props2(pd: *mut c_void, info: *const c_void, out: *mut c_void) -> i32 {
    let Some(f) = H_IMAGE_FORMAT_PROPS2.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    if info.is_null() {
        return f(pd, info, out);
    }
    let format: u32 = rd(info, 16);
    let Some((_, sub, name)) = etc_format_on(format, bc_for(pd)) else {
        return f(pd, info, out);
    };
    let (kind, tiling, usage, flags): (u32, u32, u32, u32) = (rd(info, 20), rd(info, 24), rd(info, 28), rd(info, 32));
    if !emulate_for(pd) {
        let rc = f(pd, info, out);
        trace(format_args!(
            "vkGetPhysicalDeviceImageFormatProperties2({name}, type={kind}, tiling={tiling}, usage=0x{usage:x}, flags=0x{flags:x}): passthrough rc={rc}"
        ));
        return rc;
    }
    let rc = if image_request_ok(tiling, usage, flags) {
        let mut copy: [u8; 40] = rd(info, 0);
        copy[16..20].copy_from_slice(&sub.to_ne_bytes());
        let rc = f(pd, copy.as_ptr() as *const c_void, out);
        if rc == VK_SUCCESS && !out.is_null() {
            wr::<u32>(out, 16 + 20, SAMPLE_COUNT_1);
        }
        rc
    } else {
        VK_ERROR_FORMAT_NOT_SUPPORTED
    };
    trace(format_args!(
        "vkGetPhysicalDeviceImageFormatProperties2({name}, type={kind}, tiling={tiling}, usage=0x{usage:x}, flags=0x{flags:x}): EMULATED rc={rc}"
    ));
    rc
}

#[repr(C, align(8))]
struct StrippedDeviceInfo {
    info: [u8; 72],
    features: [u32; FEATURE_COUNT],
    features2: [u8; 240],
}

/// What [`strip_device_features`] built for one `vkCreateDevice`: usually a copy
/// of the create info with `textureCompressionETC2` cleared, and, for a
/// `VkPhysicalDeviceFeatures2` that is not first in the chain, the caller's own
/// field cleared for the duration of the call and put back on drop.
pub struct Stripped {
    copy: Option<Box<StrippedDeviceInfo>>,
    restore: Vec<(usize, u32)>,
}

impl Stripped {
    /// The create info the host driver should be given.
    pub fn as_ptr(&self, original: *const c_void) -> *const c_void {
        self.copy.as_ref().map_or(original, |c| c.info.as_ptr() as *const c_void)
    }
}

impl Drop for Stripped {
    fn drop(&mut self) {
        for &(at, was) in &self.restore {
            // SAFETY: `at` is the address of a feature word inside the
            // caller's `VkPhysicalDeviceFeatures2`, which outlives the
            // `vkCreateDevice` call this guard lives within.
            unsafe { std::ptr::write_unaligned(at as *mut u32, was) };
        }
    }
}

pub fn strip_device_features(pd: *mut c_void, info: *const c_void) -> Option<Stripped> {
    if info.is_null() {
        return None;
    }
    strip_with(emulate_for(pd), bc_for(pd), info)
}

/// The decision and the rewrite without the physical-device query, so tests can
/// reach the chain handling. `bc` also enables `textureCompressionBC`, since the
/// images will be BC.
fn strip_with(emulate: bool, bc: bool, info: *const c_void) -> Option<Stripped> {
    let enabled: *const c_void = rd(info, 64);
    let head: *const c_void = rd(info, 8);
    let f2 = chain_find(head, ST_PHYSICAL_DEVICE_FEATURES_2);
    let via_features = !enabled.is_null() && rd::<u32>(enabled, FEATURE_ETC2 * 4) != 0;
    let via_features2 = !f2.is_null() && rd::<u32>(f2, 16 + FEATURE_ETC2 * 4) != 0;
    trace(format_args!(
        "vkCreateDevice: pEnabledFeatures={} textureCompressionETC2 via pEnabledFeatures={} via Features2={} (Features2 in chain: {}, first node: {}); emulation {}",
        if enabled.is_null() { "null" } else { "set" },
        via_features,
        via_features2,
        !f2.is_null(),
        !f2.is_null() && f2 == head,
        if emulate { "on" } else { "off" },
    ));
    if !emulate || !(via_features || via_features2) {
        return None;
    }
    let mut s = Stripped { copy: None, restore: Vec::new() };
    if via_features || (via_features2 && f2 == head) {
        let mut c =
            Box::new(StrippedDeviceInfo { info: rd(info, 0), features: [0; FEATURE_COUNT], features2: [0; 240] });
        if via_features {
            c.features = rd(enabled, 0);
            c.features[FEATURE_ETC2] = 0;
            c.features[FEATURE_BC] |= u32::from(bc);
            let p = c.features.as_ptr() as usize;
            c.info[64..72].copy_from_slice(&p.to_ne_bytes());
        }
        if via_features2 && f2 == head {
            c.features2 = rd(f2, 0);
            let at = 16 + FEATURE_ETC2 * 4;
            c.features2[at..at + 4].copy_from_slice(&0u32.to_ne_bytes());
            if bc {
                let at = 16 + FEATURE_BC * 4;
                c.features2[at..at + 4].copy_from_slice(&1u32.to_ne_bytes());
            }
            let p = c.features2.as_ptr() as usize;
            c.info[8..16].copy_from_slice(&p.to_ne_bytes());
        }
        s.copy = Some(c);
    }
    if via_features2 && f2 != head {
        // Not first in the chain, so the chain cannot be copied: the nodes ahead
        // are of unknown size. Leaving the feature on fails with
        // `VK_ERROR_FEATURE_NOT_PRESENT`, so clear the one word for the length of
        // the call; `Stripped`'s drop restores it.
        let at = (f2 as usize) + 16 + FEATURE_ETC2 * 4;
        // SAFETY: `f2` is a live `VkPhysicalDeviceFeatures2` in the caller's
        // chain, and the word is restored before `vkCreateDevice` returns.
        unsafe { std::ptr::write_unaligned(at as *mut u32, 0) };
        s.restore.push((at, 1));
        let at = (f2 as usize) + 16 + FEATURE_BC * 4;
        let was: u32 = rd(at as *const c_void, 0);
        if bc && was == 0 {
            // SAFETY: as above.
            unsafe { std::ptr::write_unaligned(at as *mut u32, 1) };
            s.restore.push((at, was));
        }
        trace(format_args!(
            "vkCreateDevice: Features2 is not the first pNext node; its ETC2 bit is cleared in place for the call"
        ));
    }
    trace(format_args!("vkCreateDevice: textureCompressionETC2 stripped before the host driver sees it"));
    Some(s)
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
            })
        }
    })();
    match dev {
        Some(d) => {
            trace(format_args!("device {device:p}: ETC2/EAC emulation active ({} memory types)", d.memory_types.len()));
            forget_device();
            DEV.store(Box::into_raw(Box::new(d)), Release);
        }
        None => unhandled(format_args!("device {device:p}: could not resolve the host calls staging needs")),
    }
}

fn active() -> Option<&'static Dev> {
    let p = DEV.load(Acquire);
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
    st.mapped.write().unwrap_or_else(|e| e.into_inner()).clear();
    st.cmd_pool.lock().unwrap_or_else(|e| e.into_inner()).clear();
    let cmds: Vec<Arc<Mutex<CmdState>>> =
        st.cmds.lock().unwrap_or_else(|e| e.into_inner()).drain().map(|(_, c)| c).collect();
    LIVE_CMDS.store(0, Relaxed);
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
}

#[derive(Default)]
struct State {
    images: RwLock<HashMap<u64, EmuImage>>,
    buffers: RwLock<HashMap<u64, (u64, u64)>>,
    mapped: RwLock<HashMap<u64, (usize, u64, u64)>>,
    cmd_pool: Mutex<HashMap<usize, u64>>,
    cmds: Mutex<HashMap<usize, Arc<Mutex<CmdState>>>>,
}

fn state() -> &'static State {
    static STATE: OnceLock<State> = OnceLock::new();
    STATE.get_or_init(Default::default)
}

static LIVE_CMDS: AtomicUsize = AtomicUsize::new(0);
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
        tracing::info!(
            target: "vulkan",
            "vulkan-etc: emulated textures live: {} MiB as stored, {mib} MiB as RGBA8, {} images; \
             {:.1} Mtexels converted in {} ms",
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

fn hash(data: &[u8]) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ data.len() as u64;
    let (words, rest) = data.as_chunks::<8>();
    for c in words {
        let w = u64::from_le_bytes(*c);
        h = (h ^ w).wrapping_mul(0x0100_0000_01b3).rotate_left(29);
    }
    for &b in rest {
        h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
    }
    h
}

struct BandTask {
    format: EtcFormat,
    bc: bool,
    src_ptr: usize,
    src_len: usize,
    row_blocks: usize,
    rows_of_blocks: usize,
    dst_ptr: usize,
    dst_len: usize,
    width: usize,
    height: usize,
}

struct DecodeBatch {
    tasks: Vec<BandTask>,
    next: AtomicUsize,
    done: AtomicUsize,
    first_err: Mutex<Option<String>>,
    finish_mu: Mutex<()>,
    finish_cv: Condvar,
}

struct DecodePool {
    queue: Mutex<VecDeque<Arc<DecodeBatch>>>,
    cv: Condvar,
    worker_count: usize,
}

fn process_batch(batch: &DecodeBatch) {
    let total = batch.tasks.len();
    loop {
        let idx = batch.next.fetch_add(1, Relaxed);
        if idx >= total {
            break;
        }
        let task = &batch.tasks[idx];
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let src = slice(task.src_ptr as *const c_void, task.src_len);
            let dst = slice_mut(task.dst_ptr as *mut c_void, task.dst_len);
            let surface = Surface { data: src, row_blocks: task.row_blocks, rows_of_blocks: task.rows_of_blocks };
            convert(task.format, task.bc, &surface, task.width, task.height, dst)
        }));
        match res {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                let mut err = batch.first_err.lock().unwrap_or_else(|e| e.into_inner());
                if err.is_none() {
                    *err = Some(e);
                }
            }
            Err(_) => {
                let mut err = batch.first_err.lock().unwrap_or_else(|e| e.into_inner());
                if err.is_none() {
                    *err = Some("decode thread panicked".into());
                }
            }
        }
        if batch.done.fetch_add(1, Release) + 1 == total {
            // Acquire the wait mutex before signaling so `wait_done` cannot miss
            // the condition transition between checking `done` and sleeping.
            let _guard = batch.finish_mu.lock().unwrap_or_else(|e| e.into_inner());
            batch.finish_cv.notify_all();
        }
    }
}

fn decode_pool() -> &'static DecodePool {
    static POOL: OnceLock<DecodePool> = OnceLock::new();
    POOL.get_or_init(|| {
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get()).min(8);
        let worker_count = threads.saturating_sub(1);
        DecodePool { queue: Mutex::new(VecDeque::new()), cv: Condvar::new(), worker_count }
    })
}

fn ensure_decode_workers() -> &'static DecodePool {
    static STARTED: OnceLock<()> = OnceLock::new();
    let pool = decode_pool();
    STARTED.get_or_init(|| {
        for i in 0..pool.worker_count {
            let _ = std::thread::Builder::new().name(format!("etc-decode-{i}")).spawn(move || loop {
                let batch = {
                    let mut q = pool.queue.lock().unwrap_or_else(|e| e.into_inner());
                    loop {
                        if let Some(front) = q.front() {
                            break Arc::clone(front);
                        }
                        q = pool.cv.wait(q).unwrap_or_else(|e| e.into_inner());
                    }
                };
                process_batch(&batch);
                let mut q = pool.queue.lock().unwrap_or_else(|e| e.into_inner());
                if q.front().is_some_and(|front| Arc::ptr_eq(front, &batch))
                    && batch.next.load(Relaxed) >= batch.tasks.len()
                {
                    q.pop_front();
                }
            });
        }
    });
    pool
}

impl Job {
    /// Bytes of output for one layer, and for one row of 4x4 blocks: tightly
    /// packed blocks when re-encoding as BC, scanlines when decoding.
    fn out_layout(&self) -> (usize, usize) {
        if self.bc {
            let row = self.width.div_ceil(4) * self.format.block_bytes();
            (row * self.height.div_ceil(4), row)
        } else {
            let tb = self.format.texel_bytes();
            (self.width * self.height * tb, 4 * self.width * tb)
        }
    }
}

fn convert(format: EtcFormat, bc: bool, src: &Surface<'_>, w: usize, h: usize, dst: &mut [u8]) -> Result<(), String> {
    if bc {
        etc_decode::transcode_region(format, src, w, h, dst)
    } else {
        etc_decode::decode_region(format, src, w, h, dst)
    }
}

fn run_job(job: &Job, src: &[u8]) -> Result<(), String> {
    if job.width == 0 || job.height == 0 || job.layers == 0 {
        return Ok(());
    }
    let dst = slice_mut(job.dst as *mut c_void, job.dst_len);
    let bb = job.format.block_bytes();
    let (per_layer, band_row_bytes) = job.out_layout();
    let block_rows = job.height.div_ceil(4);
    let total_texels = job.width * job.height * job.layers;
    let parallel = total_texels >= 256 * 256;
    let pool = if parallel { Some(ensure_decode_workers()) } else { None };
    let worker_threads = pool.map_or(1, |p| p.worker_count + 1);
    if worker_threads <= 1 {
        for (layer, out) in dst.chunks_mut(per_layer).take(job.layers).enumerate() {
            let data = src.get(layer * job.layer_stride..).ok_or("layer outside the source")?;
            let surface = Surface { data, row_blocks: job.row_blocks, rows_of_blocks: job.rows_of_blocks };
            convert(job.format, job.bc, &surface, job.width, job.height, out)?;
        }
        return Ok(());
    }
    let bands_per_layer = if job.width * job.height >= 256 * 256 { worker_threads } else { 1 };
    let band = block_rows.div_ceil(bands_per_layer).max(1);
    let mut tasks = Vec::with_capacity(job.layers * bands_per_layer);
    for (layer, out) in dst.chunks_mut(per_layer).take(job.layers).enumerate() {
        let data = src.get(layer * job.layer_stride..).ok_or("layer outside the source")?;
        for (i, rows) in out.chunks_mut(band * band_row_bytes).enumerate() {
            let first = i * band;
            let height = (job.height - first * 4).min(band * 4);
            let band_src = data.get(first * job.row_blocks * bb..).ok_or("band outside the source")?;
            tasks.push(BandTask {
                format: job.format,
                bc: job.bc,
                src_ptr: band_src.as_ptr() as usize,
                src_len: band_src.len(),
                row_blocks: job.row_blocks,
                rows_of_blocks: job.rows_of_blocks.saturating_sub(first),
                dst_ptr: rows.as_mut_ptr() as usize,
                dst_len: rows.len(),
                width: job.width,
                height,
            });
        }
    }
    if tasks.len() <= 1 {
        for t in &tasks {
            let band_src = slice(t.src_ptr as *const c_void, t.src_len);
            let rows = slice_mut(t.dst_ptr as *mut c_void, t.dst_len);
            let surface = Surface { data: band_src, row_blocks: t.row_blocks, rows_of_blocks: t.rows_of_blocks };
            convert(t.format, t.bc, &surface, t.width, t.height, rows)?;
        }
        return Ok(());
    }
    let total = tasks.len();
    let batch = Arc::new(DecodeBatch {
        tasks,
        next: AtomicUsize::new(0),
        done: AtomicUsize::new(0),
        first_err: Mutex::new(None),
        finish_mu: Mutex::new(()),
        finish_cv: Condvar::new(),
    });
    let pool = pool.expect("worker_threads > 1 guarantees pool");
    {
        let mut q = pool.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.push_back(Arc::clone(&batch));
        pool.cv.notify_all();
    }
    process_batch(&batch);
    {
        let mut guard = batch.finish_mu.lock().unwrap_or_else(|e| e.into_inner());
        while batch.done.load(Acquire) < total {
            guard = batch.finish_cv.wait(guard).unwrap_or_else(|e| e.into_inner());
        }
    }
    {
        let mut q = pool.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.retain(|b| !Arc::ptr_eq(b, &batch));
    }
    if let Some(e) = batch.first_err.lock().unwrap_or_else(|e| e.into_inner()).take() {
        return Err(e);
    }
    Ok(())
}

fn source_bytes(
    mapped: &HashMap<u64, (usize, u64, u64)>,
    memory: u64,
    mem_offset: u64,
    len: usize,
) -> Result<&'static [u8], String> {
    let &(ptr, map_offset, map_size) =
        mapped.get(&memory).ok_or_else(|| format!("memory 0x{memory:x} is not mapped"))?;
    if mem_offset < map_offset
        || (map_size != WHOLE_SIZE && mem_offset.saturating_add(len as u64) > map_offset.saturating_add(map_size))
    {
        return Err(format!(
            "source range {mem_offset}+{len} lies outside the mapping {map_offset}+{map_size} of memory 0x{memory:x}"
        ));
    }
    Ok(slice((ptr + (mem_offset - map_offset) as usize) as *const c_void, len))
}

fn copy_source_bytes(
    mapped: &RwLock<HashMap<u64, (usize, u64, u64)>>,
    memory: u64,
    mem_offset: u64,
    len: usize,
    out: &mut Vec<u8>,
) -> Result<(), String> {
    let map = mapped.read().unwrap_or_else(|e| e.into_inner());
    let src = source_bytes(&map, memory, mem_offset, len)?;
    out.clear();
    out.reserve(len);
    #[cfg(target_arch = "x86_64")]
    if std::arch::is_x86_feature_detected!("sse4.1") {
        // SAFETY: SSE4.1 was just detected, `src` is `len` readable bytes and
        // `out` is a heap buffer with that much capacity, all of it written.
        unsafe {
            streaming_copy(src.as_ptr(), out.as_mut_ptr(), len);
            out.set_len(len);
        }
        return Ok(());
    }
    out.extend_from_slice(src);
    Ok(())
}

/// The engine uploads from uncached (write-combined) memory on RADV, where each
/// ordinary load goes out to memory on its own: 223 MB/s on its own uploads,
/// against 3,083 MB/s with `MOVNTDQA`, which fetches a whole line for four
/// loads (ADR-049). On cached memory it is an ordinary load. The technique is
/// Mesa's `util_streaming_load_memcpy`.
///
/// # Safety
/// SSE4.1, `len` readable at `src` and writable at `dst`, not overlapping.
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse4.1")]
unsafe fn streaming_copy(src: *const u8, dst: *mut u8, len: usize) {
    use std::arch::x86_64::{__m128i, _mm_mfence, _mm_storeu_si128, _mm_stream_load_si128};
    // SAFETY: every offset stays below `len`, the loads start at a 16-byte
    // boundary of `src` and the stores need no alignment.
    unsafe {
        // The load needs an aligned source; the store takes any destination.
        let mut at = src.align_offset(16).min(len);
        std::ptr::copy_nonoverlapping(src, dst, at);
        // So that no load is served from a line fetched before the engine's writes.
        _mm_mfence();
        while at + 64 <= len {
            let from = src.add(at) as *const __m128i;
            let to = dst.add(at) as *mut __m128i;
            let a = _mm_stream_load_si128(from);
            let b = _mm_stream_load_si128(from.add(1));
            let c = _mm_stream_load_si128(from.add(2));
            let d = _mm_stream_load_si128(from.add(3));
            _mm_storeu_si128(to, a);
            _mm_storeu_si128(to.add(1), b);
            _mm_storeu_si128(to.add(2), c);
            _mm_storeu_si128(to.add(3), d);
            at += 64;
        }
        std::ptr::copy_nonoverlapping(src.add(at), dst.add(at), len - at);
    }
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
}

fn release_cmd(dev: &Dev, cmd: CmdState) {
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

#[repr(C)]
#[derive(Clone, Copy)]
struct BufferImageCopy {
    buffer_offset: u64,
    buffer_row_length: u32,
    buffer_image_height: u32,
    aspect_mask: u32,
    mip_level: u32,
    base_array_layer: u32,
    layer_count: u32,
    image_offset: [i32; 3],
    image_extent: [u32; 3],
}

fn emulate_copy(
    dev: &Dev,
    cmd: *mut c_void,
    src_buffer: u64,
    image: u64,
    emu: EmuImage,
    layout: i32,
    region: &BufferImageCopy,
) -> Result<String, String> {
    let fmt = emu.format;
    let [w, h, d] = region.image_extent;
    if d != 1 {
        return Err(format!("depth {d} copies are not emulated"));
    }
    let (w, h) = (w as usize, h as usize);
    let row_texels = if region.buffer_row_length == 0 { w } else { region.buffer_row_length as usize };
    let img_texels = if region.buffer_image_height == 0 { h } else { region.buffer_image_height as usize };
    let row_blocks = row_texels.div_ceil(4);
    let rows_of_blocks = img_texels.div_ceil(4);
    let layer_stride = row_blocks * rows_of_blocks * fmt.block_bytes();
    let layers = region.layer_count.max(1) as usize;
    let last_layer = (h.div_ceil(4).saturating_sub(1) * row_blocks + w.div_ceil(4)) * fmt.block_bytes();
    let src_len = (layers - 1) * layer_stride + last_layer;
    let bc = emu.bc && bc_format(emu.etc).is_some();

    let st = state();
    let &(memory, bind_offset) = st
        .buffers
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&src_buffer)
        .ok_or_else(|| format!("source buffer 0x{src_buffer:x} has no recorded binding"))?;
    let mem_offset = bind_offset.checked_add(region.buffer_offset).ok_or("the copy starts past the end of memory")?;

    std::thread_local! {
        static SRC_BUF: std::cell::RefCell<Vec<u8>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let cmd_arc = {
        let mut cmds = st.cmds.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(cmds.entry(cmd as usize).or_insert_with(|| {
            LIVE_CMDS.fetch_add(1, Relaxed);
            Arc::new(Mutex::new(CmdState::default()))
        }))
    };
    let mut job = Job {
        format: fmt,
        bc,
        row_blocks,
        rows_of_blocks,
        layer_stride,
        layers,
        width: w,
        height: h,
        dst: 0,
        dst_len: 0,
    };
    let dst_len = job.out_layout().0 * layers;
    let (buffer, offset, dst) = {
        let mut cs = cmd_arc.lock().unwrap_or_else(|e| e.into_inner());
        staging(dev, &mut cs, dst_len as u64)?
    };
    (job.dst, job.dst_len) = (dst, dst_len);
    let (decoded, h64, note) = SRC_BUF.with(|cell| -> Result<(bool, u64, std::borrow::Cow<'static, str>), String> {
        let mut src_buf = cell.borrow_mut();
        match copy_source_bytes(&st.mapped, memory, mem_offset, src_len, &mut src_buf) {
            Ok(()) => {
                let t = std::time::Instant::now();
                let hv = hash(&src_buf);
                run_job(&job, &src_buf)?;
                let us = t.elapsed().as_micros() as u64;
                CONVERTED_TEXELS.fetch_add((w * h * layers) as u64, Relaxed);
                DECODE_US.fetch_add(us as usize, Relaxed);
                Ok((
                    true,
                    hv,
                    std::borrow::Cow::Owned(format!(
                        "decoded at record in {us} us ({} ms total)",
                        DECODE_US.load(Relaxed) / 1000
                    )),
                ))
            }
            Err(e) => {
                slice_mut(dst as *mut c_void, dst_len).fill(0);
                unhandled(format_args!("source not readable at record time ({e}); will retry at submit"));
                Ok((false, 0, std::borrow::Cow::Borrowed("deferred to submit")))
            }
        }
    })?;
    cmd_arc.lock().unwrap_or_else(|e| e.into_inner()).pending.push(Pending {
        memory,
        mem_offset,
        len: src_len,
        hash: h64,
        decoded,
        job,
    });
    let out = BufferImageCopy { buffer_offset: offset, buffer_row_length: 0, buffer_image_height: 0, ..*region };
    (dev.copy_buffer_to_image)(cmd, buffer, image, layout, 1, &out as *const BufferImageCopy as *const c_void);
    glcount::ETC_REGION_DECODED.fetch_add(1, Relaxed);
    Ok(format!(
        "{note}: src buffer 0x{src_buffer:x} mem 0x{memory:x}+{mem_offset} {src_len} B, rowLength={} imageHeight={} -> staging 0x{buffer:x}+{offset} {dst_len} B",
        region.buffer_row_length, region.buffer_image_height
    ))
}

type CopyBufferToImageFn = extern "C" fn(*mut c_void, u64, u64, i32, u32, *const c_void);

extern "C" fn cmd_copy_buffer_to_image(
    cmd: *mut c_void,
    src: u64,
    image: u64,
    layout: i32,
    count: u32,
    regions: *const c_void,
) {
    let Some(f) = H_CMD_COPY_BUFFER_TO_IMAGE.get() else { return };
    let (Some(emu), Some(dev)) = (is_emulated(image), active()) else {
        return f(cmd, src, image, layout, count, regions);
    };
    let regions: Vec<BufferImageCopy> =
        (0..count as usize).map(|i| rd(regions, i * std::mem::size_of::<BufferImageCopy>())).collect();
    copy_regions(dev, cmd, src, image, emu, layout, &regions, "vkCmdCopyBufferToImage");
}

#[allow(clippy::too_many_arguments)]
fn copy_regions(
    dev: &Dev,
    cmd: *mut c_void,
    src: u64,
    image: u64,
    emu: EmuImage,
    layout: i32,
    regions: &[BufferImageCopy],
    via: &str,
) {
    for r in regions {
        let what = format!(
            "{via}(image=0x{image:x} {}x{} fmt={}->{} mip={} layers={}+{} offset={:?} extent={:?} bufferOffset={})",
            emu.width,
            emu.height,
            emu.etc,
            emu.substitute,
            r.mip_level,
            r.base_array_layer,
            r.layer_count,
            r.image_offset,
            r.image_extent,
            r.buffer_offset
        );
        match emulate_copy(dev, cmd, src, image, emu, layout, r) {
            Ok(how) => trace(format_args!("{what}: {how}")),
            Err(e) => unhandled(format_args!("{what}: region skipped, {e}")),
        }
    }
}

extern "C" fn cmd_copy_buffer_to_image2(cmd: *mut c_void, info: *const c_void) {
    let Some(f) = H_CMD_COPY_BUFFER_TO_IMAGE2.get() else {
        return;
    };
    if info.is_null() {
        return f(cmd, info);
    }
    let image: u64 = rd(info, 24);
    let (Some(emu), Some(dev)) = (is_emulated(image), active()) else {
        return f(cmd, info);
    };
    let src: u64 = rd(info, 16);
    let layout: i32 = rd(info, 32);
    let count: u32 = rd(info, 36);
    let p: *const c_void = rd(info, 40);
    let regions: Vec<BufferImageCopy> = (0..count as usize)
        .map(|i| {
            let r = (p as *const u8).wrapping_add(i * 72) as *const c_void;
            if !rd::<*const c_void>(r, 8).is_null() {
                unhandled(format_args!("vkCmdCopyBufferToImage2 region with a pNext chain; the chain is ignored"));
            }
            BufferImageCopy {
                buffer_offset: rd(r, 16),
                buffer_row_length: rd(r, 24),
                buffer_image_height: rd(r, 28),
                aspect_mask: rd(r, 32),
                mip_level: rd(r, 36),
                base_array_layer: rd(r, 40),
                layer_count: rd(r, 44),
                image_offset: rd(r, 48),
                image_extent: rd(r, 60),
            }
        })
        .collect();
    copy_regions(dev, cmd, src, image, emu, layout, &regions, "vkCmdCopyBufferToImage2");
}

extern "C" fn cmd_copy_image(
    cmd: *mut c_void,
    src: u64,
    src_layout: i32,
    dst: u64,
    dst_layout: i32,
    count: u32,
    regions: *const c_void,
) {
    let Some(f) = H_CMD_COPY_IMAGE.get() else {
        return;
    };
    if check_image_pair("vkCmdCopyImage", src, dst) {
        f(cmd, src, src_layout, dst, dst_layout, count, regions);
    }
}

extern "C" fn cmd_copy_image2(cmd: *mut c_void, info: *const c_void) {
    let Some(f) = H_CMD_COPY_IMAGE2.get() else {
        return;
    };
    if info.is_null() || check_image_pair("vkCmdCopyImage2", rd(info, 16), rd(info, 32)) {
        f(cmd, info);
    }
}

fn check_image_pair(via: &str, src: u64, dst: u64) -> bool {
    let (s, d) = (is_emulated(src), is_emulated(dst));
    match (s, d) {
        (None, None) => true,
        (Some(a), Some(b)) if a.format == b.format => {
            trace(format_args!(
                "{via}(0x{src:x} -> 0x{dst:x}): both emulated as the same format, copied texel for texel"
            ));
            true
        }
        _ => {
            unhandled(format_args!(
                "{via}(0x{src:x} -> 0x{dst:x}): an emulated ETC image copied against a different format; skipped"
            ));
            false
        }
    }
}

extern "C" fn cmd_blit_image(
    cmd: *mut c_void,
    src: u64,
    src_layout: i32,
    dst: u64,
    dst_layout: i32,
    count: u32,
    regions: *const c_void,
    filter: i32,
) {
    let Some(f) = H_CMD_BLIT_IMAGE.get() else {
        return;
    };
    note_blit("vkCmdBlitImage", src, dst);
    f(cmd, src, src_layout, dst, dst_layout, count, regions, filter);
}

extern "C" fn cmd_blit_image2(cmd: *mut c_void, info: *const c_void) {
    let Some(f) = H_CMD_BLIT_IMAGE2.get() else {
        return;
    };
    if !info.is_null() {
        note_blit("vkCmdBlitImage2", rd(info, 16), rd(info, 32));
    }
    f(cmd, info);
}

fn note_blit(via: &str, src: u64, dst: u64) {
    if is_emulated(src).is_some() || is_emulated(dst).is_some() {
        unhandled(format_args!(
            "{via}(0x{src:x} -> 0x{dst:x}) touches an emulated ETC image; BLIT is not advertised, forwarded on the substitute"
        ));
    }
}

extern "C" fn cmd_copy_image_to_buffer(
    cmd: *mut c_void,
    image: u64,
    layout: i32,
    dst: u64,
    count: u32,
    regions: *const c_void,
) {
    let Some(f) = H_CMD_COPY_IMAGE_TO_BUFFER.get() else {
        return;
    };
    if is_emulated(image).is_some() {
        unhandled(format_args!(
            "vkCmdCopyImageToBuffer from emulated ETC image 0x{image:x}: the substitute holds decoded texels, skipped"
        ));
        return;
    }
    f(cmd, image, layout, dst, count, regions);
}

extern "C" fn cmd_copy_image_to_buffer2(cmd: *mut c_void, info: *const c_void) {
    let Some(f) = H_CMD_COPY_IMAGE_TO_BUFFER2.get() else {
        return;
    };
    if !info.is_null() {
        let image: u64 = rd(info, 16);
        if is_emulated(image).is_some() {
            unhandled(format_args!(
                "vkCmdCopyImageToBuffer2 from emulated ETC image 0x{image:x}: the substitute holds decoded texels, skipped"
            ));
            return;
        }
    }
    f(cmd, info);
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
        state().buffers.write().unwrap_or_else(|e| e.into_inner()).remove(&buffer);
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
    if LIVE_CMDS.load(Relaxed) != 0 && !submits.is_null() {
        let mut all = Vec::new();
        for i in 0..count as usize {
            let s = (submits as *const u8).wrapping_add(i * 72) as *const c_void;
            let n: u32 = rd(s, 40);
            let p: *const c_void = rd(s, 48);
            all.extend((0..n as usize).map(|j| rd::<usize>(p, j * 8)));
        }
        check_pending(all.into_iter());
    }
    f(queue, count, submits, fence)
}

extern "C" fn queue_submit2(queue: *mut c_void, count: u32, submits: *const c_void, fence: u64) -> i32 {
    let Some(f) = H_QUEUE_SUBMIT2.get() else {
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    if LIVE_CMDS.load(Relaxed) != 0 && !submits.is_null() {
        let mut all = Vec::new();
        for i in 0..count as usize {
            let s = (submits as *const u8).wrapping_add(i * 64) as *const c_void;
            let n: u32 = rd(s, 32);
            let p: *const c_void = rd(s, 40);
            all.extend((0..n as usize).map(|j| rd::<usize>(p, j * 32 + 16)));
        }
        check_pending(all.into_iter());
    }
    f(queue, count, submits, fence)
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
    }
    f(device, pool, alloc);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn substitutes_keep_srgb_and_signedness() {
        let table: Vec<(u32, u32)> = (147..=156).map(|f| (f, etc_format(f).unwrap().1)).collect();
        assert_eq!(
            table,
            vec![
                (147, 37),
                (148, 43),
                (149, 37),
                (150, 43),
                (151, 37),
                (152, 43),
                (153, 70),
                (154, 71),
                (155, 77),
                (156, 78)
            ]
        );
        assert!(etc_format(146).is_none());
        assert!(etc_format(157).is_none());
    }

    #[test]
    fn only_sampling_and_transfers_are_emulated() {
        assert!(image_request_ok(IMAGE_TILING_OPTIMAL, 0x7, 0));
        assert!(image_request_ok(IMAGE_TILING_OPTIMAL, 0x4, IMAGE_CREATE_CUBE_COMPATIBLE));
        assert!(!image_request_ok(1, 0x4, 0));
        assert!(!image_request_ok(IMAGE_TILING_OPTIMAL, 0x10, 0));
        assert!(!image_request_ok(IMAGE_TILING_OPTIMAL, 0x8, 0));
        assert!(!image_request_ok(IMAGE_TILING_OPTIMAL, 0x4, 0x80));
    }

    fn job_for(width: usize, height: usize, layers: usize, dst: &mut [u8]) -> Job {
        let row_blocks = width.div_ceil(4);
        let rows_of_blocks = height.div_ceil(4);
        Job {
            format: EtcFormat::Rgba8,
            bc: false,
            row_blocks,
            rows_of_blocks,
            layer_stride: row_blocks * rows_of_blocks * 16,
            layers,
            width,
            height,
            dst: dst.as_mut_ptr() as usize,
            dst_len: dst.len(),
        }
    }

    #[test]
    fn a_large_region_decoded_in_bands_matches_one_pass() {
        let (w, h, layers): (usize, usize, usize) = (514, 262, 2);
        let blocks = w.div_ceil(4) * h.div_ceil(4) * layers;
        let mut seed = 0x1234_5678_u32;
        let src: Vec<u8> = (0..blocks * 16)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect();
        let mut banded = vec![0u8; w * h * 4 * layers];
        let job = job_for(w, h, layers, &mut banded);
        run_job(&job, &src).unwrap();
        let mut single = vec![0u8; w * h * 4 * layers];
        for layer in 0..layers {
            let surface = Surface {
                data: &src[layer * job.layer_stride..],
                row_blocks: job.row_blocks,
                rows_of_blocks: job.rows_of_blocks,
            };
            etc_decode::decode_region(
                EtcFormat::Rgba8,
                &surface,
                w,
                h,
                &mut single[layer * w * h * 4..(layer + 1) * w * h * 4],
            )
            .unwrap();
        }
        assert!(banded == single);
    }

    /// The module's hash written out by hand, as the test's reference.
    fn reference_hash(data: &[u8]) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325 ^ data.len() as u64;
        let whole = data.len() / 8 * 8;
        let mut i = 0;
        while i < whole {
            let mut w = 0u64;
            for k in 0..8 {
                w |= u64::from(data[i + k]) << (8 * k);
            }
            h = (h ^ w).wrapping_mul(0x0100_0000_01b3).rotate_left(29);
            i += 8;
        }
        for &b in &data[whole..] {
            h = (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3);
        }
        h
    }

    #[test]
    fn the_hash_is_unchanged_across_every_remainder_length() {
        let data: Vec<u8> = (0..70u32).map(|i| (i * 37 + 11) as u8).collect();
        for len in 0..data.len() {
            assert_eq!(hash(&data[..len]), reference_hash(&data[..len]), "length {len}");
        }
    }

    #[test]
    fn emulation_is_decided_by_the_missing_feature_or_the_test_switch() {
        assert!(should_emulate(false, false));
        assert!(!should_emulate(true, false));
        assert!(should_emulate(true, true));
        assert!(should_emulate(false, true));
    }

    fn word(buf: &mut [u64], byte: usize, v: u32) {
        let at = byte / 8;
        let shift = (byte % 8) * 8;
        buf[at] = (buf[at] & !(0xffff_ffffu64 << shift)) | (u64::from(v) << shift);
    }

    fn word_at(buf: &[u64], byte: usize) -> u32 {
        (buf[byte / 8] >> ((byte % 8) * 8)) as u32
    }

    #[test]
    fn a_device_image_query_for_an_etc_image_is_sized_as_the_substitute() {
        let mut create = [0u64; 11];
        word(&mut create, 0, 14);
        word(&mut create, 24, 147);
        let mut info = [0u64; 4];
        info[2] = create.as_ptr() as u64;

        let sub = substitute_image_info(info.as_ptr() as *const c_void, false).expect("an ETC2 format is substituted");
        assert_eq!(rd::<u32>(sub.create.as_ptr() as *const c_void, 24), 37);
        assert_eq!(rd::<usize>(sub.info.as_ptr() as *const c_void, 16), sub.create.as_ptr() as usize);
        assert_eq!(word_at(&create, 24), 147, "the engine's own create info is not modified");

        word(&mut create, 24, 37);
        assert!(substitute_image_info(info.as_ptr() as *const c_void, false).is_none());
        info[2] = 0;
        assert!(substitute_image_info(info.as_ptr() as *const c_void, false).is_none());
        assert!(substitute_image_info(std::ptr::null(), false).is_none());
    }

    /// A `VkDeviceCreateInfo` whose chain is `[other node] -> Features2`, with
    /// the ETC2 feature enabled in the Features2.
    fn chain_with_features2_second() -> (Vec<u64>, Vec<u64>, Vec<u64>) {
        let mut other = vec![0u64; 2];
        word(&mut other, 0, 1_000_000_001);
        let mut f2 = vec![0u64; 30];
        word(&mut f2, 0, ST_PHYSICAL_DEVICE_FEATURES_2);
        word(&mut f2, 16 + FEATURE_ETC2 * 4, 1);
        other[1] = f2.as_ptr() as u64;
        let mut info = vec![0u64; 9];
        word(&mut info, 0, 3);
        info[1] = other.as_ptr() as u64;
        (info, other, f2)
    }

    #[test]
    fn features2_behind_another_node_is_cleared_for_the_call_and_put_back() {
        let (info, _other, f2) = chain_with_features2_second();
        let at = 16 + FEATURE_ETC2 * 4;
        let stripped =
            strip_with(true, false, info.as_ptr() as *const c_void).expect("an ETC2 feature in the chain is stripped");
        assert_eq!(word_at(&f2, at), 0, "the driver must not see the feature enabled");
        assert_eq!(stripped.as_ptr(info.as_ptr() as *const c_void), info.as_ptr() as *const c_void);
        drop(stripped);
        assert_eq!(word_at(&f2, at), 1, "the engine's structure is restored");
    }

    #[test]
    fn re_encoding_as_bc_switches_bc_on_for_the_call_and_puts_it_back() {
        let (info, _other, f2) = chain_with_features2_second();
        let (etc, bc) = (16 + FEATURE_ETC2 * 4, 16 + FEATURE_BC * 4);
        let stripped = strip_with(true, true, info.as_ptr() as *const c_void).expect("stripped");
        assert_eq!((word_at(&f2, etc), word_at(&f2, bc)), (0, 1), "the driver sees BC on and ETC2 off");
        drop(stripped);
        assert_eq!((word_at(&f2, etc), word_at(&f2, bc)), (1, 0), "the engine's structure is restored");

        let mut features = [0u32; FEATURE_COUNT];
        features[FEATURE_ETC2] = 1;
        let mut info = [0u64; 9];
        info[8] = features.as_ptr() as u64;
        let stripped = strip_with(true, true, info.as_ptr() as *const c_void).expect("stripped");
        let given: *const u32 = rd(stripped.as_ptr(info.as_ptr() as *const c_void), 64);
        let given = unsafe { std::slice::from_raw_parts(given, FEATURE_COUNT) };
        assert_eq!((given[FEATURE_ETC2], given[FEATURE_BC]), (0, 1));
        assert_eq!((features[FEATURE_ETC2], features[FEATURE_BC]), (1, 0), "no write to the caller's array");
    }

    #[test]
    fn bc_is_automatic_below_seven_gib_and_both_switches_override() {
        let gib = |g: u64| Some(g << 30);
        assert!(bc_wanted(gib(2), false, false, false));
        assert!(bc_wanted(gib(6), false, false, false));
        assert!(!bc_wanted(Some((8 << 30) - (16 << 20)), false, false, false), "an 8 GB card's heap is under 8 GiB");
        assert!(!bc_wanted(gib(16), false, false, false));
        assert!(bc_wanted(None, false, false, false), "unknown size counts as small");
        assert!(bc_wanted(gib(16), true, false, false));
        assert!(!bc_wanted(gib(2), false, true, false));
        assert!(!bc_wanted(gib(2), true, true, false), "NO wins over FORCE");
        assert!(bc_wanted(gib(16), false, false, true), "a card that ran out before");
        assert!(!bc_wanted(gib(16), false, true, true), "NO wins over the memory of it");
    }

    static FAKE_ALLOCATE_RC: AtomicI64 = AtomicI64::new(0);

    extern "C" fn fake_allocate_memory(_: *mut c_void, _: *const c_void, _: *const c_void, _: *mut u64) -> i32 {
        FAKE_ALLOCATE_RC.load(Relaxed) as i32
    }

    extern "C" fn no_create_buffer(_: usize, _: *const c_void, _: *const c_void, _: *mut u64) -> i32 {
        VK_ERROR_INITIALIZATION_FAILED
    }
    extern "C" fn no_destroy_buffer(_: usize, _: u64, _: *const c_void) {}
    extern "C" fn no_requirements(_: usize, _: u64, _: *mut [u64; 3]) {}
    extern "C" fn no_allocate(_: usize, _: *const c_void, _: *const c_void, _: *mut u64) -> i32 {
        VK_ERROR_INITIALIZATION_FAILED
    }
    extern "C" fn no_free(_: usize, _: u64, _: *const c_void) {}
    extern "C" fn no_bind(_: usize, _: u64, _: u64, _: u64) -> i32 {
        VK_ERROR_INITIALIZATION_FAILED
    }
    extern "C" fn no_map(_: usize, _: u64, _: u64, _: u64, _: u32, _: *mut *mut c_void) -> i32 {
        VK_ERROR_INITIALIZATION_FAILED
    }
    extern "C" fn no_copy(_: *mut c_void, _: u64, _: u64, _: i32, _: u32, _: *const c_void) {}

    /// A device with memory type 0 in video memory, type 1 in system memory and
    /// nothing remembered.
    fn dev_remembering_at(name: &str) -> Dev {
        let marker = std::env::temp_dir().join(format!("cordial-vram-{}-{name}", std::process::id()));
        let _ = std::fs::remove_file(&marker);
        Dev {
            device: 0,
            create_buffer: no_create_buffer,
            destroy_buffer: no_destroy_buffer,
            buffer_requirements: no_requirements,
            allocate_memory: no_allocate,
            free_memory: no_free,
            bind_buffer_memory: no_bind,
            map_memory: no_map,
            copy_buffer_to_image: no_copy,
            memory_types: vec![MEMORY_DEVICE_LOCAL, MEMORY_HOST_VISIBLE],
            chunk_pool: Mutex::new(Vec::new()),
            bc: false,
            video_memory_types: 0b01,
            bc_would_help: true,
            card: Some("10de:2484".into()),
            marker,
            said_ran_out: std::sync::Once::new(),
        }
    }

    #[test]
    fn only_a_refusal_of_video_memory_is_remembered() {
        let dev = dev_remembering_at("remembered");
        for (type_index, rc) in [
            (0, VK_SUCCESS),
            (0, -1), // out of host memory
            (0, VK_ERROR_INITIALIZATION_FAILED),
            (1, VK_ERROR_OUT_OF_DEVICE_MEMORY),
            (40, VK_ERROR_OUT_OF_DEVICE_MEMORY),
        ] {
            note_allocation(&dev, type_index, rc);
            assert!(!dev.marker.exists(), "type {type_index} rc={rc}");
        }
        note_allocation(&dev, 0, VK_ERROR_OUT_OF_DEVICE_MEMORY);
        assert!(ran_out_before(&dev.marker, "10de:2484"));
        assert!(!ran_out_before(&dev.marker, "1002:73bf"), "another card does not inherit it");
        std::fs::remove_file(&dev.marker).unwrap();
        assert!(!ran_out_before(&dev.marker, "10de:2484"), "deleting the file forgets");

        // Already on BC, or a driver without it: nothing to remember.
        let dev = Dev { bc_would_help: false, ..dev_remembering_at("no-help") };
        note_allocation(&dev, 0, VK_ERROR_OUT_OF_DEVICE_MEMORY);
        assert!(!dev.marker.exists());
    }

    #[test]
    fn a_garbage_or_unreadable_marker_is_ignored() {
        let marker = std::env::temp_dir().join(format!("cordial-vram-{}-garbage", std::process::id()));
        std::fs::write(&marker, [0xff, 0x00, 0xfe]).unwrap();
        assert!(!ran_out_before(&marker, "10de:2484"));
        std::fs::write(&marker, "10de:2484 and more").unwrap();
        assert!(!ran_out_before(&marker, "10de:2484"));
        std::fs::remove_file(&marker).unwrap();
        std::fs::create_dir(&marker).unwrap();
        assert!(!ran_out_before(&marker, "10de:2484"));
        std::fs::remove_dir(&marker).unwrap();
    }

    #[test]
    fn the_engines_refused_allocation_comes_back_unchanged() {
        let _turn = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the fake has the signature of the command it stands in for.
        unsafe { H_ALLOCATE_MEMORY.set(fake_allocate_memory as *const c_void) };
        for rc in [VK_SUCCESS, VK_ERROR_OUT_OF_DEVICE_MEMORY] {
            FAKE_ALLOCATE_RC.store(i64::from(rc), Relaxed);
            let got = allocate_memory(std::ptr::null_mut(), std::ptr::null(), std::ptr::null(), std::ptr::null_mut());
            assert_eq!(got, rc);
        }
    }

    #[test]
    fn video_memory_is_the_largest_device_local_heap_and_not_the_bar_window() {
        // NVIDIA without resizable BAR: VRAM, system memory, the 256 MiB window.
        let mut raw: MemoryProperties = [0; 520];
        let base = raw.as_mut_ptr() as *mut c_void;
        wr::<u32>(base, 0, 4);
        for (i, heap) in [0u32, 1, 2, 0].into_iter().enumerate() {
            wr::<u32>(base, 4 + i * 8 + 4, heap);
        }
        wr::<u32>(base, 260, 3);
        for (i, (size, flags)) in [(8u64 << 30, 1u32), (32 << 30, 0), (256 << 20, 1)].into_iter().enumerate() {
            wr::<u64>(base, 264 + i * 16, size);
            wr::<u32>(base, 264 + i * 16 + 8, flags);
        }
        assert_eq!(largest_device_local_heap(&raw), Some((0, 8 << 30)));
        assert_eq!(video_memory_types(&raw), 0b1001);
    }

    #[test]
    fn bc_replaces_etc2_only_and_keeps_srgb() {
        let subs: Vec<u32> = (147..=156).map(|f| etc_format_on(f, true).unwrap().1).collect();
        assert_eq!(subs, [131, 132, 133, 134, 137, 138, 70, 71, 77, 78]);
        assert_eq!(etc_format_on(147, false).unwrap().1, 37);
    }

    #[test]
    fn a_bc_job_writes_whole_blocks_in_bands_like_one_pass() {
        let (w, h, layers): (usize, usize, usize) = (514, 262, 2);
        let blocks = w.div_ceil(4) * h.div_ceil(4) * layers;
        let mut seed = 0x9e37_79b9_u32;
        let src: Vec<u8> = (0..blocks * 16)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 24) as u8
            })
            .collect();
        let mut banded = vec![0u8; blocks * 16];
        let mut job = job_for(w, h, layers, &mut banded);
        job.bc = true;
        assert_eq!(job.out_layout().0 * layers, banded.len());
        run_job(&job, &src).unwrap();
        let mut single = vec![0u8; blocks * 16];
        let per_layer = single.len() / layers;
        for (layer, out) in single.chunks_mut(per_layer).enumerate() {
            let surface = Surface {
                data: &src[layer * job.layer_stride..],
                row_blocks: job.row_blocks,
                rows_of_blocks: job.rows_of_blocks,
            };
            etc_decode::transcode_region(EtcFormat::Rgba8, &surface, w, h, out).unwrap();
        }
        assert!(banded == single);
    }

    #[test]
    fn image_bytes_count_blocks_for_bc_and_texels_for_rgba() {
        // 256x256 with 9 mips: RGBA8 is 4 bytes a texel; BC3 one byte, and
        // the 2x2 and 1x1 mips still take a whole block each.
        let (bc, rgba) = image_bytes(EtcFormat::Rgba8, true, [256, 256, 1], 9, 1);
        let texels: u64 = (0..9).map(|l| (256u64 >> l) * (256u64 >> l)).sum();
        assert_eq!(rgba, texels * 4);
        let blocks: u64 = (0..9).map(|l| ((256u64 >> l).div_ceil(4)).pow(2)).sum();
        assert_eq!(bc, blocks * 16);
        assert_eq!(image_bytes(EtcFormat::Rgb8, false, [64, 64, 1], 1, 6), (64 * 64 * 4 * 6, 64 * 64 * 4 * 6));
    }

    #[test]
    fn features2_first_in_the_chain_is_copied_and_the_original_left_alone() {
        let mut f2 = vec![0u64; 30];
        word(&mut f2, 0, ST_PHYSICAL_DEVICE_FEATURES_2);
        word(&mut f2, 16 + FEATURE_ETC2 * 4, 1);
        let mut info = [0u64; 9];
        info[1] = f2.as_ptr() as u64;
        let original = info.as_ptr() as *const c_void;
        let stripped = strip_with(true, false, original).expect("stripped");
        assert_eq!(word_at(&f2, 16 + FEATURE_ETC2 * 4), 1, "no write to the caller's structure");
        let given = stripped.as_ptr(original);
        assert_ne!(given, original);
        let copied_head: *const c_void = rd(given, 8);
        assert_eq!(rd::<u32>(copied_head, 16 + FEATURE_ETC2 * 4), 0);
        assert!(strip_with(false, false, original).is_none(), "nothing is stripped when not emulating");
    }

    // The hooks keep their host function in process-wide statics, so the tests
    // that install one take turns.
    static TEST_LOCK: Mutex<()> = Mutex::new(());
    static FAKE_CREATE_CALLS: AtomicUsize = AtomicUsize::new(0);

    extern "C" fn fake_create_image(_: *mut c_void, _: *const c_void, _: *const c_void, _: *mut u64) -> i32 {
        FAKE_CREATE_CALLS.fetch_add(1, Relaxed);
        VK_SUCCESS
    }

    #[test]
    fn an_etc_image_on_an_emulating_device_without_state_is_refused_not_forwarded() {
        let _turn = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the fake has the signature of the command it stands in for.
        unsafe { H_CREATE_IMAGE.set(fake_create_image as *const c_void) };
        let mut create = [0u64; 11];
        word(&mut create, 24, 147);
        word(&mut create, 40, 1);
        let info = create.as_ptr() as *const c_void;
        let (emulating_device, native_device) = (0x6001usize as *mut c_void, 0x6002usize as *mut c_void);
        emulating().push(emulating_device as usize);
        let unhandled_before = glcount::ETC_UNHANDLED.load(Relaxed);
        let calls_before = FAKE_CREATE_CALLS.load(Relaxed);

        let mut out = 0u64;
        let rc = create_image(emulating_device, info, std::ptr::null(), &mut out);
        assert_eq!(rc, VK_ERROR_FORMAT_NOT_SUPPORTED);
        assert_eq!(FAKE_CREATE_CALLS.load(Relaxed), calls_before, "the driver was never asked");
        assert_eq!(glcount::ETC_UNHANDLED.load(Relaxed), unhandled_before + 1);

        let rc = create_image(native_device, info, std::ptr::null(), &mut out);
        assert_eq!(rc, VK_SUCCESS);
        assert_eq!(FAKE_CREATE_CALLS.load(Relaxed), calls_before + 1, "a native device is passed straight through");
        emulating().retain(|&d| d != emulating_device as usize);
    }

    #[test]
    fn device_level_hooks_are_installed_only_on_an_emulating_device() {
        let host = 0x10usize as *mut c_void;
        let (emulating_device, native_device) = (0x7001usize as *mut c_void, 0x7002usize as *mut c_void);
        emulating().push(emulating_device as usize);
        // SAFETY: nothing here calls `host`.
        let hook = |name: &[u8], device| unsafe { hook(name, host, device) };
        for name in [
            &b"vkGetDeviceImageMemoryRequirements"[..],
            b"vkGetDeviceImageMemoryRequirementsKHR",
            b"vkGetDeviceImageSparseMemoryRequirements",
            b"vkResetCommandPool",
            b"vkAllocateMemory",
        ] {
            assert!(hook(name, native_device).is_none(), "{}", String::from_utf8_lossy(name));
            assert!(hook(name, emulating_device).is_some(), "{}", String::from_utf8_lossy(name));
            assert!(hook(name, std::ptr::null_mut()).is_some(), "instance-level lookups stay hooked");
        }
        assert!(hook(b"vkNotAnEtcCall", emulating_device).is_none());
        emulating().retain(|&d| d != emulating_device as usize);
    }

    #[test]
    fn a_mapped_copy_matches_the_source_at_every_alignment() {
        let data: Vec<u8> = (0..4096u32).map(|i| (i * 31 % 251) as u8).collect();
        let mapped = RwLock::new(HashMap::from([(1u64, (data.as_ptr() as usize, 0u64, WHOLE_SIZE))]));
        let mut out = Vec::new();
        for offset in 0..32 {
            for len in [0, 1, 15, 16, 63, 64, 65, 127, 1000, 4000] {
                copy_source_bytes(&mapped, 1, offset as u64, len, &mut out).unwrap();
                assert_eq!(out, data[offset..offset + len], "offset {offset} len {len}");
            }
        }
    }

    #[test]
    fn hashing_notices_a_single_changed_byte() {
        let mut data = vec![7u8; 4099];
        let before = hash(&data);
        data[4098] = 8;
        assert_ne!(before, hash(&data));
        data[4098] = 7;
        data[0] = 6;
        assert_ne!(before, hash(&data));
    }

    #[test]
    fn staging_memory_type_prefers_host_cached_over_uncached_wc_and_device_local() {
        let radv_polaris = [
            MEMORY_DEVICE_LOCAL,
            MEMORY_DEVICE_LOCAL,
            MEMORY_HOST_VISIBLE | MEMORY_HOST_COHERENT,
            MEMORY_DEVICE_LOCAL | MEMORY_HOST_VISIBLE | MEMORY_HOST_COHERENT,
            MEMORY_DEVICE_LOCAL | MEMORY_HOST_VISIBLE | MEMORY_HOST_COHERENT,
            MEMORY_HOST_VISIBLE | MEMORY_HOST_COHERENT | MEMORY_HOST_CACHED,
            MEMORY_HOST_VISIBLE | MEMORY_HOST_COHERENT | MEMORY_HOST_CACHED,
        ];
        assert_eq!(select_staging_memory_type(&radv_polaris, 0b111_1111), Some(5));
        assert_eq!(select_staging_memory_type(&radv_polaris, 0b101_1111), Some(6));
        assert_eq!(select_staging_memory_type(&radv_polaris, 0b001_1111), Some(2));
        assert_eq!(select_staging_memory_type(&radv_polaris, 0b001_1000), Some(3));
        assert_eq!(select_staging_memory_type(&radv_polaris, 0b000_0011), None);
    }

    #[test]
    fn parallel_run_job_matches_single_threaded_decode() {
        let w = 256usize;
        let h = 256usize;
        let blocks = (w / 4) * (h / 4);
        let mut src = vec![0u8; blocks * 16];
        for (i, b) in src.iter_mut().enumerate() {
            *b = ((i * 73) ^ (i >> 3)) as u8;
        }
        let mut expected = vec![0u8; w * h * 4];
        let surface = Surface { data: &src, row_blocks: w / 4, rows_of_blocks: h / 4 };
        etc_decode::decode_region(EtcFormat::Rgba8, &surface, w, h, &mut expected).unwrap();

        let mut actual = vec![0u8; w * h * 4];
        let job = Job {
            format: EtcFormat::Rgba8,
            bc: false,
            row_blocks: w / 4,
            rows_of_blocks: h / 4,
            layer_stride: src.len(),
            layers: 1,
            width: w,
            height: h,
            dst: actual.as_mut_ptr() as usize,
            dst_len: actual.len(),
        };
        run_job(&job, &src).unwrap();
        assert_eq!(actual, expected);
    }
}
