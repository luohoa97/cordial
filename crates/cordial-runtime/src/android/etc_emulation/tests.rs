use super::copy::copy_source_bytes;
use super::decode_pool::{hash, run_job};
use super::features::{
    bc_wanted, image_request_ok, ran_out_before, should_emulate, strip_with, wr, FEATURE_COUNT, FEATURE_ETC2,
    IMAGE_CREATE_CUBE_COMPATIBLE, IMAGE_TILING_OPTIMAL, ST_PHYSICAL_DEVICE_FEATURES_2,
};
use super::*;
use crate::android::etc_decode::{self, Surface};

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
    // SAFETY: `stripped` owns the copied array, `FEATURE_COUNT` long, and is still alive.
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
        gpu: None,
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

#[test]
fn gpu_shader_spirv_and_layout_invariants() {
    let spv = gpu::spirv_bytes();
    assert_eq!(spv.len() % 4, 0);
    assert!(spv.len() >= 20);
    let magic = u32::from_le_bytes([spv[0], spv[1], spv[2], spv[3]]);
    assert_eq!(magic, 0x0723_0203, "embedded SPIR-V must start with Khronos magic");
    assert_eq!(std::mem::size_of::<gpu::PushParams>(), 48);

    let types =
        [MEMORY_HOST_VISIBLE | MEMORY_HOST_COHERENT, MEMORY_DEVICE_LOCAL, MEMORY_DEVICE_LOCAL | MEMORY_HOST_VISIBLE];
    assert_eq!(gpu::select_device_local_memory_type(&types, 0b111), Some(1));
    assert_eq!(gpu::select_device_local_memory_type(&types, 0b001), Some(0));
    assert_eq!(gpu::select_device_local_memory_type(&types, 0b000), None);
}

fn decode_bc1_block_rgba8(blk: &[u8]) -> [[u8; 4]; 16] {
    let c0 = u16::from_le_bytes([blk[0], blk[1]]);
    let c1 = u16::from_le_bytes([blk[2], blk[3]]);
    let bits = u32::from_le_bytes([blk[4], blk[5], blk[6], blk[7]]);
    let unpack = |c: u16| -> [u8; 4] {
        let r = ((c >> 11) & 31) as u8;
        let g = ((c >> 5) & 63) as u8;
        let b = (c & 31) as u8;
        [(r << 3) | (r >> 2), (g << 2) | (g >> 4), (b << 3) | (b >> 2), 255]
    };
    let p0 = unpack(c0);
    let p1 = unpack(c1);
    let pal = if c0 > c1 {
        let lerp = |a: u8, b: u8, wa: u32, wb: u32| ((u32::from(a) * wa + u32::from(b) * wb + 1) / 3) as u8;
        [
            p0,
            p1,
            [lerp(p0[0], p1[0], 2, 1), lerp(p0[1], p1[1], 2, 1), lerp(p0[2], p1[2], 2, 1), 255],
            [lerp(p0[0], p1[0], 1, 2), lerp(p0[1], p1[1], 1, 2), lerp(p0[2], p1[2], 1, 2), 255],
        ]
    } else {
        let avg = |a: u8, b: u8| ((u32::from(a) + u32::from(b)) / 2) as u8;
        [p0, p1, [avg(p0[0], p1[0]), avg(p0[1], p1[1]), avg(p0[2], p1[2]), 255], [0, 0, 0, 0]]
    };
    let mut out = [[0u8; 4]; 16];
    for (i, px) in out.iter_mut().enumerate() {
        *px = pal[((bits >> (2 * i)) & 3) as usize];
    }
    out
}

fn bc1_surface_psnr(orig_rgba: &[u8], bc: &[u8], w: usize, h: usize, is_bc3: bool, punch: bool) -> (f64, usize) {
    let bw = w.div_ceil(4);
    let bh = h.div_ceil(4);
    let stride = if is_bc3 { 16 } else { 8 };
    let mut sse = 0.0f64;
    let mut alpha_mismatches = 0usize;
    for by in 0..bh {
        for bx in 0..bw {
            let blk = &bc[(by * bw + bx) * stride..];
            let c_blk = if is_bc3 { &blk[8..16] } else { &blk[0..8] };
            let dec = decode_bc1_block_rgba8(c_blk);
            for y in 0..4.min(h - by * 4) {
                for x in 0..4.min(w - bx * 4) {
                    let o = ((by * 4 + y) * w + (bx * 4 + x)) * 4;
                    let dp = dec[y * 4 + x];
                    if punch && ((orig_rgba[o + 3] == 0) != (dp[3] == 0)) {
                        alpha_mismatches += 1;
                    }
                    if !punch || orig_rgba[o + 3] != 0 {
                        for ch in 0..3 {
                            let d = f64::from(orig_rgba[o + ch]) - f64::from(dp[ch]);
                            sse += d * d;
                        }
                    }
                }
            }
        }
    }
    let mse = sse / ((w * h * 3) as f64);
    let psnr = if mse == 0.0 { 99.0 } else { 10.0 * (255.0f64 * 255.0 / mse).log10() };
    (psnr, alpha_mismatches)
}

#[test]
fn gpu_plan_region_validates_modes_bounds_and_alignments() {
    let make_emu = |format: EtcFormat, etc: u32, bc: bool| EmuImage {
        format,
        etc,
        substitute: 37,
        width: 64,
        height: 64,
        bc,
        bytes: 0,
        rgba_bytes: 0,
    };
    let make_region = |offset: u64, row_len: u32, img_h: u32, layers: u32, extent: [u32; 3]| copy::BufferImageCopy {
        buffer_offset: offset,
        buffer_row_length: row_len,
        buffer_image_height: img_h,
        aspect_mask: 1,
        mip_level: 0,
        base_array_layer: 0,
        layer_count: layers,
        image_offset: [0, 0, 0],
        image_extent: extent,
    };

    // ETC2_RGBA8 -> BC3 with non-zero offset, custom row/height stride and 3 layers.
    let emu_bc3 = make_emu(EtcFormat::Rgba8, 151, true);
    let r = make_region(64, 24, 16, 3, [13, 9, 1]);
    let (params, src_len, dst_len, texels) = gpu::plan_region(emu_bc3, &r, 64 << 10).unwrap();
    assert_eq!(params.mode, 9);
    assert_eq!(params.src_offset_words, 16);
    assert_eq!((params.row_blocks, params.bw, params.bh), (6, 4, 3));
    assert_eq!(params.src_layer_words, (6 * 4 * 16) / 4);
    assert_eq!(params.dst_layer_words, (4 * 3 * 16) / 4);
    assert_eq!(src_len, 2 * (6 * 4 * 16) + (2 * 6 + 4) * 16);
    assert_eq!(dst_len, 3 * 4 * 3 * 16);
    assert_eq!(texels, 13 * 9 * 3);

    // EAC formats stay on 16-bit substitutes even when `emu.bc` is true.
    let emu_r11 = make_emu(EtcFormat::R11, 153, true);
    assert!(gpu::plan_region(emu_r11, &make_region(0, 0, 0, 1, [14, 9, 1]), 64 << 10).is_some());
    // Odd-width R11/R11Signed must fall back to CPU (2 texels per 32-bit word).
    assert!(gpu::plan_region(emu_r11, &make_region(0, 0, 0, 1, [13, 9, 1]), 64 << 10).is_none());
    let emu_r11s = make_emu(EtcFormat::R11Signed, 154, false);
    assert!(gpu::plan_region(emu_r11s, &make_region(0, 0, 0, 1, [1, 1, 1]), 64 << 10).is_none());
    // Odd-width RG11 is 4 bytes/texel, so it is accepted.
    let emu_rg11 = make_emu(EtcFormat::Rg11, 155, false);
    let (p_rg, _, dst_rg, _) = gpu::plan_region(emu_rg11, &make_region(0, 0, 0, 1, [13, 9, 1]), 64 << 10).unwrap();
    assert_eq!(p_rg.mode, 5);
    assert_eq!(dst_rg, 13 * 9 * 4);

    // Reject 3D copies, empty extents, unaligned offsets, out-of-bounds source, and oversized dst.
    let emu_rgb = make_emu(EtcFormat::Rgb8, 147, false);
    assert!(gpu::plan_region(emu_rgb, &make_region(0, 0, 0, 1, [16, 16, 2]), 64 << 10).is_none());
    assert!(gpu::plan_region(emu_rgb, &make_region(0, 0, 0, 1, [0, 16, 1]), 64 << 10).is_none());
    assert!(gpu::plan_region(emu_rgb, &make_region(2, 0, 0, 1, [16, 16, 1]), 64 << 10).is_none());
    assert!(gpu::plan_region(emu_rgb, &make_region(0, 0, 0, 1, [16, 16, 1]), 16).is_none());
    assert!(gpu::plan_region(emu_rgb, &make_region(0, 0, 0, 1, [8192, 8192, 1]), 64 << 20).is_none());
}

#[test]
#[allow(clippy::type_complexity)]
fn gpu_compute_transcode_matches_cpu_across_all_modes() {
    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flags: std::ffi::c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
    }
    // SAFETY: probing the host Vulkan loader; if absent on a headless runner, skip cleanly.
    let lib = unsafe { dlopen(c"libvulkan.so.1".as_ptr(), 2) };
    if lib.is_null() {
        return;
    }
    // SAFETY: standard Vulkan loader symbol lookup.
    let gipa: Option<extern "C" fn(*mut c_void, *const c_char) -> *mut c_void> =
        unsafe { fn_from_address(dlsym(lib, c"vkGetInstanceProcAddr".as_ptr())) };
    let Some(gipa) = gipa else { return };

    // SAFETY: `vkCreateInstance` is a global entry point resolved with a null instance.
    let create_inst: extern "C" fn(*const c_void, *const c_void, *mut *mut c_void) -> i32 = unsafe {
        let Some(f) = fn_from_address(gipa(std::ptr::null_mut(), c"vkCreateInstance".as_ptr())) else {
            return;
        };
        f
    };

    let mut ici = [0u64; 8];
    ici[0] = 1; // VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO
    let mut inst = std::ptr::null_mut();
    if create_inst(ici.as_ptr() as *const c_void, std::ptr::null(), &mut inst) != VK_SUCCESS || inst.is_null() {
        return;
    }

    // SAFETY: Vulkan 1.0 instance-level entry points resolved against `inst`.
    let (destroy_inst, enum_pd, get_qf, get_mp, create_dev, gdpa): (
        extern "C" fn(*mut c_void, *const c_void),
        extern "C" fn(*mut c_void, *mut u32, *mut *mut c_void) -> i32,
        extern "C" fn(*mut c_void, *mut u32, *mut c_void),
        extern "C" fn(*mut c_void, *mut c_void),
        extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut *mut c_void) -> i32,
        extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    ) = unsafe {
        let Some(b) = fn_from_address(gipa(inst, c"vkDestroyInstance".as_ptr())) else { return };
        let Some(c) = fn_from_address(gipa(inst, c"vkEnumeratePhysicalDevices".as_ptr())) else { return };
        let Some(d) = fn_from_address(gipa(inst, c"vkGetPhysicalDeviceQueueFamilyProperties".as_ptr())) else {
            return;
        };
        let Some(e) = fn_from_address(gipa(inst, c"vkGetPhysicalDeviceMemoryProperties".as_ptr())) else {
            return;
        };
        let Some(f) = fn_from_address(gipa(inst, c"vkCreateDevice".as_ptr())) else { return };
        let Some(g) = fn_from_address(gipa(inst, c"vkGetDeviceProcAddr".as_ptr())) else { return };
        (b, c, d, e, f, g)
    };

    let mut pd_count = 0u32;
    let _ = enum_pd(inst, &mut pd_count, std::ptr::null_mut());
    if pd_count == 0 {
        destroy_inst(inst, std::ptr::null());
        return;
    }
    let mut pds = vec![std::ptr::null_mut(); pd_count as usize];
    let _ = enum_pd(inst, &mut pd_count, pds.as_mut_ptr());
    let pd = pds[0];

    let mut qf_count = 0u32;
    get_qf(pd, &mut qf_count, std::ptr::null_mut());
    let mut qfs = vec![[0u32; 6]; qf_count as usize];
    get_qf(pd, &mut qf_count, qfs.as_mut_ptr() as *mut c_void);
    let Some(compute_family) = qfs.iter().position(|q| (q[0] & 0x2) != 0).map(|i| i as u32) else {
        destroy_inst(inst, std::ptr::null());
        return;
    };

    let prio = 1.0f32;
    let mut qci = [0u64; 5]; // VkDeviceQueueCreateInfo (40 bytes)
    qci[0] = 2; // VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO
    qci[2] = u64::from(compute_family) << 32; // flags=0, queueFamilyIndex
    qci[3] = 1; // queueCount=1
    qci[4] = (&raw const prio) as u64;

    let mut dci = [0u64; 9]; // VkDeviceCreateInfo (72 bytes)
    dci[0] = 3; // VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO
    dci[2] = 1u64 << 32; // flags=0, queueCreateInfoCount=1
    dci[3] = qci.as_ptr() as u64;
    let mut device = std::ptr::null_mut();
    if create_dev(pd, dci.as_ptr() as *const c_void, std::ptr::null(), &mut device) != VK_SUCCESS {
        destroy_inst(inst, std::ptr::null());
        return;
    }

    let get = |n: &CStr| gdpa(device, n.as_ptr());
    // SAFETY: Vulkan 1.0 device entry points.
    let (
        destroy_dev,
        get_queue,
        create_pool,
        destroy_pool,
        alloc_cmd,
        begin_cmd,
        end_cmd,
        reset_cmd,
        submit,
        wait_idle,
        create_buf,
        destroy_buf,
        buf_reqs,
        alloc_mem,
        free_mem,
        bind_buf,
        map_mem,
    ): (
        extern "C" fn(*mut c_void, *const c_void),
        extern "C" fn(*mut c_void, u32, u32, *mut *mut c_void),
        extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut u64) -> i32,
        extern "C" fn(*mut c_void, u64, *const c_void),
        extern "C" fn(*mut c_void, *const c_void, *mut *mut c_void) -> i32,
        extern "C" fn(*mut c_void, *const c_void) -> i32,
        extern "C" fn(*mut c_void) -> i32,
        extern "C" fn(*mut c_void, u32) -> i32,
        extern "C" fn(*mut c_void, u32, *const c_void, u64) -> i32,
        extern "C" fn(*mut c_void) -> i32,
        extern "C" fn(usize, *const c_void, *const c_void, *mut u64) -> i32,
        extern "C" fn(usize, u64, *const c_void),
        extern "C" fn(usize, u64, *mut [u64; 3]),
        extern "C" fn(usize, *const c_void, *const c_void, *mut u64) -> i32,
        extern "C" fn(usize, u64, *const c_void),
        extern "C" fn(usize, u64, u64, u64) -> i32,
        extern "C" fn(usize, u64, u64, u64, u32, *mut *mut c_void) -> i32,
    ) = unsafe {
        (
            fn_from_address(get(c"vkDestroyDevice")).unwrap(),
            fn_from_address(get(c"vkGetDeviceQueue")).unwrap(),
            fn_from_address(get(c"vkCreateCommandPool")).unwrap(),
            fn_from_address(get(c"vkDestroyCommandPool")).unwrap(),
            fn_from_address(get(c"vkAllocateCommandBuffers")).unwrap(),
            fn_from_address(get(c"vkBeginCommandBuffer")).unwrap(),
            fn_from_address(get(c"vkEndCommandBuffer")).unwrap(),
            fn_from_address(get(c"vkResetCommandBuffer")).unwrap(),
            fn_from_address(get(c"vkQueueSubmit")).unwrap(),
            fn_from_address(get(c"vkQueueWaitIdle")).unwrap(),
            fn_from_address(get(c"vkCreateBuffer")).unwrap(),
            fn_from_address(get(c"vkDestroyBuffer")).unwrap(),
            fn_from_address(get(c"vkGetBufferMemoryRequirements")).unwrap(),
            fn_from_address(get(c"vkAllocateMemory")).unwrap(),
            fn_from_address(get(c"vkFreeMemory")).unwrap(),
            fn_from_address(get(c"vkBindBufferMemory")).unwrap(),
            fn_from_address(get(c"vkMapMemory")).unwrap(),
        )
    };

    let mut mp_raw = [0u8; 520];
    get_mp(pd, mp_raw.as_mut_ptr() as *mut c_void);
    let mt_count = u32::from_ne_bytes(mp_raw[0..4].try_into().unwrap()).min(32) as usize;
    let memory_types: Vec<u32> =
        (0..mt_count).map(|i| u32::from_ne_bytes(mp_raw[4 + i * 8..8 + i * 8].try_into().unwrap())).collect();

    let transcoder = gpu::GpuTranscoder::new_with_families(1u64 << compute_family, device as usize, gdpa)
        .expect("GpuTranscoder must initialize on compute-capable Vulkan device");

    let mut queue = std::ptr::null_mut();
    get_queue(device, compute_family, 0, &mut queue);

    let mut cpci = [0u64; 3]; // VkCommandPoolCreateInfo (24 bytes)
    cpci[0] = 39;
    cpci[2] = 0x2 | (u64::from(compute_family) << 32); // RESET_COMMAND_BUFFER_BIT
    let mut cmd_pool = 0u64;
    assert_eq!(create_pool(device, cpci.as_ptr() as *const c_void, std::ptr::null(), &mut cmd_pool), VK_SUCCESS);

    let mut cbai = [0u64; 4]; // VkCommandBufferAllocateInfo (32 bytes)
    cbai[0] = 40;
    cbai[2] = cmd_pool;
    cbai[3] = 1u64 << 32; // level=0, count=1
    let mut cmd = std::ptr::null_mut();
    assert_eq!(alloc_cmd(device, cbai.as_ptr() as *const c_void, &mut cmd), VK_SUCCESS);

    let alloc_host_buf = |size: u64| -> (u64, u64, std::ptr::NonNull<u8>) {
        let mut bci = [0u64; 7];
        bci[0] = u64::from(ST_BUFFER_CREATE_INFO);
        bci[3] = size;
        bci[4] = u64::from(BUFFER_USAGE_TRANSFER_SRC | 0x2 | gpu::BUFFER_USAGE_STORAGE_BUFFER);
        let mut buf = 0u64;
        assert_eq!(create_buf(device as usize, bci.as_ptr() as *const c_void, std::ptr::null(), &mut buf), VK_SUCCESS);
        let mut req = [0u64; 3];
        buf_reqs(device as usize, buf, &mut req);
        let mt = select_staging_memory_type(&memory_types, req[2] as u32).unwrap();
        let mut mai = [0u64; 4];
        mai[0] = u64::from(ST_MEMORY_ALLOCATE_INFO);
        mai[2] = req[0];
        mai[3] = u64::from(mt);
        let mut mem = 0u64;
        assert_eq!(alloc_mem(device as usize, mai.as_ptr() as *const c_void, std::ptr::null(), &mut mem), VK_SUCCESS);
        assert_eq!(bind_buf(device as usize, buf, mem, 0), VK_SUCCESS);
        let mut ptr = std::mem::MaybeUninit::<*mut c_void>::uninit();
        assert_eq!(map_mem(device as usize, mem, 0, WHOLE_SIZE, 0, ptr.as_mut_ptr()), VK_SUCCESS);
        // SAFETY: `vkMapMemory` returned `VK_SUCCESS`, so it initialised `ptr`.
        let ptr = unsafe { ptr.assume_init() };
        let ptr = std::ptr::NonNull::new(ptr.cast::<u8>()).expect("vkMapMemory returned null");
        (buf, mem, ptr)
    };

    let (src_buf, src_mem, src_ptr) = alloc_host_buf(16 << 20);
    let (dst_buf, dst_mem, dst_ptr) = alloc_host_buf(16 << 20);
    let mut cmd_state = gpu::GpuCmdState::default();

    // Generate deterministic pseudo-random ETC2/EAC bytes covering all block modes
    // (Individual, Differential, T, H, Planar, solid, alpha punchthrough, EAC).
    let fill_etc = |buf: &mut [u8], mut seed: u32| {
        for (i, b) in buf.iter_mut().enumerate() {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            // Mix solid blocks and structured blocks alongside random bytes.
            *b = if (i / 16) % 7 == 0 { 0x55 } else { (seed >> 24) as u8 };
        }
    };

    let run_gpu = |cmd_state: &mut gpu::GpuCmdState, params: &gpu::PushParams| {
        assert_eq!(reset_cmd(cmd, 0), VK_SUCCESS);
        let mut bi = [0u64; 4];
        bi[0] = 42; // VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO
        bi[2] = 1; // ONE_TIME_SUBMIT_BIT
        assert_eq!(begin_cmd(cmd, bi.as_ptr() as *const c_void), VK_SUCCESS);
        transcoder.record_raw_dispatch(device as usize, cmd, cmd_state, src_buf, dst_buf, params).unwrap();
        assert_eq!(end_cmd(cmd), VK_SUCCESS);
        let mut si = [0u64; 9]; // VkSubmitInfo (72 bytes)
        si[0] = 4;
        si[5] = 1; // commandBufferCount=1
        si[6] = (&raw const cmd) as u64;
        assert_eq!(submit(queue, 1, si.as_ptr() as *const c_void, 0), VK_SUCCESS);
        assert_eq!(wait_idle(queue), VK_SUCCESS);
    };

    let cases: &[(EtcFormat, bool, usize, usize, usize, usize, usize, usize)] = &[
        // (fmt, bc, width, height, row_blocks, rows_of_blocks, layers, src_byte_offset)
        (EtcFormat::Rgb8, false, 32, 24, 8, 6, 1, 0),
        (EtcFormat::Rgb8, false, 13, 9, 6, 4, 3, 64),
        (EtcFormat::Rgb8A1, false, 29, 17, 9, 5, 2, 128),
        (EtcFormat::Rgba8, false, 27, 19, 8, 6, 2, 64),
        (EtcFormat::R11, false, 28, 17, 8, 5, 2, 0),
        (EtcFormat::R11Signed, false, 18, 13, 6, 4, 2, 32),
        (EtcFormat::Rg11, false, 25, 19, 8, 6, 2, 64),
        (EtcFormat::Rg11Signed, false, 15, 11, 5, 4, 2, 0),
        (EtcFormat::Rgb8, true, 64, 48, 16, 12, 2, 64),
        (EtcFormat::Rgb8A1, true, 64, 48, 16, 12, 2, 128),
        (EtcFormat::Rgba8, true, 64, 48, 16, 12, 2, 64),
    ];

    for &(fmt, bc, w, h, row_blocks, rows_of_blocks, layers, src_off) in cases {
        let mode = gpu::shader_mode(fmt, bc).unwrap();
        let bb = fmt.block_bytes();
        let src_layer_bytes = row_blocks * rows_of_blocks * bb;
        let total_src = src_layer_bytes * layers;
        let dst_layer_bytes = if bc { w.div_ceil(4) * h.div_ceil(4) * bb } else { w * h * fmt.texel_bytes() };
        let total_dst = dst_layer_bytes * layers;

        let mut src_data = vec![0u8; total_src];
        fill_etc(&mut src_data, 0xCAFE_0000 ^ (mode * 97 + w as u32));

        // SAFETY: mapped host buffers are 16 MiB, well above `src_off + total_src` and `total_dst`.
        unsafe {
            std::ptr::copy_nonoverlapping(src_data.as_ptr(), src_ptr.as_ptr().add(src_off), total_src);
            std::ptr::write_bytes(dst_ptr.as_ptr(), 0xA5, total_dst);
        }

        let params = gpu::PushParams {
            src_offset_words: (src_off / 4) as u32,
            dst_offset_words: 0,
            row_blocks: row_blocks as u32,
            bw: w.div_ceil(4) as u32,
            bh: h.div_ceil(4) as u32,
            width: w as u32,
            height: h as u32,
            src_layer_words: (src_layer_bytes / 4) as u32,
            dst_layer_words: (dst_layer_bytes / 4) as u32,
            layers: layers as u32,
            mode,
            _pad: 0,
        };
        run_gpu(&mut cmd_state, &params);

        // SAFETY: GPU finished (`vkQueueWaitIdle`), memory is host-coherent.
        let gpu_out = unsafe { std::slice::from_raw_parts(dst_ptr.as_ptr(), total_dst) };

        let mut cpu_out = vec![0u8; total_dst];
        for layer in 0..layers {
            let s = Surface { data: &src_data[layer * src_layer_bytes..], row_blocks, rows_of_blocks };
            let out_slice = &mut cpu_out[layer * dst_layer_bytes..(layer + 1) * dst_layer_bytes];
            if bc {
                etc_decode::transcode_region(fmt, &s, w, h, out_slice).unwrap();
            } else {
                etc_decode::decode_region(fmt, &s, w, h, out_slice).unwrap();
            }
        }

        if !bc {
            assert_eq!(gpu_out, cpu_out.as_slice(), "GPU vs CPU mismatch for mode={mode} {w}x{h} layers={layers}");
        } else {
            // Decode reference ETC2 to RGBA8 and compare PSNR + exact BC4 alpha + punchthrough alpha.
            let mut ref_rgba = vec![0u8; w * h * 4 * layers];
            for layer in 0..layers {
                let s = Surface { data: &src_data[layer * src_layer_bytes..], row_blocks, rows_of_blocks };
                etc_decode::decode_region(fmt, &s, w, h, &mut ref_rgba[layer * w * h * 4..(layer + 1) * w * h * 4])
                    .unwrap();
                let g_layer = &gpu_out[layer * dst_layer_bytes..(layer + 1) * dst_layer_bytes];
                let c_layer = &cpu_out[layer * dst_layer_bytes..(layer + 1) * dst_layer_bytes];
                if fmt == EtcFormat::Rgba8 {
                    // BC4 alpha block (bytes 0..8 of every 16-byte BC3 block) must match CPU bit-for-bit.
                    for blk in 0..(dst_layer_bytes / 16) {
                        assert_eq!(
                            &g_layer[blk * 16..blk * 16 + 8],
                            &c_layer[blk * 16..blk * 16 + 8],
                            "BC4 alpha mismatch in mode=9 layer={layer} blk={blk}"
                        );
                    }
                }
                let ref_layer = &ref_rgba[layer * w * h * 4..(layer + 1) * w * h * 4];
                let (gpu_psnr, gpu_am) =
                    bc1_surface_psnr(ref_layer, g_layer, w, h, fmt == EtcFormat::Rgba8, fmt == EtcFormat::Rgb8A1);
                let (cpu_psnr, cpu_am) =
                    bc1_surface_psnr(ref_layer, c_layer, w, h, fmt == EtcFormat::Rgba8, fmt == EtcFormat::Rgb8A1);
                assert_eq!(gpu_am, 0, "GPU punchthrough alpha mismatch mode={mode}");
                assert_eq!(cpu_am, 0, "CPU punchthrough alpha mismatch mode={mode}");
                assert!(
                    (gpu_psnr - cpu_psnr).abs() < 0.1,
                    "BC PSNR drift mode={mode}: gpu={gpu_psnr:.3} dB vs cpu={cpu_psnr:.3} dB"
                );
            }
        }
    }

    // Benchmark 1024x1024 RGB8 -> BC1 and RGBA8 -> BC3 when `CORDIAL_GPU_BENCH=1`.
    if std::env::var_os("CORDIAL_GPU_BENCH").is_some() {
        for (fmt, name) in [(EtcFormat::Rgb8, "RGB8->BC1"), (EtcFormat::Rgba8, "RGBA8->BC3")] {
            let (w, h) = (1024usize, 1024usize);
            let bb = fmt.block_bytes();
            let bytes = (w / 4) * (h / 4) * bb;
            let mut src_data = vec![0u8; bytes];
            fill_etc(&mut src_data, 0x1357_9BDF);
            // SAFETY: `bytes <= 1 MiB < 16 MiB`.
            unsafe {
                std::ptr::copy_nonoverlapping(src_data.as_ptr(), src_ptr.as_ptr(), bytes);
            }
            let params = gpu::PushParams {
                src_offset_words: 0,
                dst_offset_words: 0,
                row_blocks: (w / 4) as u32,
                bw: (w / 4) as u32,
                bh: (h / 4) as u32,
                width: w as u32,
                height: h as u32,
                src_layer_words: (bytes / 4) as u32,
                dst_layer_words: (bytes / 4) as u32,
                layers: 1,
                mode: gpu::shader_mode(fmt, true).unwrap(),
                _pad: 0,
            };
            // Warm up GPU pipeline.
            run_gpu(&mut cmd_state, &params);
            let iters = 20u32;
            let t_gpu = std::time::Instant::now();
            for _ in 0..iters {
                run_gpu(&mut cmd_state, &params);
            }
            let gpu_us = t_gpu.elapsed().as_micros() as f64 / f64::from(iters);

            let mut cpu_dst = vec![0u8; bytes];
            let job = Job {
                format: fmt,
                bc: true,
                row_blocks: w / 4,
                rows_of_blocks: h / 4,
                layer_stride: bytes,
                layers: 1,
                width: w,
                height: h,
                dst: cpu_dst.as_mut_ptr() as usize,
                dst_len: bytes,
            };
            run_job(&job, &src_data).unwrap();
            let t_cpu = std::time::Instant::now();
            for _ in 0..iters {
                run_job(&job, &src_data).unwrap();
            }
            let cpu_us = t_cpu.elapsed().as_micros() as f64 / f64::from(iters);
            eprintln!(
                "[gpu-etc bench 1024x1024 {name}] GPU={gpu_us:.1} us ({:.3} ns/texel) vs CPU(MT)={cpu_us:.1} us ({:.3} ns/texel) -> {:.1}x",
                gpu_us * 1000.0 / 1_048_576.0,
                cpu_us * 1000.0 / 1_048_576.0,
                cpu_us / gpu_us
            );
        }
    }

    // End-to-end production-path check through `gpu::try_dispatch_regions`:
    // exercises `plan_region`, DEVICE_LOCAL scratch allocation, descriptor pool/set
    // caching across a batched 2-mip upload, production pre/post barriers, and
    // `vkCmdCopyBufferToImage` into a real `VkImage`, verified by image readback.
    // SAFETY: Vulkan 1.0 device entry points for image creation and readback.
    let (copy_buf_to_img, copy_img_to_buf, create_img, destroy_img, img_reqs, bind_img, cmd_barrier): (
        extern "C" fn(*mut c_void, u64, u64, i32, u32, *const c_void),
        extern "C" fn(*mut c_void, u64, i32, u64, u32, *const c_void),
        extern "C" fn(usize, *const c_void, *const c_void, *mut u64) -> i32,
        extern "C" fn(usize, u64, *const c_void),
        extern "C" fn(usize, u64, *mut [u64; 3]),
        extern "C" fn(usize, u64, u64, u64) -> i32,
        extern "C" fn(*mut c_void, u32, u32, u32, u32, *const c_void, u32, *const c_void, u32, *const c_void),
    ) = unsafe {
        (
            fn_from_address(get(c"vkCmdCopyBufferToImage")).unwrap(),
            fn_from_address(get(c"vkCmdCopyImageToBuffer")).unwrap(),
            fn_from_address(get(c"vkCreateImage")).unwrap(),
            fn_from_address(get(c"vkDestroyImage")).unwrap(),
            fn_from_address(get(c"vkGetImageMemoryRequirements")).unwrap(),
            fn_from_address(get(c"vkBindImageMemory")).unwrap(),
            fn_from_address(get(c"vkCmdPipelineBarrier")).unwrap(),
        )
    };

    let dev_real = Dev {
        device: device as usize,
        create_buffer: create_buf,
        destroy_buffer: destroy_buf,
        buffer_requirements: buf_reqs,
        allocate_memory: alloc_mem,
        free_memory: free_mem,
        bind_buffer_memory: bind_buf,
        map_memory: map_mem,
        copy_buffer_to_image: copy_buf_to_img,
        memory_types: memory_types.clone(),
        chunk_pool: Mutex::new(Vec::new()),
        bc: false,
        video_memory_types: 0,
        bc_would_help: false,
        card: None,
        marker: PathBuf::new(),
        said_ran_out: std::sync::Once::new(),
        gpu: Some(transcoder),
    };

    let (w0, h0) = (32usize, 24usize);
    let (w1, h1) = (16usize, 12usize);
    let mip0_src_len = (w0 / 4) * (h0 / 4) * 16;
    let mip1_src_len = (w1 / 4) * (h1 / 4) * 16;
    let mip1_src_off = 4096usize;
    let mut mip0_src = vec![0u8; mip0_src_len];
    let mut mip1_src = vec![0u8; mip1_src_len];
    fill_etc(&mut mip0_src, 0xFACE_0001);
    fill_etc(&mut mip1_src, 0xFACE_0002);
    // SAFETY: mapped host buffers are 16 MiB, well above these offsets and sizes.
    unsafe {
        std::ptr::copy_nonoverlapping(mip0_src.as_ptr(), src_ptr.as_ptr(), mip0_src_len);
        std::ptr::copy_nonoverlapping(mip1_src.as_ptr(), src_ptr.as_ptr().add(mip1_src_off), mip1_src_len);
        std::ptr::write_bytes(dst_ptr.as_ptr(), 0x5A, w0 * h0 * 4 + w1 * h1 * 4);
    }

    let mut ici_img = [0u64; 11]; // VkImageCreateInfo (88 bytes)
    ici_img[0] = 14; // VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO
    ici_img[2] = 1u64 << 32; // imageType = 2D
    ici_img[3] = 37 | ((w0 as u64) << 32); // VK_FORMAT_R8G8B8A8_UNORM, extent.width
    ici_img[4] = (h0 as u64) | (1u64 << 32); // extent.height, extent.depth
    ici_img[5] = 2 | (1u64 << 32); // mipLevels = 2, arrayLayers = 1
    ici_img[6] = 1; // samples = 1, tiling = OPTIMAL
    ici_img[7] = 0x3; // TRANSFER_SRC | TRANSFER_DST, sharingMode = EXCLUSIVE
    let mut vk_image = 0u64;
    assert_eq!(
        create_img(device as usize, ici_img.as_ptr() as *const c_void, std::ptr::null(), &mut vk_image),
        VK_SUCCESS
    );
    let mut ireq = [0u64; 3];
    img_reqs(device as usize, vk_image, &mut ireq);
    let img_mt = gpu::select_device_local_memory_type(&memory_types, ireq[2] as u32).unwrap();
    let mut imai = [0u64; 4];
    imai[0] = u64::from(ST_MEMORY_ALLOCATE_INFO);
    imai[2] = ireq[0];
    imai[3] = u64::from(img_mt);
    let mut img_mem = 0u64;
    assert_eq!(alloc_mem(device as usize, imai.as_ptr() as *const c_void, std::ptr::null(), &mut img_mem), VK_SUCCESS);
    assert_eq!(bind_img(device as usize, vk_image, img_mem, 0), VK_SUCCESS);

    let st = state();
    st.gpu_src_buffers.write().unwrap_or_else(|e| e.into_inner()).insert(src_buf, 16 << 20);
    st.pool_family.write().unwrap_or_else(|e| e.into_inner()).insert(cmd_pool, compute_family);
    st.cmd_pool.lock().unwrap_or_else(|e| e.into_inner()).insert(cmd as usize, cmd_pool);

    assert_eq!(reset_cmd(cmd, 0), VK_SUCCESS);
    let mut bi = [0u64; 4];
    bi[0] = 42;
    bi[2] = 1;
    assert_eq!(begin_cmd(cmd, bi.as_ptr() as *const c_void), VK_SUCCESS);

    const IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL: u64 = 6;
    const IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL: u64 = 7;

    // Transition image UNDEFINED -> TRANSFER_DST_OPTIMAL (7).
    let mut to_dst = [0u64; 9]; // VkImageMemoryBarrier (72 bytes)
    to_dst[0] = 45;
    to_dst[2] = 0x1000u64 << 32; // dstAccess = TRANSFER_WRITE
    to_dst[3] = IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL << 32; // oldLayout=0 -> newLayout=TRANSFER_DST_OPTIMAL
    to_dst[4] = u64::MAX; // IGNORED, IGNORED
    to_dst[5] = vk_image;
    to_dst[6] = 1; // COLOR_BIT, baseMip=0
    to_dst[7] = 2; // levelCount=2, baseLayer=0
    to_dst[8] = 1; // layerCount=1
    cmd_barrier(cmd, 0x0001, 0x1000, 0, 0, std::ptr::null(), 0, std::ptr::null(), 1, to_dst.as_ptr() as *const c_void);

    let emu_img = EmuImage {
        format: EtcFormat::Rgba8,
        etc: 151,
        substitute: 37,
        width: w0 as u32,
        height: h0 as u32,
        bc: false,
        bytes: 0,
        rgba_bytes: 0,
    };
    let regions = [
        copy::BufferImageCopy {
            buffer_offset: 0,
            buffer_row_length: 0,
            buffer_image_height: 0,
            aspect_mask: 1,
            mip_level: 0,
            base_array_layer: 0,
            layer_count: 1,
            image_offset: [0, 0, 0],
            image_extent: [w0 as u32, h0 as u32, 1],
        },
        copy::BufferImageCopy {
            buffer_offset: mip1_src_off as u64,
            buffer_row_length: 0,
            buffer_image_height: 0,
            aspect_mask: 1,
            mip_level: 1,
            base_array_layer: 0,
            layer_count: 1,
            image_offset: [0, 0, 0],
            image_extent: [w1 as u32, h1 as u32, 1],
        },
    ];
    let handled = gpu::try_dispatch_regions(
        &dev_real,
        cmd,
        src_buf,
        vk_image,
        emu_img,
        IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL as i32,
        &regions,
        "test",
    );
    assert_eq!(handled, vec![true, true], "both batched mips must be dispatched on the GPU");

    // Transition image TRANSFER_DST_OPTIMAL (7) -> TRANSFER_SRC_OPTIMAL (6) and read back both mips.
    let mut to_src = to_dst;
    to_src[2] = 0x1000 | (0x0800u64 << 32); // TRANSFER_WRITE -> TRANSFER_READ
    to_src[3] = IMAGE_LAYOUT_TRANSFER_DST_OPTIMAL | (IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL << 32);
    cmd_barrier(cmd, 0x1000, 0x1000, 0, 0, std::ptr::null(), 0, std::ptr::null(), 1, to_src.as_ptr() as *const c_void);

    let mip0_dst_len = w0 * h0 * 4;
    let mip1_dst_len = w1 * h1 * 4;
    let readback = [
        copy::BufferImageCopy { buffer_offset: 0, ..regions[0] },
        copy::BufferImageCopy { buffer_offset: mip0_dst_len as u64, ..regions[1] },
    ];
    copy_img_to_buf(
        cmd,
        vk_image,
        IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL as i32,
        dst_buf,
        2,
        readback.as_ptr() as *const c_void,
    );

    let mut host_vis = [0u64; 7]; // VkBufferMemoryBarrier (56 bytes)
    host_vis[0] = 44;
    host_vis[2] = 0x1000 | (0x2000u64 << 32); // TRANSFER_WRITE -> HOST_READ
    host_vis[3] = u64::MAX;
    host_vis[4] = dst_buf;
    host_vis[5] = 0;
    host_vis[6] = WHOLE_SIZE;
    cmd_barrier(
        cmd,
        0x1000,
        0x4000,
        0,
        0,
        std::ptr::null(),
        1,
        host_vis.as_ptr() as *const c_void,
        0,
        std::ptr::null(),
    );

    assert_eq!(end_cmd(cmd), VK_SUCCESS);
    let mut si = [0u64; 9];
    si[0] = 4;
    si[5] = 1;
    si[6] = (&raw const cmd) as u64;
    assert_eq!(submit(queue, 1, si.as_ptr() as *const c_void, 0), VK_SUCCESS);
    assert_eq!(wait_idle(queue), VK_SUCCESS);

    let mut exp_mip0 = vec![0u8; mip0_dst_len];
    let mut exp_mip1 = vec![0u8; mip1_dst_len];
    etc_decode::decode_region(
        EtcFormat::Rgba8,
        &Surface { data: &mip0_src, row_blocks: w0 / 4, rows_of_blocks: h0 / 4 },
        w0,
        h0,
        &mut exp_mip0,
    )
    .unwrap();
    etc_decode::decode_region(
        EtcFormat::Rgba8,
        &Surface { data: &mip1_src, row_blocks: w1 / 4, rows_of_blocks: h1 / 4 },
        w1,
        h1,
        &mut exp_mip1,
    )
    .unwrap();
    // SAFETY: GPU finished (`vkQueueWaitIdle`), host-coherent readback buffer holds both mips.
    let got = unsafe { std::slice::from_raw_parts(dst_ptr.as_ptr(), mip0_dst_len + mip1_dst_len) };
    assert_eq!(&got[..mip0_dst_len], exp_mip0.as_slice(), "production try_dispatch_regions mip 0 readback mismatch");
    assert_eq!(&got[mip0_dst_len..], exp_mip1.as_slice(), "production try_dispatch_regions mip 1 readback mismatch");

    // Clean up production-path command state, pools, and global test entries.
    if let Some(cmd_arc) = st.cmds.lock().unwrap_or_else(|e| e.into_inner()).remove(&(cmd as usize)) {
        LIVE_CMDS.fetch_sub(1, Relaxed);
        let taken = std::mem::take(&mut *cmd_arc.lock().unwrap_or_else(|e| e.into_inner()));
        release_cmd(&dev_real, taken);
    }
    st.cmd_pool.lock().unwrap_or_else(|e| e.into_inner()).remove(&(cmd as usize));
    st.pool_family.write().unwrap_or_else(|e| e.into_inner()).remove(&cmd_pool);
    st.gpu_src_buffers.write().unwrap_or_else(|e| e.into_inner()).remove(&src_buf);

    destroy_img(device as usize, vk_image, std::ptr::null());
    free_mem(device as usize, img_mem, std::ptr::null());
    if let Some(gpu) = dev_real.gpu.as_ref() {
        gpu.destroy_cmd(&dev_real, cmd_state);
        gpu.destroy(&dev_real);
    }
    destroy_buf(device as usize, src_buf, std::ptr::null());
    free_mem(device as usize, src_mem, std::ptr::null());
    destroy_buf(device as usize, dst_buf, std::ptr::null());
    free_mem(device as usize, dst_mem, std::ptr::null());
    destroy_pool(device, cmd_pool, std::ptr::null());
    destroy_dev(device, std::ptr::null());
    destroy_inst(inst, std::ptr::null());
}
