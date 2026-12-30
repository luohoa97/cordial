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
