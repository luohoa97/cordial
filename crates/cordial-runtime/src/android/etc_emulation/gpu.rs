//! Vulkan compute-shader ETC2/EAC decoder and BC1/BC3 transcoder.
//!
//! Runs buffer-to-buffer transcoding directly on the GPU inside the engine's
//! upload command buffer, before `vkCmdCopyBufferToImage`, eliminating CPU
//! readback from write-combined staging memory and submit-time re-hashing.
//! Any command buffer, source buffer, or region that cannot use compute
//! seamlessly falls back to the CPU path.

use super::copy::BufferImageCopy;
use super::{
    bc_format, state, trace, CmdState, Dev, EmuImage, CONVERTED_TEXELS, LIVE_CMDS, MEMORY_DEVICE_LOCAL,
    ST_BUFFER_CREATE_INFO, ST_MEMORY_ALLOCATE_INFO, VK_SUCCESS, WHOLE_SIZE,
};
use crate::android::etc_decode::EtcFormat;
use crate::android::glcount;
use crate::ffi_util::fn_from_address;
use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Arc, Mutex, OnceLock};

static SPIRV_BYTES: &[u8] = include_bytes!("etc_transcode.spv");

pub(super) const BUFFER_USAGE_STORAGE_BUFFER: u32 = 0x20;
const BUFFER_USAGE_TRANSFER_SRC: u32 = 0x1;

const VK_QUEUE_COMPUTE_BIT: u32 = 0x2;
const VK_PIPELINE_BIND_POINT_COMPUTE: u32 = 1;
const VK_SHADER_STAGE_COMPUTE_BIT: u32 = 0x20;
const VK_DESCRIPTOR_TYPE_STORAGE_BUFFER: u32 = 7;

const VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT: u32 = 0x0800;
const VK_PIPELINE_STAGE_TRANSFER_BIT: u32 = 0x1000;
const VK_PIPELINE_STAGE_HOST_BIT: u32 = 0x4000;

const VK_ACCESS_SHADER_READ_BIT: u32 = 0x0020;
const VK_ACCESS_SHADER_WRITE_BIT: u32 = 0x0040;
const VK_ACCESS_TRANSFER_READ_BIT: u32 = 0x0800;
const VK_ACCESS_TRANSFER_WRITE_BIT: u32 = 0x1000;
const VK_ACCESS_HOST_WRITE_BIT: u32 = 0x4000;

const ST_SHADER_MODULE_CREATE_INFO: u32 = 16;
const ST_PIPELINE_SHADER_STAGE_CREATE_INFO: u32 = 18;
const ST_COMPUTE_PIPELINE_CREATE_INFO: u32 = 29;
const ST_PIPELINE_LAYOUT_CREATE_INFO: u32 = 30;
const ST_DESCRIPTOR_SET_LAYOUT_CREATE_INFO: u32 = 32;
const ST_DESCRIPTOR_POOL_CREATE_INFO: u32 = 33;
const ST_DESCRIPTOR_SET_ALLOCATE_INFO: u32 = 34;
const ST_WRITE_DESCRIPTOR_SET: u32 = 35;
const ST_BUFFER_MEMORY_BARRIER: u32 = 44;

const VK_QUEUE_FAMILY_IGNORED: u32 = u32::MAX;

/// Guaranteed minimum `maxStorageBufferRange` across all Vulkan 1.0 devices.
/// Buffers larger than this fall back to the CPU path instead of risking an
/// out-of-range `VK_WHOLE_SIZE` storage descriptor.
const MAX_SAFE_STORAGE_RANGE: u64 = 128 << 20;

const GPU_SCRATCH_CHUNK: u64 = 2 << 20;
const GPU_SCRATCH_ALIGN: u64 = 16;
const MAX_POOLED_GPU_SCRATCH_BYTES: u64 = 16 << 20;
const MAX_POOLED_GPU_CHUNK_BYTES: u64 = 8 << 20;
const DESC_POOL_MAX_SETS: u32 = 64;
const MAX_POOLED_DESC_POOLS: usize = 16;

pub(super) static GPU_TEXELS: AtomicU64 = AtomicU64::new(0);
static LOGGED_FIRST_DISPATCH: AtomicBool = AtomicBool::new(false);

pub(super) fn disabled() -> bool {
    static OFF: OnceLock<bool> = OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("CORDIAL_NO_GPU_ETC_COMPUTE").is_some_and(|v| v != "0"))
}

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct PushParams {
    pub(super) src_offset_words: u32,
    pub(super) dst_offset_words: u32,
    pub(super) row_blocks: u32,
    pub(super) bw: u32,
    pub(super) bh: u32,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) src_layer_words: u32,
    pub(super) dst_layer_words: u32,
    pub(super) layers: u32,
    pub(super) mode: u32,
    pub(super) _pad: u32,
}

#[repr(C)]
struct DescriptorSetLayoutBinding {
    binding: u32,
    descriptor_type: u32,
    descriptor_count: u32,
    stage_flags: u32,
    immutable_samplers: *const c_void,
}

#[repr(C)]
struct PushConstantRange {
    stage_flags: u32,
    offset: u32,
    size: u32,
}

#[repr(C)]
struct DescriptorPoolSize {
    descriptor_type: u32,
    descriptor_count: u32,
}

#[repr(C)]
struct DescriptorBufferInfo {
    buffer: u64,
    offset: u64,
    range: u64,
}

#[repr(C)]
struct WriteDescriptorSet {
    s_type: u32,
    _pad0: u32,
    p_next: *const c_void,
    dst_set: u64,
    dst_binding: u32,
    dst_array_element: u32,
    descriptor_count: u32,
    descriptor_type: u32,
    p_image_info: *const c_void,
    p_buffer_info: *const DescriptorBufferInfo,
    p_texel_buffer_view: *const c_void,
}

#[repr(C)]
struct BufferMemoryBarrier {
    s_type: u32,
    _pad0: u32,
    p_next: *const c_void,
    src_access_mask: u32,
    dst_access_mask: u32,
    src_queue_family_index: u32,
    dst_queue_family_index: u32,
    buffer: u64,
    offset: u64,
    size: u64,
}

pub(super) struct GpuChunk {
    buffer: u64,
    memory: u64,
    size: u64,
    used: u64,
}

#[derive(Default)]
pub(super) struct GpuCmdState {
    chunks: Vec<GpuChunk>,
    desc_pools: Vec<u64>,
    sets: HashMap<(u64, u64), u64>,
}

type CreateShaderModuleFn = extern "C" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
type DestroyHandleFn = extern "C" fn(usize, u64, *const c_void);
type CreateHandleFn = extern "C" fn(usize, *const c_void, *const c_void, *mut u64) -> i32;
type CreateComputePipelinesFn = extern "C" fn(usize, u64, u32, *const c_void, *const c_void, *mut u64) -> i32;
type ResetDescPoolFn = extern "C" fn(usize, u64, u32) -> i32;
type AllocDescSetsFn = extern "C" fn(usize, *const c_void, *mut u64) -> i32;
type UpdateDescSetsFn = extern "C" fn(usize, u32, *const WriteDescriptorSet, u32, *const c_void);
type CmdBindPipelineFn = extern "C" fn(*mut c_void, u32, u64);
type CmdBindDescSetsFn = extern "C" fn(*mut c_void, u32, u64, u32, u32, *const u64, u32, *const u32);
type CmdPushConstantsFn = extern "C" fn(*mut c_void, u64, u32, u32, u32, *const c_void);
type CmdDispatchFn = extern "C" fn(*mut c_void, u32, u32, u32);
type CmdPipelineBarrierFn =
    extern "C" fn(*mut c_void, u32, u32, u32, u32, *const c_void, u32, *const BufferMemoryBarrier, u32, *const c_void);

pub(super) struct GpuTranscoder {
    compute_queue_families: u64,
    shader_module: u64,
    desc_layout: u64,
    pipeline_layout: u64,
    pipeline: u64,
    destroy_shader_module: DestroyHandleFn,
    destroy_desc_layout: DestroyHandleFn,
    destroy_pipeline_layout: DestroyHandleFn,
    destroy_pipeline: DestroyHandleFn,
    create_desc_pool: CreateHandleFn,
    destroy_desc_pool: DestroyHandleFn,
    reset_desc_pool: ResetDescPoolFn,
    alloc_desc_sets: AllocDescSetsFn,
    update_desc_sets: UpdateDescSetsFn,
    cmd_bind_pipeline: CmdBindPipelineFn,
    cmd_bind_desc_sets: CmdBindDescSetsFn,
    cmd_push_constants: CmdPushConstantsFn,
    cmd_dispatch: CmdDispatchFn,
    cmd_pipeline_barrier: CmdPipelineBarrierFn,
    scratch_pool: Mutex<Vec<GpuChunk>>,
    desc_pool_cache: Mutex<Vec<u64>>,
}

pub(super) fn shader_mode(format: EtcFormat, bc: bool) -> Option<u32> {
    Some(match (format, bc) {
        (EtcFormat::Rgb8, false) => 0,
        (EtcFormat::Rgb8A1, false) => 1,
        (EtcFormat::Rgba8, false) => 2,
        (EtcFormat::R11, false) => 3,
        (EtcFormat::R11Signed, false) => 4,
        (EtcFormat::Rg11, false) => 5,
        (EtcFormat::Rg11Signed, false) => 6,
        (EtcFormat::Rgb8, true) => 7,
        (EtcFormat::Rgb8A1, true) => 8,
        (EtcFormat::Rgba8, true) => 9,
        _ => return None,
    })
}

#[cfg(test)]
pub(super) fn spirv_bytes() -> &'static [u8] {
    SPIRV_BYTES
}

fn spirv_words() -> Vec<u32> {
    SPIRV_BYTES.as_chunks::<4>().0.iter().map(|&c| u32::from_le_bytes(c)).collect()
}

fn compute_queue_families(pd: *mut c_void) -> u64 {
    // SAFETY: the specification's signature for this name.
    let f: Option<extern "C" fn(*mut c_void, *mut u32, *mut c_void)> = unsafe {
        fn_from_address(super::super::vulkan::host_instance_proc(c"vkGetPhysicalDeviceQueueFamilyProperties"))
    };
    let Some(f) = f else {
        return 0;
    };
    let mut count = 0u32;
    f(pd, &mut count, std::ptr::null_mut());
    if count == 0 {
        return 0;
    }
    let count = count.min(64) as usize;
    let mut props = vec![[0u32; 6]; count];
    let mut n = count as u32;
    f(pd, &mut n, props.as_mut_ptr() as *mut c_void);
    let mut mask = 0u64;
    for (i, p) in props.iter().take(n as usize).enumerate() {
        if p[0] & VK_QUEUE_COMPUTE_BIT != 0 {
            mask |= 1u64 << i;
        }
    }
    mask
}

pub(super) fn select_device_local_memory_type(memory_types: &[u32], type_bits: u32) -> Option<u32> {
    let pick = |require: u32| {
        memory_types
            .iter()
            .enumerate()
            .find(|&(i, &f)| i < 32 && (type_bits & (1u32 << i)) != 0 && (f & require) == require)
            .map(|(i, _)| i as u32)
    };
    pick(MEMORY_DEVICE_LOCAL).or_else(|| pick(0))
}

impl GpuTranscoder {
    pub(super) fn new(
        pd: *mut c_void,
        device: usize,
        gdpa: extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    ) -> Option<Self> {
        if disabled() {
            return None;
        }
        let families = compute_queue_families(pd);
        Self::new_with_families(families, device, gdpa)
    }

    pub(super) fn new_with_families(
        compute_queue_families: u64,
        device: usize,
        gdpa: extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    ) -> Option<Self> {
        if compute_queue_families == 0 {
            return None;
        }
        let dev_ptr = device as *mut c_void;
        let get = |n: &CStr| gdpa(dev_ptr, n.as_ptr());

        // SAFETY: each symbol is resolved with the exact Vulkan 1.0 C signature.
        let (
            create_shader_module,
            destroy_shader_module,
            create_desc_layout,
            destroy_desc_layout,
            create_pipeline_layout,
            destroy_pipeline_layout,
            create_compute_pipelines,
            destroy_pipeline,
            create_desc_pool,
            destroy_desc_pool,
            reset_desc_pool,
            alloc_desc_sets,
            update_desc_sets,
            cmd_bind_pipeline,
            cmd_bind_desc_sets,
            cmd_push_constants,
            cmd_dispatch,
            cmd_pipeline_barrier,
        ) = unsafe {
            (
                fn_from_address::<CreateShaderModuleFn>(get(c"vkCreateShaderModule"))?,
                fn_from_address::<DestroyHandleFn>(get(c"vkDestroyShaderModule"))?,
                fn_from_address::<CreateHandleFn>(get(c"vkCreateDescriptorSetLayout"))?,
                fn_from_address::<DestroyHandleFn>(get(c"vkDestroyDescriptorSetLayout"))?,
                fn_from_address::<CreateHandleFn>(get(c"vkCreatePipelineLayout"))?,
                fn_from_address::<DestroyHandleFn>(get(c"vkDestroyPipelineLayout"))?,
                fn_from_address::<CreateComputePipelinesFn>(get(c"vkCreateComputePipelines"))?,
                fn_from_address::<DestroyHandleFn>(get(c"vkDestroyPipeline"))?,
                fn_from_address::<CreateHandleFn>(get(c"vkCreateDescriptorPool"))?,
                fn_from_address::<DestroyHandleFn>(get(c"vkDestroyDescriptorPool"))?,
                fn_from_address::<ResetDescPoolFn>(get(c"vkResetDescriptorPool"))?,
                fn_from_address::<AllocDescSetsFn>(get(c"vkAllocateDescriptorSets"))?,
                fn_from_address::<UpdateDescSetsFn>(get(c"vkUpdateDescriptorSets"))?,
                fn_from_address::<CmdBindPipelineFn>(get(c"vkCmdBindPipeline"))?,
                fn_from_address::<CmdBindDescSetsFn>(get(c"vkCmdBindDescriptorSets"))?,
                fn_from_address::<CmdPushConstantsFn>(get(c"vkCmdPushConstants"))?,
                fn_from_address::<CmdDispatchFn>(get(c"vkCmdDispatch"))?,
                fn_from_address::<CmdPipelineBarrierFn>(get(c"vkCmdPipelineBarrier"))?,
            )
        };

        let words = spirv_words();
        if words.is_empty() || !SPIRV_BYTES.len().is_multiple_of(4) {
            return None;
        }
        let mut smci = [0u64; 5]; // 40 bytes, 8-byte aligned
        smci[0] = u64::from(ST_SHADER_MODULE_CREATE_INFO);
        smci[3] = (words.len() * 4) as u64;
        smci[4] = words.as_ptr() as u64;
        let mut shader_module = 0u64;
        let rc = create_shader_module(device, smci.as_ptr() as *const c_void, std::ptr::null(), &mut shader_module);
        if rc != VK_SUCCESS {
            trace(format_args!("gpu-etc: vkCreateShaderModule failed rc={rc}"));
            return None;
        }

        let bindings = [
            DescriptorSetLayoutBinding {
                binding: 0,
                descriptor_type: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                descriptor_count: 1,
                stage_flags: VK_SHADER_STAGE_COMPUTE_BIT,
                immutable_samplers: std::ptr::null(),
            },
            DescriptorSetLayoutBinding {
                binding: 1,
                descriptor_type: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                descriptor_count: 1,
                stage_flags: VK_SHADER_STAGE_COMPUTE_BIT,
                immutable_samplers: std::ptr::null(),
            },
        ];
        let mut dslci = [0u64; 4]; // 32 bytes
        dslci[0] = u64::from(ST_DESCRIPTOR_SET_LAYOUT_CREATE_INFO);
        dslci[2] = u64::from(bindings.len() as u32) << 32; // flags=0, bindingCount=2
        dslci[3] = bindings.as_ptr() as u64;
        let mut desc_layout = 0u64;
        let rc = create_desc_layout(device, dslci.as_ptr() as *const c_void, std::ptr::null(), &mut desc_layout);
        if rc != VK_SUCCESS {
            destroy_shader_module(device, shader_module, std::ptr::null());
            trace(format_args!("gpu-etc: vkCreateDescriptorSetLayout failed rc={rc}"));
            return None;
        }

        let pc_range = PushConstantRange {
            stage_flags: VK_SHADER_STAGE_COMPUTE_BIT,
            offset: 0,
            size: std::mem::size_of::<PushParams>() as u32,
        };
        let mut plci = [0u64; 6]; // 48 bytes
        plci[0] = u64::from(ST_PIPELINE_LAYOUT_CREATE_INFO);
        plci[2] = 1u64 << 32; // flags=0, setLayoutCount=1
        plci[3] = (&raw const desc_layout) as u64;
        plci[4] = 1u64; // pushConstantRangeCount=1
        plci[5] = (&raw const pc_range) as u64;
        let mut pipeline_layout = 0u64;
        let rc = create_pipeline_layout(device, plci.as_ptr() as *const c_void, std::ptr::null(), &mut pipeline_layout);
        if rc != VK_SUCCESS {
            destroy_desc_layout(device, desc_layout, std::ptr::null());
            destroy_shader_module(device, shader_module, std::ptr::null());
            trace(format_args!("gpu-etc: vkCreatePipelineLayout failed rc={rc}"));
            return None;
        }

        // VkComputePipelineCreateInfo (96 bytes, 8-byte aligned):
        //  0: sType (29), 8: pNext, 16: flags
        // 24: stage (VkPipelineShaderStageCreateInfo, 48 bytes):
        //     24: sType (18), 32: pNext, 40: flags=0 | stage=COMPUTE<<32,
        //     48: module, 56: pName ("main"), 64: pSpecializationInfo
        // 72: layout, 80: basePipelineHandle, 88: basePipelineIndex (-1)
        let mut cpci = [0u64; 12];
        cpci[0] = u64::from(ST_COMPUTE_PIPELINE_CREATE_INFO);
        cpci[3] = u64::from(ST_PIPELINE_SHADER_STAGE_CREATE_INFO);
        cpci[5] = u64::from(VK_SHADER_STAGE_COMPUTE_BIT) << 32;
        cpci[6] = shader_module;
        cpci[7] = c"main".as_ptr() as u64;
        cpci[9] = pipeline_layout;
        cpci[11] = u64::from((-1i32) as u32);
        let mut pipeline = 0u64;
        let rc =
            create_compute_pipelines(device, 0, 1, cpci.as_ptr() as *const c_void, std::ptr::null(), &mut pipeline);
        if rc != VK_SUCCESS {
            destroy_pipeline_layout(device, pipeline_layout, std::ptr::null());
            destroy_desc_layout(device, desc_layout, std::ptr::null());
            destroy_shader_module(device, shader_module, std::ptr::null());
            trace(format_args!("gpu-etc: vkCreateComputePipelines failed rc={rc}"));
            return None;
        }

        Some(Self {
            compute_queue_families,
            shader_module,
            desc_layout,
            pipeline_layout,
            pipeline,
            destroy_shader_module,
            destroy_desc_layout,
            destroy_pipeline_layout,
            destroy_pipeline,
            create_desc_pool,
            destroy_desc_pool,
            reset_desc_pool,
            alloc_desc_sets,
            update_desc_sets,
            cmd_bind_pipeline,
            cmd_bind_desc_sets,
            cmd_push_constants,
            cmd_dispatch,
            cmd_pipeline_barrier,
            scratch_pool: Mutex::new(Vec::new()),
            desc_pool_cache: Mutex::new(Vec::new()),
        })
    }

    pub(super) fn supports_family(&self, family: u32) -> bool {
        family < 64 && (self.compute_queue_families & (1u64 << family)) != 0
    }

    pub(super) fn destroy(&self, dev: &Dev) {
        let chunks = std::mem::take(&mut *self.scratch_pool.lock().unwrap_or_else(|e| e.into_inner()));
        for c in chunks {
            destroy_gpu_chunk(dev, c);
        }
        let pools = std::mem::take(&mut *self.desc_pool_cache.lock().unwrap_or_else(|e| e.into_inner()));
        for p in pools {
            (self.destroy_desc_pool)(dev.device, p, std::ptr::null());
        }
        (self.destroy_pipeline)(dev.device, self.pipeline, std::ptr::null());
        (self.destroy_pipeline_layout)(dev.device, self.pipeline_layout, std::ptr::null());
        (self.destroy_desc_layout)(dev.device, self.desc_layout, std::ptr::null());
        (self.destroy_shader_module)(dev.device, self.shader_module, std::ptr::null());
    }

    pub(super) fn destroy_cmd(&self, dev: &Dev, cmd: GpuCmdState) {
        for c in cmd.chunks {
            destroy_gpu_chunk(dev, c);
        }
        for p in cmd.desc_pools {
            (self.destroy_desc_pool)(dev.device, p, std::ptr::null());
        }
    }

    pub(super) fn release_cmd(&self, dev: &Dev, cmd: GpuCmdState) {
        if !cmd.chunks.is_empty() {
            let mut pool = self.scratch_pool.lock().unwrap_or_else(|e| e.into_inner());
            let mut pooled_bytes: u64 = pool.iter().map(|c| c.size).sum();
            for mut c in cmd.chunks {
                if c.size <= MAX_POOLED_GPU_CHUNK_BYTES && pooled_bytes + c.size <= MAX_POOLED_GPU_SCRATCH_BYTES {
                    pooled_bytes += c.size;
                    c.used = 0;
                    pool.push(c);
                } else {
                    destroy_gpu_chunk(dev, c);
                }
            }
        }
        if !cmd.desc_pools.is_empty() {
            let mut cache = self.desc_pool_cache.lock().unwrap_or_else(|e| e.into_inner());
            for p in cmd.desc_pools {
                if cache.len() < MAX_POOLED_DESC_POOLS && (self.reset_desc_pool)(dev.device, p, 0) == VK_SUCCESS {
                    cache.push(p);
                } else {
                    (self.destroy_desc_pool)(dev.device, p, std::ptr::null());
                }
            }
        }
    }

    fn alloc_scratch(&self, dev: &Dev, cmd: &mut GpuCmdState, len: u64) -> Result<(u64, u64), String> {
        if let Some(c) = cmd.chunks.last_mut() {
            let at = c.used.div_ceil(GPU_SCRATCH_ALIGN) * GPU_SCRATCH_ALIGN;
            if at + len <= c.size {
                c.used = at + len;
                return Ok((c.buffer, at));
            }
        }
        {
            let mut pool = self.scratch_pool.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(idx) = pool.iter().rposition(|c| c.size >= len) {
                let mut c = pool.swap_remove(idx);
                c.used = len;
                let buf = c.buffer;
                cmd.chunks.push(c);
                return Ok((buf, 0));
            }
        }
        let size = len.max(GPU_SCRATCH_CHUNK);
        if size > MAX_SAFE_STORAGE_RANGE {
            return Err(format!("gpu scratch {size} exceeds safe storage range"));
        }
        let mut bci = [0u64; 7]; // 56 bytes
        bci[0] = u64::from(ST_BUFFER_CREATE_INFO);
        bci[3] = size;
        bci[4] = u64::from(BUFFER_USAGE_TRANSFER_SRC | BUFFER_USAGE_STORAGE_BUFFER);
        let mut buffer = 0u64;
        let rc = (dev.create_buffer)(dev.device, bci.as_ptr() as *const c_void, std::ptr::null(), &mut buffer);
        if rc != VK_SUCCESS {
            return Err(format!("gpu scratch vkCreateBuffer({size}) rc={rc}"));
        }
        let mut req = [0u64; 3];
        (dev.buffer_requirements)(dev.device, buffer, &mut req);
        let bits = req[2] as u32;
        let Some(type_index) = select_device_local_memory_type(&dev.memory_types, bits) else {
            (dev.destroy_buffer)(dev.device, buffer, std::ptr::null());
            return Err("no memory type for gpu scratch".into());
        };
        let mut mai = [0u64; 4]; // 32 bytes
        mai[0] = u64::from(ST_MEMORY_ALLOCATE_INFO);
        mai[2] = req[0];
        mai[3] = u64::from(type_index);
        let mut memory = 0u64;
        let rc = (dev.allocate_memory)(dev.device, mai.as_ptr() as *const c_void, std::ptr::null(), &mut memory);
        if rc != VK_SUCCESS {
            (dev.destroy_buffer)(dev.device, buffer, std::ptr::null());
            return Err(format!("gpu scratch vkAllocateMemory({}) rc={rc}", req[0]));
        }
        let rc_bind = (dev.bind_buffer_memory)(dev.device, buffer, memory, 0);
        if rc_bind != VK_SUCCESS {
            (dev.destroy_buffer)(dev.device, buffer, std::ptr::null());
            (dev.free_memory)(dev.device, memory, std::ptr::null());
            return Err(format!("gpu scratch vkBindBufferMemory rc={rc_bind}"));
        }
        cmd.chunks.push(GpuChunk { buffer, memory, size, used: len });
        Ok((buffer, 0))
    }

    fn take_or_create_desc_pool(&self, device: usize) -> Result<u64, String> {
        if let Some(p) = self.desc_pool_cache.lock().unwrap_or_else(|e| e.into_inner()).pop() {
            return Ok(p);
        }
        let pool_size = DescriptorPoolSize {
            descriptor_type: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
            descriptor_count: DESC_POOL_MAX_SETS * 2,
        };
        let mut dpci = [0u64; 5]; // 40 bytes
        dpci[0] = u64::from(ST_DESCRIPTOR_POOL_CREATE_INFO);
        dpci[2] = u64::from(DESC_POOL_MAX_SETS) << 32; // flags=0, maxSets
        dpci[3] = 1u64; // poolSizeCount=1
        dpci[4] = (&raw const pool_size) as u64;
        let mut pool = 0u64;
        let rc = (self.create_desc_pool)(device, dpci.as_ptr() as *const c_void, std::ptr::null(), &mut pool);
        if rc != VK_SUCCESS {
            return Err(format!("vkCreateDescriptorPool rc={rc}"));
        }
        Ok(pool)
    }

    fn alloc_set_from(&self, device: usize, pool: u64) -> Option<u64> {
        let mut ai = [0u64; 5]; // 40 bytes
        ai[0] = u64::from(ST_DESCRIPTOR_SET_ALLOCATE_INFO);
        ai[2] = pool;
        ai[3] = 1u64; // descriptorSetCount=1
        ai[4] = (&raw const self.desc_layout) as u64;
        let mut set = 0u64;
        let rc = (self.alloc_desc_sets)(device, ai.as_ptr() as *const c_void, &mut set);
        (rc == VK_SUCCESS).then_some(set)
    }

    pub(super) fn get_or_create_set(
        &self,
        device: usize,
        cmd: &mut GpuCmdState,
        src_buffer: u64,
        dst_buffer: u64,
    ) -> Result<u64, String> {
        if let Some(&set) = cmd.sets.get(&(src_buffer, dst_buffer)) {
            return Ok(set);
        }
        let set = if let Some(&pool) = cmd.desc_pools.last()
            && let Some(set) = self.alloc_set_from(device, pool)
        {
            set
        } else {
            let pool = self.take_or_create_desc_pool(device)?;
            cmd.desc_pools.push(pool);
            self.alloc_set_from(device, pool)
                .ok_or_else(|| "vkAllocateDescriptorSets failed on fresh pool".to_string())?
        };

        let src_info = DescriptorBufferInfo { buffer: src_buffer, offset: 0, range: WHOLE_SIZE };
        let dst_info = DescriptorBufferInfo { buffer: dst_buffer, offset: 0, range: WHOLE_SIZE };
        let writes = [
            WriteDescriptorSet {
                s_type: ST_WRITE_DESCRIPTOR_SET,
                _pad0: 0,
                p_next: std::ptr::null(),
                dst_set: set,
                dst_binding: 0,
                dst_array_element: 0,
                descriptor_count: 1,
                descriptor_type: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                p_image_info: std::ptr::null(),
                p_buffer_info: &src_info,
                p_texel_buffer_view: std::ptr::null(),
            },
            WriteDescriptorSet {
                s_type: ST_WRITE_DESCRIPTOR_SET,
                _pad0: 0,
                p_next: std::ptr::null(),
                dst_set: set,
                dst_binding: 1,
                dst_array_element: 0,
                descriptor_count: 1,
                descriptor_type: VK_DESCRIPTOR_TYPE_STORAGE_BUFFER,
                p_image_info: std::ptr::null(),
                p_buffer_info: &dst_info,
                p_texel_buffer_view: std::ptr::null(),
            },
        ];
        (self.update_desc_sets)(device, writes.len() as u32, writes.as_ptr(), 0, std::ptr::null());
        cmd.sets.insert((src_buffer, dst_buffer), set);
        Ok(set)
    }

    /// Record a direct buffer -> buffer compute dispatch without any image copy.
    /// Used by the Vulkan integration test to verify all 10 shader modes against
    /// the CPU reference on real GPU hardware.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn record_raw_dispatch(
        &self,
        device: usize,
        cmd: *mut c_void,
        cmd_state: &mut GpuCmdState,
        src_buffer: u64,
        dst_buffer: u64,
        params: &PushParams,
    ) -> Result<(), String> {
        let set = self.get_or_create_set(device, cmd_state, src_buffer, dst_buffer)?;
        let pre = BufferMemoryBarrier {
            s_type: ST_BUFFER_MEMORY_BARRIER,
            _pad0: 0,
            p_next: std::ptr::null(),
            src_access_mask: VK_ACCESS_HOST_WRITE_BIT | VK_ACCESS_TRANSFER_WRITE_BIT,
            dst_access_mask: VK_ACCESS_SHADER_READ_BIT,
            src_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
            dst_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
            buffer: src_buffer,
            offset: 0,
            size: WHOLE_SIZE,
        };
        (self.cmd_pipeline_barrier)(
            cmd,
            VK_PIPELINE_STAGE_HOST_BIT | VK_PIPELINE_STAGE_TRANSFER_BIT,
            VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
            0,
            0,
            std::ptr::null(),
            1,
            &pre,
            0,
            std::ptr::null(),
        );
        (self.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, self.pipeline);
        (self.cmd_bind_desc_sets)(
            cmd,
            VK_PIPELINE_BIND_POINT_COMPUTE,
            self.pipeline_layout,
            0,
            1,
            &set,
            0,
            std::ptr::null(),
        );
        (self.cmd_push_constants)(
            cmd,
            self.pipeline_layout,
            VK_SHADER_STAGE_COMPUTE_BIT,
            0,
            std::mem::size_of::<PushParams>() as u32,
            params as *const PushParams as *const c_void,
        );
        (self.cmd_dispatch)(cmd, params.bw.div_ceil(8), params.bh.div_ceil(8), params.layers);
        let post = BufferMemoryBarrier {
            s_type: ST_BUFFER_MEMORY_BARRIER,
            _pad0: 0,
            p_next: std::ptr::null(),
            src_access_mask: VK_ACCESS_SHADER_WRITE_BIT,
            dst_access_mask: VK_ACCESS_TRANSFER_READ_BIT | VK_ACCESS_HOST_WRITE_BIT | 0x2000, // HOST_READ
            src_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
            dst_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
            buffer: dst_buffer,
            offset: 0,
            size: WHOLE_SIZE,
        };
        (self.cmd_pipeline_barrier)(
            cmd,
            VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
            VK_PIPELINE_STAGE_TRANSFER_BIT | VK_PIPELINE_STAGE_HOST_BIT,
            0,
            0,
            std::ptr::null(),
            1,
            &post,
            0,
            std::ptr::null(),
        );
        Ok(())
    }
}

fn destroy_gpu_chunk(dev: &Dev, c: GpuChunk) {
    (dev.destroy_buffer)(dev.device, c.buffer, std::ptr::null());
    (dev.free_memory)(dev.device, c.memory, std::ptr::null());
}

struct PlannedRegion {
    idx: usize,
    scratch_buffer: u64,
    scratch_offset: u64,
    dst_len: u64,
    src_offset: u64,
    src_len: u64,
    params: PushParams,
    out_copy: BufferImageCopy,
    texels: u64,
}

pub(super) fn plan_region(
    emu: EmuImage,
    region: &BufferImageCopy,
    src_buf_size: u64,
) -> Option<(PushParams, u64, u64, u64)> {
    let [w, h, d] = region.image_extent;
    if d != 1 || w == 0 || h == 0 {
        return None;
    }
    let bc = emu.bc && bc_format(emu.etc).is_some();
    let mode = shader_mode(emu.format, bc)?;
    // Modes 3 & 4 (EAC_R11/R11S -> R16) pack 2 texels per 32-bit word.
    if (mode == 3 || mode == 4) && (w & 1) != 0 {
        return None;
    }
    if !region.buffer_offset.is_multiple_of(4) || (region.buffer_offset >> 2) > u64::from(u32::MAX) {
        return None;
    }
    let row_texels = if region.buffer_row_length == 0 { w } else { region.buffer_row_length };
    let img_texels = if region.buffer_image_height == 0 { h } else { region.buffer_image_height };
    let row_blocks = row_texels.div_ceil(4);
    let rows_of_blocks = img_texels.div_ceil(4);
    let bw = w.div_ceil(4);
    let bh = h.div_ceil(4);
    let layers = region.layer_count.max(1);
    let block_bytes = emu.format.block_bytes() as u64;
    let src_layer_bytes = u64::from(row_blocks) * u64::from(rows_of_blocks) * block_bytes;
    let last_layer_bytes = (u64::from(bh.saturating_sub(1)) * u64::from(row_blocks) + u64::from(bw)) * block_bytes;
    let src_len = u64::from(layers - 1) * src_layer_bytes + last_layer_bytes;
    if region.buffer_offset.checked_add(src_len)? > src_buf_size {
        return None;
    }
    if !src_layer_bytes.is_multiple_of(4) || (src_layer_bytes >> 2) > u64::from(u32::MAX) {
        return None;
    }
    let dst_layer_bytes = if bc {
        u64::from(bw) * u64::from(bh) * block_bytes
    } else {
        u64::from(w) * u64::from(h) * emu.format.texel_bytes() as u64
    };
    if !dst_layer_bytes.is_multiple_of(4) || (dst_layer_bytes >> 2) > u64::from(u32::MAX) {
        return None;
    }
    let dst_len = dst_layer_bytes.checked_mul(u64::from(layers))?;
    if dst_len == 0 || dst_len > MAX_SAFE_STORAGE_RANGE {
        return None;
    }
    let params = PushParams {
        src_offset_words: (region.buffer_offset >> 2) as u32,
        dst_offset_words: 0, // filled once scratch slice is allocated
        row_blocks,
        bw,
        bh,
        width: w,
        height: h,
        src_layer_words: (src_layer_bytes >> 2) as u32,
        dst_layer_words: (dst_layer_bytes >> 2) as u32,
        layers,
        mode,
        _pad: 0,
    };
    let texels = u64::from(w) * u64::from(h) * u64::from(layers);
    Some((params, src_len, dst_len, texels))
}

/// Attempt to transcode eligible regions of a `vkCmdCopyBufferToImage(2)` call
/// on the GPU. Returns a boolean mask (length == `regions.len()`) marking which
/// regions were handled on the GPU; any `false` entry must fall back to CPU.
#[allow(clippy::too_many_arguments)]
pub(super) fn try_dispatch_regions(
    dev: &Dev,
    cmd: *mut c_void,
    src_buffer: u64,
    image: u64,
    emu: EmuImage,
    layout: i32,
    regions: &[BufferImageCopy],
    via: &str,
) -> Vec<bool> {
    let mut handled = vec![false; regions.len()];
    let Some(gpu) = dev.gpu.as_ref() else {
        return handled;
    };
    let st = state();
    let src_buf_size = match st.gpu_src_buffers.read().unwrap_or_else(|e| e.into_inner()).get(&src_buffer).copied() {
        Some(sz) if sz <= MAX_SAFE_STORAGE_RANGE => sz,
        _ => return handled,
    };
    let pool = st.cmd_pool.lock().unwrap_or_else(|e| e.into_inner()).get(&(cmd as usize)).copied();
    let family = pool.and_then(|p| st.pool_family.read().unwrap_or_else(|e| e.into_inner()).get(&p).copied());
    if !family.is_some_and(|f| gpu.supports_family(f)) {
        return handled;
    }

    let mut eligible = Vec::with_capacity(regions.len());
    for (idx, r) in regions.iter().enumerate() {
        if let Some((params, src_len, dst_len, texels)) = plan_region(emu, r, src_buf_size) {
            eligible.push((idx, params, src_len, dst_len, texels));
        }
    }
    if eligible.is_empty() {
        return handled;
    }

    let cmd_arc = {
        let mut cmds = st.cmds.lock().unwrap_or_else(|e| e.into_inner());
        Arc::clone(cmds.entry(cmd as usize).or_insert_with(|| {
            LIVE_CMDS.fetch_add(1, Relaxed);
            Arc::new(Mutex::new(CmdState::default()))
        }))
    };

    let mut planned: Vec<PlannedRegion> = Vec::with_capacity(eligible.len());
    let mut sets: Vec<u64> = Vec::with_capacity(eligible.len());
    {
        let mut cs = cmd_arc.lock().unwrap_or_else(|e| e.into_inner());
        for (idx, mut params, src_len, dst_len, texels) in eligible {
            let (scratch_buffer, scratch_offset) = match gpu.alloc_scratch(dev, &mut cs.gpu, dst_len) {
                Ok(alloc) => alloc,
                Err(e) => {
                    trace(format_args!("gpu-etc: {e}; falling back to CPU"));
                    continue;
                }
            };
            let set = match gpu.get_or_create_set(dev.device, &mut cs.gpu, src_buffer, scratch_buffer) {
                Ok(s) => s,
                Err(e) => {
                    trace(format_args!("gpu-etc: {e}; falling back to CPU"));
                    continue;
                }
            };
            params.dst_offset_words = (scratch_offset >> 2) as u32;
            let out_copy = BufferImageCopy {
                buffer_offset: scratch_offset,
                buffer_row_length: 0,
                buffer_image_height: 0,
                ..regions[idx]
            };
            planned.push(PlannedRegion {
                idx,
                scratch_buffer,
                scratch_offset,
                dst_len,
                src_offset: regions[idx].buffer_offset,
                src_len,
                params,
                out_copy,
                texels,
            });
            sets.push(set);
        }
    }
    if planned.is_empty() {
        return handled;
    }

    // One pre-barrier covering the span of `src_buffer` touched by this batch.
    let src_min = planned.iter().map(|p| p.src_offset).min().unwrap_or(0);
    let src_max = planned.iter().map(|p| p.src_offset + p.src_len).max().unwrap_or(0);
    let pre = BufferMemoryBarrier {
        s_type: ST_BUFFER_MEMORY_BARRIER,
        _pad0: 0,
        p_next: std::ptr::null(),
        src_access_mask: VK_ACCESS_HOST_WRITE_BIT | VK_ACCESS_TRANSFER_WRITE_BIT,
        dst_access_mask: VK_ACCESS_SHADER_READ_BIT,
        src_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
        dst_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
        buffer: src_buffer,
        offset: src_min,
        size: src_max - src_min,
    };
    (gpu.cmd_pipeline_barrier)(
        cmd,
        VK_PIPELINE_STAGE_HOST_BIT | VK_PIPELINE_STAGE_TRANSFER_BIT,
        VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
        0,
        0,
        std::ptr::null(),
        1,
        &pre,
        0,
        std::ptr::null(),
    );

    (gpu.cmd_bind_pipeline)(cmd, VK_PIPELINE_BIND_POINT_COMPUTE, gpu.pipeline);
    let mut last_set = 0u64;
    let mut post_barriers: Vec<BufferMemoryBarrier> = Vec::with_capacity(planned.len());
    let mut total_texels = 0u64;
    for (p, &set) in planned.iter().zip(&sets) {
        if set != last_set {
            (gpu.cmd_bind_desc_sets)(
                cmd,
                VK_PIPELINE_BIND_POINT_COMPUTE,
                gpu.pipeline_layout,
                0,
                1,
                &set,
                0,
                std::ptr::null(),
            );
            last_set = set;
        }
        (gpu.cmd_push_constants)(
            cmd,
            gpu.pipeline_layout,
            VK_SHADER_STAGE_COMPUTE_BIT,
            0,
            std::mem::size_of::<PushParams>() as u32,
            &p.params as *const PushParams as *const c_void,
        );
        (gpu.cmd_dispatch)(cmd, p.params.bw.div_ceil(8), p.params.bh.div_ceil(8), p.params.layers);
        post_barriers.push(BufferMemoryBarrier {
            s_type: ST_BUFFER_MEMORY_BARRIER,
            _pad0: 0,
            p_next: std::ptr::null(),
            src_access_mask: VK_ACCESS_SHADER_WRITE_BIT,
            dst_access_mask: VK_ACCESS_TRANSFER_READ_BIT,
            src_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
            dst_queue_family_index: VK_QUEUE_FAMILY_IGNORED,
            buffer: p.scratch_buffer,
            offset: p.scratch_offset,
            size: p.dst_len,
        });
        handled[p.idx] = true;
        total_texels += p.texels;
    }

    (gpu.cmd_pipeline_barrier)(
        cmd,
        VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT,
        VK_PIPELINE_STAGE_TRANSFER_BIT,
        0,
        0,
        std::ptr::null(),
        post_barriers.len() as u32,
        post_barriers.as_ptr(),
        0,
        std::ptr::null(),
    );

    // Emit `vkCmdCopyBufferToImage` grouped by contiguous runs sharing a scratch buffer.
    let mut start = 0;
    while start < planned.len() {
        let buf = planned[start].scratch_buffer;
        let mut end = start + 1;
        while end < planned.len() && planned[end].scratch_buffer == buf {
            end += 1;
        }
        if end - start == 1 {
            (dev.copy_buffer_to_image)(
                cmd,
                buf,
                image,
                layout,
                1,
                &planned[start].out_copy as *const BufferImageCopy as *const c_void,
            );
        } else {
            let copies: Vec<BufferImageCopy> = planned[start..end].iter().map(|p| p.out_copy).collect();
            (dev.copy_buffer_to_image)(cmd, buf, image, layout, copies.len() as u32, copies.as_ptr() as *const c_void);
        }
        start = end;
    }

    CONVERTED_TEXELS.fetch_add(total_texels, Relaxed);
    GPU_TEXELS.fetch_add(total_texels, Relaxed);
    glcount::ETC_REGION_DECODED.fetch_add(planned.len() as u64, Relaxed);
    if !LOGGED_FIRST_DISPATCH.swap(true, Relaxed) {
        tracing::info!(
            target: "vulkan",
            "vulkan-etc: GPU compute transcoding active (set CORDIAL_NO_GPU_ETC_COMPUTE=1 to force CPU)"
        );
    }
    if crate::android::tracing() {
        for p in &planned {
            let r = &regions[p.idx];
            trace(format_args!(
                "{via}(image=0x{image:x} {}x{} fmt={}->{} mip={} layers={}+{} extent={:?} bufferOffset={}): \
                 gpu compute mode={} src 0x{src_buffer:x}+{} ({} B) -> scratch 0x{:x}+{} ({} B)",
                emu.width,
                emu.height,
                emu.etc,
                emu.substitute,
                r.mip_level,
                r.base_array_layer,
                r.layer_count,
                r.image_extent,
                r.buffer_offset,
                p.params.mode,
                p.src_offset,
                p.src_len,
                p.scratch_buffer,
                p.scratch_offset,
                p.dst_len,
            ));
        }
    }
    handled
}
