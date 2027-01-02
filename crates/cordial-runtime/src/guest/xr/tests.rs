use super::frames::XR_TYPE_COMPOSITION_LAYER_PROJECTION;
use super::*;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::AtomicU64;

fn elf_words(path: &Path, sym: &str) -> Vec<u64> {
    let d = std::fs::read(path).unwrap();
    let u16_at = |o: usize| u16::from_le_bytes(d[o..o + 2].try_into().unwrap()) as usize;
    let u32_at = |o: usize| u32::from_le_bytes(d[o..o + 4].try_into().unwrap()) as usize;
    let u64_at = |o: usize| u64::from_le_bytes(d[o..o + 8].try_into().unwrap()) as usize;
    let wide = d[4] == 2;
    let (shoff, shentsize, shnum) =
        if wide { (u64_at(0x28), u16_at(0x3a), u16_at(0x3c)) } else { (u32_at(0x20), u16_at(0x2e), u16_at(0x30)) };
    let sec = |i: usize| {
        let b = shoff + i * shentsize;
        if wide {
            (u32_at(b + 4), u64_at(b + 24), u64_at(b + 32), u32_at(b + 40))
        } else {
            (u32_at(b + 4), u32_at(b + 16), u32_at(b + 20), u32_at(b + 24))
        }
    };
    let symsize = if wide { 24 } else { 16 };
    for i in 0..shnum {
        let (ty, o, size, link) = sec(i);
        if ty != 2 {
            continue;
        }
        let (_, stroff, _, _) = sec(link);
        for k in 0..size / symsize {
            let e = o + k * symsize;
            let (name_off, shndx, value, sz) = if wide {
                (u32_at(e), u16_at(e + 6), u64_at(e + 8), u64_at(e + 16))
            } else {
                (u32_at(e), u16_at(e + 14), u32_at(e + 4), u32_at(e + 8))
            };
            let s = stroff + name_off;
            let end = s + d[s..].iter().position(|&b| b == 0).unwrap();
            if &d[s..end] != sym.as_bytes() || shndx == 0 || shndx >= 0xff00 {
                continue;
            }
            let (_, soff, _, _) = sec(shndx);
            let bytes = &d[soff + value..soff + value + sz];
            // The probe is uint64_t on every target, i686 included.
            return bytes
                .chunks(8)
                .map(|c| {
                    let mut w = [0; 8];
                    w[..c.len()].copy_from_slice(c);
                    u64::from_le_bytes(w)
                })
                .collect();
        }
    }
    panic!("{sym} not in {}", path.display());
}

fn include_dirs() -> (PathBuf, PathBuf) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../third_party/openxr/include");
    let vk = PathBuf::from(std::env::var("CORDIAL_VK_INCLUDE").unwrap_or_else(|_| "/usr/include".into()));
    (root, vk)
}

fn compile_probe(target: &str, dir: &Path) -> Vec<u64> {
    let (xr, vk) = include_dirs();
    let inc = dir.join(format!("vk-{target}"));
    std::fs::create_dir_all(&inc).unwrap();
    for sub in ["vulkan", "vk_video"] {
        let link = inc.join(sub);
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(vk.join(sub), &link).unwrap();
    }
    let src = dir.join("probe.c");
    std::fs::write(&src, include_str!("probe.c")).unwrap();
    let obj = dir.join(format!("probe-{target}.o"));
    let out = Command::new("clang")
        .args([&format!("--target={target}"), "-ffreestanding", "-nostdlibinc", "-std=c11", "-w", "-c"])
        .arg("-I")
        .arg(&xr)
        .arg("-I")
        .arg(&inc)
        .arg(&src)
        .arg("-o")
        .arg(&obj)
        .output()
        .expect("clang, which building Cordial already requires");
    assert!(out.status.success(), "the probe did not compile for {target}: {}", String::from_utf8_lossy(&out.stderr));
    elf_words(&obj, "cordial_xr_probe")
}

fn labels() -> Vec<String> {
    let mut words = Vec::new();
    for line in include_str!("probe.c").lines().map(str::trim) {
        if let Some(r) = line.strip_prefix("S(") {
            let t = r.split(',').next().unwrap();
            words.extend([format!("sizeof({t})"), format!("alignof({t})"), format!("type of {t}")]);
        } else if let Some(r) = line.strip_prefix("M(") {
            words.push(format!("offsetof({}", r.trim_end_matches(')').to_string() + ")"));
        }
    }
    words.push("terminator".into());
    words
}

fn differences(a: &[u64], b: &[u64]) -> Vec<String> {
    let l = labels();
    assert_eq!(a.len(), l.len(), "probe words and labels disagree");
    if a.len() != b.len() {
        return vec![format!("probe length {} against {}", a.len(), b.len())];
    }
    l.iter()
        .zip(a.iter().zip(b))
        .filter(|(_, (x, y))| x != y)
        .map(|(l, (x, y))| format!("{l}: {x} against {y}"))
        .collect()
}

#[test]
fn a_failure_that_repeats_is_said_once() {
    let mut said = BTreeSet::new();
    assert!(worth_saying(&mut said, -2, false));
    assert!(!worth_saying(&mut said, -2, false));
    assert!(worth_saying(&mut said, -12, true));
    assert!(!worth_saying(&mut said, 0, true));
}

/// Every struct in `openxr.h` and `openxr_platform.h` must lay out the same
/// for the Quest's compiler and the host's. The i686 control must differ, or
/// the diff could be comparing nothing.
#[test]
fn layout_gate() {
    // Skipped, not failed, without a clang that can target all three
    // (`guest::vk::layout_gate_cannot_compile` says why).
    if let Some(why) = crate::guest::vk::layout_gate_cannot_compile() {
        println!("xr layout gate skipped: {why}");
        return;
    }
    let dir = std::env::temp_dir().join(format!("cordial-xr-gate-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let arm = compile_probe("aarch64-linux-android26", &dir);
    let x86 = compile_probe("x86_64-linux-gnu", &dir);
    let i686 = compile_probe("i686-linux-gnu", &dir);
    let lw = labels();
    let types = lw.iter().filter(|l| l.starts_with("sizeof(")).count();
    let d = differences(&arm, &x86);
    let control = differences(&arm, &i686);
    println!(
        "xr layout gate: XR_CURRENT_API_VERSION {:#x}, openxr.h + openxr_platform.h (Android, Vulkan) at {}",
        table::API_VERSION,
        include_dirs().0.display()
    );
    println!("xr layout gate: {types} structs and unions, {} words", lw.len() - 1);
    println!("xr layout gate: aarch64-linux-android26 against x86_64-linux-gnu: {} differences", d.len());
    for x in &d {
        println!("  {x}");
    }
    println!(
        "xr layout gate: control, aarch64-linux-android26 against i686-linux-gnu: {} differences, e.g. {}",
        control.len(),
        control.first().map_or("", String::as_str)
    );
    let _ = std::fs::remove_dir_all(&dir);
    assert!(d.is_empty(), "{} layout differences", d.len());
    assert!(control.len() > 100, "the control found only {} differences", control.len());

    let mut size_of = HashMap::new();
    let mut type_of = HashMap::new();
    let mut offset_of = HashMap::new();
    for (i, l) in lw.iter().enumerate() {
        if let Some(t) = l.strip_prefix("sizeof(").and_then(|r| r.strip_suffix(')')) {
            size_of.insert(t.to_owned(), x86[i] as usize);
            type_of.insert(t.to_owned(), x86[i + 2]);
        } else if let Some(r) = l.strip_prefix("offsetof(").and_then(|r| r.strip_suffix(')')) {
            offset_of.insert(r.to_owned(), x86[i] as usize);
        }
    }
    for &(ty, name, size) in &table::TYPE_SIZES {
        assert_eq!(size_of.get(name), Some(&size), "{name}'s generated size");
        assert_eq!(type_of.get(name), Some(&(ty as u64)), "{name}'s generated type");
    }
    // copy_chain reads type at 0 and next at 8 of any link.
    for (t, &ty) in &type_of {
        if ty != u64::MAX {
            assert_eq!(offset_of.get(&format!("{t}, type")), Some(&0), "{t}.type");
            assert_eq!(offset_of.get(&format!("{t}, next")), Some(&8), "{t}.next");
        }
    }
    for &(s, m, o) in &table::OFFSETS {
        assert_eq!(offset_of.get(&format!("{s}, {m}")), Some(&o), "{s}.{m}'s generated offset");
    }
    for &(s, _, o, m, _) in &table::PFN_MEMBERS {
        assert_eq!(offset_of.get(&format!("{s}, {m}")), Some(&o), "{s}.{m}");
    }
    // Hand-written offsets in create_instance: XrApplicationInfo's
    // engineName and apiVersion.
    assert_eq!(offset_of.get("XrApplicationInfo, engineName"), Some(&132));
    assert_eq!(offset_of.get("XrApplicationInfo, apiVersion"), Some(&264));
    // And those of `view_config_text` and `views`.
    for (what, at) in [
        ("XrViewConfigurationView, recommendedImageRectWidth", 16),
        ("XrViewConfigurationView, recommendedImageRectHeight", 24),
        ("XrViewLocateInfo, displayTime", views::LOCATE_TIME),
        ("XrViewLocateInfo, space", views::LOCATE_SPACE),
        ("XrView, pose", views::VIEW_POSE),
        ("XrView, fov", views::VIEW_POSE + 28),
        ("XrFovf, angleRight", 4),
        ("XrFovf, angleUp", 8),
        ("XrFovf, angleDown", 12),
        ("XrPosef, position", 16),
    ] {
        assert_eq!(offset_of.get(what), Some(&at), "{what}");
    }
    assert_eq!(size_of.get("XrViewConfigurationView"), Some(&40));
    assert_eq!(size_of.get("XrView"), Some(&views::VIEW_SIZE));
    assert_eq!(off("XrCompositionLayerProjectionView", "fov"), off("XrCompositionLayerProjectionView", "pose") + 28);
    assert_eq!(type_size(2).map(|t| t.0), Some("XrExtensionProperties"));
    assert_eq!(offset_of.get("XrExtensionProperties, extensionName"), Some(&16));
}

/// A wrong name misreports the cause, such as
/// `XR_ERROR_LOCALIZED_NAME_INVALID` for a graphics device the runtime refused.
#[test]
fn results_are_named_as_the_headers_name_them() {
    for (r, name) in [
        (0, "XR_SUCCESS"),
        (-12, "XR_ERROR_HANDLE_INVALID"),
        (-38, "XR_ERROR_GRAPHICS_DEVICE_INVALID"),
        (-39, "XR_ERROR_POSE_INVALID"),
        (-50, "XR_ERROR_GRAPHICS_REQUIREMENTS_CALL_MISSING"),
        (-51, "XR_ERROR_RUNTIME_UNAVAILABLE"),
        (-1_000_101_000, "XR_ERROR_DISPLAY_REFRESH_RATE_UNSUPPORTED_FB"),
        (-53, "XrResult -53"),
    ] {
        assert_eq!(result_name(r), name);
    }
    assert!(table::RESULTS.windows(2).all(|w| w[0].0 < w[1].0), "result table not sorted and unique");
}

/// Everything the bridge reads by name is generated, and the callback
/// and Vulkan-pointer members are exactly the ones handled by hand.
#[test]
fn haptic_structs_are_the_sizes_these_offsets_assume() {
    assert_eq!(type_size(XR_TYPE_HAPTIC_VIBRATION), Some(("XrHapticVibration", 32)));
    assert_eq!(type_size(59), Some(("XrHapticActionInfo", 32)));
}

#[test]
fn every_offset_used_is_generated() {
    for (s, m) in [
        ("XrInstanceCreateInfo", "enabledExtensionCount"),
        ("XrInstanceCreateInfo", "enabledExtensionNames"),
        ("XrInstanceCreateInfo", "applicationInfo"),
        ("XrSystemProperties", "systemName"),
        ("XrSystemProperties", "vendorId"),
        ("XrSystemProperties", "graphicsProperties"),
        ("XrFrameState", "predictedDisplayPeriod"),
        ("XrLoaderInitInfoAndroidKHR", "applicationVM"),
        ("XrLoaderInitInfoAndroidKHR", "applicationContext"),
        ("XrGraphicsBindingVulkanKHR", "instance"),
        ("XrGraphicsBindingVulkanKHR", "physicalDevice"),
        ("XrGraphicsBindingVulkanKHR", "device"),
        ("XrGraphicsBindingVulkanKHR", "queueFamilyIndex"),
        ("XrGraphicsBindingVulkanKHR", "queueIndex"),
        ("XrSwapchainCreateInfo", "format"),
        ("XrSwapchainCreateInfo", "width"),
        ("XrSwapchainCreateInfo", "height"),
        ("XrSwapchainCreateInfo", "arraySize"),
        ("XrSwapchainCreateInfo", "sampleCount"),
        ("XrSwapchainCreateInfo", "usageFlags"),
        ("XrSwapchainImageVulkanKHR", "image"),
        ("XrFrameEndInfo", "layerCount"),
        ("XrFrameEndInfo", "layers"),
        ("XrFrameEndInfo", "displayTime"),
        ("XrFrameState", "predictedDisplayTime"),
        ("XrActionSetCreateInfo", "priority"),
        ("XrInteractionProfileSuggestedBinding", "interactionProfile"),
        ("XrInteractionProfileSuggestedBinding", "countSuggestedBindings"),
        ("XrInteractionProfileSuggestedBinding", "suggestedBindings"),
        ("XrSessionActionSetsAttachInfo", "countActionSets"),
        ("XrSessionActionSetsAttachInfo", "actionSets"),
        ("XrActionsSyncInfo", "countActiveActionSets"),
        ("XrActionsSyncInfo", "activeActionSets"),
        ("XrActionStateGetInfo", "action"),
        ("XrActionStateGetInfo", "subactionPath"),
        ("XrActionStateFloat", "currentState"),
        ("XrActionStateFloat", "changedSinceLastSync"),
        ("XrSystemProperties", "graphicsProperties"),
        ("XrCompositionLayerProjection", "space"),
        ("XrReferenceSpaceCreateInfo", "referenceSpaceType"),
        ("XrReferenceSpaceCreateInfo", "poseInReferenceSpace"),
        ("XrCompositionLayerProjection", "viewCount"),
        ("XrCompositionLayerProjection", "views"),
        ("XrCompositionLayerProjectionView", "subImage"),
        ("XrCompositionLayerProjectionView", "fov"),
        ("XrCompositionLayerProjectionView", "pose"),
        ("XrSwapchainSubImage", "imageRect"),
        ("XrSwapchainSubImage", "imageArrayIndex"),
        ("XrEventDataSessionStateChanged", "state"),
        ("XrVulkanInstanceCreateInfoKHR", "pfnGetInstanceProcAddr"),
        ("XrVulkanInstanceCreateInfoKHR", "vulkanCreateInfo"),
        ("XrVulkanInstanceCreateInfoKHR", "vulkanAllocator"),
        ("XrVulkanDeviceCreateInfoKHR", "pfnGetInstanceProcAddr"),
        ("XrVulkanDeviceCreateInfoKHR", "vulkanCreateInfo"),
        ("XrVulkanDeviceCreateInfoKHR", "vulkanAllocator"),
        ("XrVulkanDeviceCreateInfoKHR", "vulkanPhysicalDevice"),
    ] {
        off(s, m);
    }
    assert_eq!(off("XrRect2Di", "offset"), 0);
    assert_eq!(off("XrRect2Di", "extent"), 8);
    let pfns: BTreeSet<(&str, &str)> = table::PFN_MEMBERS.iter().map(|r| (r.0, r.3)).collect();
    assert_eq!(
        pfns,
        BTreeSet::from([
            ("XrDebugUtilsMessengerCreateInfoEXT", "userCallback"),
            ("XrVulkanDeviceCreateInfoKHR", "pfnGetInstanceProcAddr"),
            ("XrVulkanInstanceCreateInfoKHR", "pfnGetInstanceProcAddr"),
        ]),
        "a new function-pointer member needs handling"
    );
    let vks: BTreeSet<(&str, &str)> = table::VK_MEMBERS.iter().map(|r| (r.0, r.2)).collect();
    assert_eq!(
        vks,
        BTreeSet::from([
            ("XrVulkanDeviceCreateInfoKHR", "vulkanAllocator"),
            ("XrVulkanDeviceCreateInfoKHR", "vulkanCreateInfo"),
            ("XrVulkanInstanceCreateInfoKHR", "vulkanAllocator"),
            ("XrVulkanInstanceCreateInfoKHR", "vulkanCreateInfo"),
        ]),
        "a new pointer to a Vulkan struct needs translating"
    );
    assert_eq!(type_size(XR_TYPE_COMPOSITION_LAYER_PROJECTION).unwrap().0, "XrCompositionLayerProjection");
    assert_eq!(type_size(48).unwrap().0, "XrCompositionLayerProjectionView");
    assert_eq!(type_size(1_000_025_001).unwrap().0, "XrSwapchainImageVulkanKHR");
    assert!(table::TYPE_SIZES.windows(2).all(|w| w[0].0 < w[1].0), "type table not sorted and unique");
    // Every command the Quest build names.
    for n in [
        "xrGetInstanceProcAddr",
        "xrInitializeLoaderKHR",
        "xrCreateVulkanInstanceKHR",
        "xrCreateVulkanDeviceKHR",
        "xrGetVulkanGraphicsDevice2KHR",
        "xrGetVulkanGraphicsRequirements2KHR",
        "xrGetDisplayRefreshRateFB",
        "xrRequestDisplayRefreshRateFB",
        "xrEnumeratePerformanceMetricsCounterPathsMETA",
        "xrSetPerformanceMetricsStateMETA",
        "xrGetPerformanceMetricsStateMETA",
        "xrQueryPerformanceMetricsCounterMETA",
        "xrEndFrame",
        "xrPollEvent",
        "xrLocateViews",
    ] {
        assert!(signature(n).is_some(), "{n}");
    }
}

/// xrCreateInstance's copy: the Android link and extension are gone from
/// what the host sees, a debug messenger's callback is an entry that runs
/// the guest's, and the guest's own structures are not written.
#[test]
fn instance_chain_is_copied_without_the_android_link() {
    let rt = Runtime::new(cordial_guest::Options::default());
    // PFN_xrDebugUtilsMessengerCallbackEXT: return messageTypes as XrBool32. mov w0, w1; ret
    let words: Vec<u8> = [0x2a01_03e0u32, 0xd65f_03c0].iter().flat_map(|w| w.to_le_bytes()).collect();
    let cb = cordial_guest::Mapping::with_contents(&words, 0);
    let tail = [1_000_019_002u64, 0, 0, 0, cb.addr(), 0x77]; // a second messenger, at the end
    let android = [XR_TYPE_INSTANCE_CREATE_INFO_ANDROID_KHR as u64, tail.as_ptr() as u64, 0x1111, 0x2222];
    let mut messenger = [0u64; 6];
    messenger[0] = 1_000_019_002;
    messenger[1] = android.as_ptr() as u64;
    messenger[4] = cb.addr();
    let mut info = vec![0u64; 41];
    info[0] = 3; // XR_TYPE_INSTANCE_CREATE_INFO
    info[1] = messenger.as_ptr() as u64;
    let before = (info.clone(), messenger, android, tail);
    let mut keep = Vec::new();
    // SAFETY: a well-formed chain of ours.
    let (h, stripped) = unsafe {
        copy_chain(
            &rt,
            "xrCreateInstance",
            info.as_ptr() as u64,
            &[XR_TYPE_INSTANCE_CREATE_INFO_ANDROID_KHR],
            &mut keep,
        )
    }
    .unwrap();
    assert_eq!(stripped, vec![XR_TYPE_INSTANCE_CREATE_INFO_ANDROID_KHR]);
    // SAFETY: the copies in `keep`.
    unsafe {
        let hi = h as *const u64;
        assert_ne!(hi as u64, info.as_ptr() as u64);
        let hm = hi.add(1).read() as *const u64;
        assert_eq!(hm.read() as u32, 1_000_019_002);
        let ht = hm.add(1).read() as *const u64;
        assert_eq!(ht.read() as u32, 1_000_019_002, "the Android link is skipped");
        assert_eq!(ht.add(1).read(), 0);
        assert_eq!(ht.add(5).read(), 0x77);
        for p in [hm, ht] {
            let f: extern "C" fn(u64, u64, *const c_void, *mut c_void) -> u32 =
                std::mem::transmute(p.add(4).read() as usize);
            assert_eq!(f(1, 0x4, std::ptr::null(), std::ptr::null_mut()), 0x4);
        }
    }
    assert_eq!((info, messenger, android, tail), before, "the guest's chain was written");
}

/// A pointer fetched under the first instance calls the second's once there is
/// one, and fails between, when the first's is unmapped.
#[test]
fn a_pointer_kept_from_the_first_instance_follows_the_second() {
    static LIVE: AtomicU64 = AtomicU64::new(0);
    static MADE: AtomicU64 = AtomicU64::new(0);
    extern "C" fn create(_: *const c_void, out: *mut u64) -> i32 {
        let n = MADE.fetch_add(1, Ordering::Relaxed) + 1;
        LIVE.store(n, Ordering::Relaxed);
        // SAFETY: the test's out-pointer.
        unsafe { out.write(n) };
        XR_SUCCESS
    }
    extern "C" fn destroy(_: u64) -> i32 {
        LIVE.store(0, Ordering::Relaxed);
        XR_SUCCESS
    }
    extern "C" fn first(_: u64, _: f32) -> i32 {
        101
    }
    extern "C" fn second(_: u64, hz: f32) -> i32 {
        if hz == 72.0 {
            102
        } else {
            -1
        }
    }
    extern "C" fn get_rate(_: u64, _: *mut f32) -> i32 {
        103
    }
    extern "C" fn gipa(inst: u64, name: *const c_char, out: *mut usize) -> i32 {
        // SAFETY: the bridge's NUL-terminated name.
        let name = unsafe { CStr::from_ptr(name) }.to_str().unwrap();
        let f = match (inst, name) {
            (_, "xrCreateInstance") => create as *const () as usize,
            (i, _) if i == 0 || i != LIVE.load(Ordering::Relaxed) => return XR_ERROR_HANDLE_INVALID,
            (_, "xrDestroyInstance") => destroy as *const () as usize,
            (1, "xrRequestDisplayRefreshRateFB") => first as *const () as usize,
            (2, "xrRequestDisplayRefreshRateFB") => second as *const () as usize,
            (1, "xrGetDisplayRefreshRateFB") => get_rate as *const () as usize,
            _ => return XR_ERROR_FUNCTION_UNSUPPORTED,
        };
        // SAFETY: the bridge's out-pointer.
        unsafe { out.write(f) };
        XR_SUCCESS
    }

    let rt = Runtime::new(cordial_guest::Options::default());
    let get = rt.register("xrGetInstanceProcAddr", get_instance_proc_addr(gipa as *const () as usize));
    let call = |f: u64, x: &[u64], v: &[[u64; 2]]| cordial_guest::guest_call(&rt, f, x, v).unwrap().x0 as i32;
    let fetch = |inst: u64, name: &CStr| {
        let mut f = 0u64;
        assert_eq!(call(get, &[inst, name.as_ptr() as u64, &mut f as *mut u64 as u64], &[]), XR_SUCCESS);
        f
    };
    let mut info = [0u64; 41];
    info[0] = 3; // XR_TYPE_INSTANCE_CREATE_INFO
    let mut inst = 0u64;
    let made = [info.as_ptr() as u64, &mut inst as *mut u64 as u64];
    let hz = [[72f32.to_bits() as u64, 0]];

    let create = fetch(0, c"xrCreateInstance");
    assert_eq!(call(create, &made, &[]), XR_SUCCESS);
    let destroy = fetch(1, c"xrDestroyInstance");
    let request = fetch(1, c"xrRequestDisplayRefreshRateFB");
    let rate = fetch(1, c"xrGetDisplayRefreshRateFB");
    assert_eq!(call(request, &[7], &hz), 101);
    assert_eq!(call(rate, &[7, 0], &[]), 103);

    assert_eq!(call(destroy, &[1], &[]), XR_SUCCESS);
    assert_eq!(call(request, &[7], &hz), XR_ERROR_HANDLE_INVALID);
    assert_eq!(call(destroy, &[1], &[]), XR_ERROR_HANDLE_INVALID);

    assert_eq!(call(create, &made, &[]), XR_SUCCESS, "the loader's own commands work with no instance");
    assert_eq!(call(request, &[7], &hz), 102);
    assert_eq!(call(rate, &[7, 0], &[]), XR_ERROR_FUNCTION_UNSUPPORTED);
    assert_eq!(fetch(2, c"xrRequestDisplayRefreshRateFB"), request, "one stub per command");
    assert_eq!(call(destroy, &[2], &[]), XR_SUCCESS);
    assert_eq!(call(request, &[7], &hz), XR_ERROR_HANDLE_INVALID);
}

/// The same through the host's loader and runtime, with an extension command,
/// which the loader hands out as the runtime's own function and so does go
/// stale.
#[test]
#[ignore = "needs a host OpenXR loader and a runtime with a headset"]
fn a_kept_pointer_follows_a_real_runtime() {
    let host = host_export("xrGetInstanceProcAddr").expect("an OpenXR loader");
    let rt = Runtime::new(cordial_guest::Options::default());
    let get = rt.register("xrGetInstanceProcAddr", get_instance_proc_addr(host));
    let call = |f: u64, x: &[u64]| cordial_guest::guest_call(&rt, f, x, &[]).unwrap().x0 as i32;
    let fetch = |inst: u64, name: &CStr| {
        let mut f = 0u64;
        assert_eq!(call(get, &[inst, name.as_ptr() as u64, &mut f as *mut u64 as u64]), XR_SUCCESS, "{name:?}");
        f
    };

    let names = [c"XR_KHR_vulkan_enable2".as_ptr()];
    let mut info = [0u64; 41];
    info[0] = 3; // XR_TYPE_INSTANCE_CREATE_INFO
    let app = off("XrInstanceCreateInfo", "applicationInfo");
    info[app / 8] = u64::from_le_bytes(*b"cordial\0"); // applicationName
    info[(app + 264) / 8] = (1 << 48) | 26; // apiVersion 1.0.26
    info[off("XrInstanceCreateInfo", "enabledExtensionCount") / 8] = 1;
    info[off("XrInstanceCreateInfo", "enabledExtensionNames") / 8] = names.as_ptr() as u64;

    let mut inst = 0u64;
    let made = [info.as_ptr() as u64, &mut inst as *mut u64 as u64];
    let create = fetch(0, c"xrCreateInstance");
    assert_eq!(call(create, &made), XR_SUCCESS);
    let first = inst;
    let destroy = fetch(first, c"xrDestroyInstance");
    let system = fetch(first, c"xrGetSystem");
    let needs = fetch(first, c"xrGetVulkanGraphicsRequirements2KHR");

    // XrSystemGetInfo for a head-mounted display, and
    // XrGraphicsRequirementsVulkan2KHR.
    let wanted = [4u64, 0, 1];
    let ask = |inst: u64| {
        let mut id = 0u64;
        assert_eq!(call(system, &[inst, wanted.as_ptr() as u64, &mut id as *mut u64 as u64]), XR_SUCCESS);
        let mut out = [1_000_025_002u64, 0, 0, 0];
        (call(needs, &[inst, id, out.as_mut_ptr() as u64]), id)
    };
    let (r, id) = ask(first);
    assert_eq!(r, XR_SUCCESS);

    assert_eq!(call(destroy, &[first]), XR_SUCCESS);
    let mut out = [1_000_025_002u64, 0, 0, 0];
    assert_eq!(call(needs, &[first, id, out.as_mut_ptr() as u64]), XR_ERROR_HANDLE_INVALID);

    assert_eq!(call(create, &made), XR_SUCCESS);
    assert_eq!(ask(inst).0, XR_SUCCESS, "the pointer kept from the first instance");
    assert_eq!(call(destroy, &[inst]), XR_SUCCESS);
}

/// Issue 154: the engine must get the level eyes, or the runtime's own when
/// run with `CORDIAL_XR_PARALLEL_VIEWS=0`, and its submission must reach the
/// runtime bit for bit. The control gives both eyes the left's field of view.
#[test]
fn each_eye_reaches_the_runtime_as_given() {
    use views::{odd_eyes, View};

    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Submitted {
        time: i64,
        space: u64,
        eyes: [(u64, [i32; 4], u32, View); 2],
    }
    static GOT: Mutex<Option<Submitted>> = Mutex::new(None);
    const SPACE: u64 = 0x5bace;
    const TIME: i64 = 0x1234_5678_9abc;

    extern "C" fn locate(s: u64, info: *const u64, _: *mut u64, cap: u32, n: *mut u32, out: *mut u8) -> i32 {
        // SAFETY: the guest's XrViewLocateInfo, count and XrView array.
        unsafe {
            let asked = (s, *info.add(3) as i64, *info.add(4), cap);
            assert_eq!(asked, (7, TIME, SPACE, 2));
            n.write(2);
            for (i, v) in odd_eyes().into_iter().enumerate() {
                out.add(i * views::VIEW_SIZE + views::VIEW_POSE).cast::<View>().write(v);
            }
        }
        XR_SUCCESS
    }
    extern "C" fn end(_: u64, info: usize) -> i32 {
        // SAFETY: the guest's XrFrameEndInfo and all it points at.
        unsafe {
            let layer = **((info + off("XrFrameEndInfo", "layers")) as *const *const usize);
            let views = *((layer + off("XrCompositionLayerProjection", "views")) as *const usize);
            let eye = |i: usize| {
                let v = views + i * 96;
                (
                    *((v + 64) as *const u64),
                    *((v + 72) as *const [i32; 4]),
                    *((v + 88) as *const u32),
                    *((v + 16) as *const View),
                )
            };
            *GOT.lock().unwrap() = Some(Submitted {
                time: *((info + off("XrFrameEndInfo", "displayTime")) as *const i64),
                space: *((layer + off("XrCompositionLayerProjection", "space")) as *const u64),
                eyes: [eye(0), eye(1)],
            });
        }
        XR_SUCCESS
    }

    if let Some(why) = crate::guest::vk::layout_gate_cannot_compile() {
        println!("skipped: {why}");
        return;
    }
    let dir = std::env::temp_dir().join(format!("cordial-xr-frame-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (src, obj) = (dir.join("frame.c"), dir.join("frame.o"));
    std::fs::write(&src, include_str!("frame.c")).unwrap();
    // No vectoriser and no stack guard: the function is taken out of the
    // object on its own, so it may not need a relocation.
    let out = Command::new("clang")
        .args(["--target=aarch64-linux-android26", "-ffreestanding", "-nostdlibinc", "-std=c11", "-O1"])
        .args(["-fno-vectorize", "-fno-slp-vectorize", "-fno-stack-protector", "-c", "-I"])
        .arg(include_dirs().0)
        .arg(&src)
        .arg("-o")
        .arg(&obj)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let code: Vec<u8> = elf_words(&obj, "cordial_xr_frame").into_iter().flat_map(u64::to_le_bytes).collect();
    let _ = std::fs::remove_dir_all(&dir);
    let code = cordial_guest::Mapping::with_contents(&code, 0);

    let rt = Runtime::new(cordial_guest::Options::default());
    let stub = |name, host| rt.register(name, handler(&rt, name, host));
    let locate = stub("xrLocateViews", locate as *const () as usize);
    let end = stub("xrEndFrame", end as *const () as usize);
    let frame = |one_fov: u64| {
        let mut f = [0u64; 128];
        f[..6].copy_from_slice(&[locate, end, 7, SPACE, TIME as u64, one_fov]);
        let r = cordial_guest::guest_call(&rt, code.addr(), &[f.as_mut_ptr() as u64], &[]).unwrap().x0 as i32;
        assert_eq!(r, XR_SUCCESS);
        GOT.lock().unwrap().take().unwrap()
    };

    let located = odd_eyes();
    let eyes = if views::wanted_parallel() { views::parallel(located).unwrap() } else { located };
    let want = |views: [View; 2]| Submitted {
        time: TIME,
        space: SPACE,
        eyes: [(0x5c, [0, 3, 2160, 2100], 0, views[0]), (0x5c, [8, 4, 2159, 2101], 1, views[1])],
    };
    let got = frame(0);
    println!("runtime located:  {}", views::pair_text(&located));
    println!("runtime received: {}", views::pair_text(&[got.eyes[0].3, got.eyes[1].3]));
    assert_eq!(got, want(eyes));
    assert_eq!(views::compared(TIME, SPACE, &eyes), "as the runtime located them");

    let mixed = [eyes[0], View { fov: eyes[0].fov, ..eyes[1] }];
    let got = frame(1);
    assert_eq!(got, want(mixed));
    assert_ne!(got, want(eyes), "the control");
    assert!(views::compared(TIME, SPACE, &mixed).starts_with("NOT as located"));
    assert!(views::compared(TIME + 1_000_000, SPACE, &eyes).starts_with("not located for this time"));
}

/// An EXITING the runtime chose is kept from the engine; one the engine asked for
/// is not.
#[test]
fn an_exit_the_runtime_chose_is_not_the_engines_to_handle() {
    let state = off("XrEventDataSessionStateChanged", "state");
    let seen = |asked: bool| {
        let mut ev = [0u64; 8];
        // SAFETY: `ev` is longer than XrEventDataSessionStateChanged.
        unsafe {
            *ev.as_mut_ptr().cast::<u32>() = 18;
            *ev.as_mut_ptr().byte_add(state).cast::<i32>() = 8;
            frames::ENGINE_ASKED_TO_EXIT.store(asked, Ordering::Relaxed);
            frames::note_event(ev.as_mut_ptr() as u64);
        }
        ev[0] as u32
    };
    assert_eq!(seen(true), 18);
    assert_eq!(seen(false), 16);
}
