//! The threads that decode ETC2 blocks, and the jobs they share.

use super::{slice, slice_mut, Job};
use crate::android::etc_decode::{self, EtcFormat, Surface};
use std::collections::VecDeque;
use std::ffi::c_void;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering::{Acquire, Relaxed, Release};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

pub(super) fn hash(data: &[u8]) -> u64 {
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
    pub(super) fn out_layout(&self) -> (usize, usize) {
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

pub(super) fn run_job(job: &Job, src: &[u8]) -> Result<(), String> {
    if job.width == 0 || job.height == 0 || job.layers == 0 {
        return Ok(());
    }
    let dst = slice_mut(job.dst as *mut c_void, job.dst_len);
    let bb = job.format.block_bytes();
    let (per_layer, band_row_bytes) = job.out_layout();
    let block_rows = job.height.div_ceil(4);
    let total_texels = job.width * job.height * job.layers;
    let parallel_threshold = if job.bc { 128 * 128 } else { 256 * 256 };
    let parallel = total_texels >= parallel_threshold;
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
    let bands_per_layer = if job.width * job.height >= parallel_threshold { worker_threads } else { 1 };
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
