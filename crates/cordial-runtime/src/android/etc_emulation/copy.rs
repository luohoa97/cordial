//! Copies into, out of and between emulated images.

use super::decode_pool::{hash, run_job};
use super::{
    active, bc_format, is_emulated, rd, slice, slice_mut, staging, state, trace, unhandled, CmdState, Dev, EmuImage,
    Job, Pending, CONVERTED_TEXELS, DECODE_US, H_CMD_BLIT_IMAGE, H_CMD_BLIT_IMAGE2, H_CMD_COPY_BUFFER_TO_IMAGE,
    H_CMD_COPY_BUFFER_TO_IMAGE2, H_CMD_COPY_IMAGE, H_CMD_COPY_IMAGE2, H_CMD_COPY_IMAGE_TO_BUFFER,
    H_CMD_COPY_IMAGE_TO_BUFFER2, LIVE_CMDS, LIVE_PENDING, WHOLE_SIZE,
};
use crate::android::glcount;
use crate::android::hitch::{timed, Call};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::{Arc, Mutex, RwLock};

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

pub(super) fn copy_source_bytes(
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

#[repr(C)]
#[derive(Clone, Copy)]
pub(super) struct BufferImageCopy {
    pub(super) buffer_offset: u64,
    pub(super) buffer_row_length: u32,
    pub(super) buffer_image_height: u32,
    pub(super) aspect_mask: u32,
    pub(super) mip_level: u32,
    pub(super) base_array_layer: u32,
    pub(super) layer_count: u32,
    pub(super) image_offset: [i32; 3],
    pub(super) image_extent: [u32; 3],
}

fn emulate_copy(
    dev: &Dev,
    cmd: *mut c_void,
    src_buffer: u64,
    image: u64,
    emu: EmuImage,
    layout: i32,
    region: &BufferImageCopy,
) -> Result<Option<String>, String> {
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
    let tracing = crate::android::tracing();
    let (decoded, h64, note) = SRC_BUF.with(|cell| -> Result<(bool, u64, std::borrow::Cow<'static, str>), String> {
        let mut src_buf = cell.borrow_mut();
        let copied = timed(Call::Textures, || copy_source_bytes(&st.mapped, memory, mem_offset, src_len, &mut src_buf));
        match copied {
            Ok(()) => {
                let t = std::time::Instant::now();
                let hv = timed(Call::Textures, || run_job(&job, &src_buf).map(|()| hash(&src_buf)))?;
                let us = t.elapsed().as_micros() as u64;
                CONVERTED_TEXELS.fetch_add((w * h * layers) as u64, Relaxed);
                DECODE_US.fetch_add(us as usize, Relaxed);
                let note = if tracing {
                    std::borrow::Cow::Owned(format!(
                        "decoded at record in {us} us ({} ms total)",
                        DECODE_US.load(Relaxed) / 1000
                    ))
                } else {
                    std::borrow::Cow::Borrowed("")
                };
                Ok((true, hv, note))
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
    LIVE_PENDING.fetch_add(1, Relaxed);
    let out = BufferImageCopy { buffer_offset: offset, buffer_row_length: 0, buffer_image_height: 0, ..*region };
    (dev.copy_buffer_to_image)(cmd, buffer, image, layout, 1, &out as *const BufferImageCopy as *const c_void);
    glcount::ETC_REGION_DECODED.fetch_add(1, Relaxed);
    if tracing {
        Ok(Some(format!(
            "{note}: src buffer 0x{src_buffer:x} mem 0x{memory:x}+{mem_offset} {src_len} B, rowLength={} imageHeight={} -> staging 0x{buffer:x}+{offset} {dst_len} B",
            region.buffer_row_length, region.buffer_image_height
        )))
    } else {
        Ok(None)
    }
}

pub(super) type CopyBufferToImageFn = extern "C" fn(*mut c_void, u64, u64, i32, u32, *const c_void);

pub(super) extern "C" fn cmd_copy_buffer_to_image(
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
    if count == 1 {
        let single = [rd::<BufferImageCopy>(regions, 0)];
        copy_regions(dev, cmd, src, image, emu, layout, &single, "vkCmdCopyBufferToImage");
        return;
    }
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
    let handled = super::gpu::try_dispatch_regions(dev, cmd, src, image, emu, layout, regions, via);
    for (r, done) in regions.iter().zip(handled) {
        if done {
            continue;
        }
        match emulate_copy(dev, cmd, src, image, emu, layout, r) {
            Ok(Some(how)) => trace(format_args!(
                "{via}(image=0x{image:x} {}x{} fmt={}->{} mip={} layers={}+{} offset={:?} extent={:?} bufferOffset={}): {how}",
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
            )),
            Ok(None) => {}
            Err(e) => unhandled(format_args!(
                "{via}(image=0x{image:x} {}x{} fmt={}->{} mip={} layers={}+{} offset={:?} extent={:?} bufferOffset={}): region skipped, {e}",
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
            )),
        }
    }
}

pub(super) extern "C" fn cmd_copy_buffer_to_image2(cmd: *mut c_void, info: *const c_void) {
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

pub(super) extern "C" fn cmd_copy_image(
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

pub(super) extern "C" fn cmd_copy_image2(cmd: *mut c_void, info: *const c_void) {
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

pub(super) extern "C" fn cmd_blit_image(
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

pub(super) extern "C" fn cmd_blit_image2(cmd: *mut c_void, info: *const c_void) {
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

pub(super) extern "C" fn cmd_copy_image_to_buffer(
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

pub(super) extern "C" fn cmd_copy_image_to_buffer2(cmd: *mut c_void, info: *const c_void) {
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
