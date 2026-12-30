use super::*;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Defined data symbols of a little-endian ELF relocatable, 64- or
/// 32-bit (the i686 control), by name.
fn elf_symbols(path: &Path) -> HashMap<String, Vec<u8>> {
    let d = std::fs::read(path).unwrap();
    let u16_at = |o: usize| u16::from_le_bytes(d[o..o + 2].try_into().unwrap()) as usize;
    let u32_at = |o: usize| u32::from_le_bytes(d[o..o + 4].try_into().unwrap()) as usize;
    let u64_at = |o: usize| u64::from_le_bytes(d[o..o + 8].try_into().unwrap()) as usize;
    let wide = d[4] == 2;
    let word = |o: usize| if wide { u64_at(o) } else { u32_at(o) };
    let (shoff, shentsize, shnum) =
        if wide { (u64_at(0x28), u16_at(0x3a), u16_at(0x3c)) } else { (u32_at(0x20), u16_at(0x2e), u16_at(0x30)) };
    // (type, offset, size, link) of section i.
    let sec = |i: usize| {
        let b = shoff + i * shentsize;
        if wide {
            (u32_at(b + 4), u64_at(b + 24), u64_at(b + 32), u32_at(b + 40))
        } else {
            (u32_at(b + 4), u32_at(b + 16), u32_at(b + 20), u32_at(b + 24))
        }
    };
    let symsize = if wide { 24 } else { 16 };
    let mut out = HashMap::new();
    for i in 0..shnum {
        let (ty, off, size, link) = sec(i);
        if ty != 2 {
            continue;
        }
        let (_, stroff, _, _) = sec(link);
        for k in 0..size / symsize {
            let e = off + k * symsize;
            let (name_off, shndx, value, sz) = if wide {
                (u32_at(e), u16_at(e + 6), word(e + 8), word(e + 16))
            } else {
                (u32_at(e), u16_at(e + 14), word(e + 4), word(e + 8))
            };
            if shndx == 0 || shndx >= 0xff00 || sz == 0 {
                continue;
            }
            let s = stroff + name_off;
            let end = s + d[s..].iter().position(|&b| b == 0).unwrap();
            let name = String::from_utf8_lossy(&d[s..end]).into_owned();
            let (sty, soff, _, _) = sec(shndx);
            let bytes = if sty == 8 { vec![0; sz] } else { d[soff + value..soff + value + sz].to_vec() };
            out.insert(name, bytes);
        }
    }
    out
}

/// The Vulkan headers the probe compiles against: `CORDIAL_VK_INCLUDE`,
/// or the host's.
fn include_dir() -> PathBuf {
    PathBuf::from(std::env::var("CORDIAL_VK_INCLUDE").unwrap_or_else(|_| "/usr/include".into()))
}

fn compile_probe(target: &str, dir: &Path) -> HashMap<String, Vec<u8>> {
    let inc = dir.join(format!("inc-{target}"));
    std::fs::create_dir_all(&inc).unwrap();
    for sub in ["vulkan", "vk_video"] {
        let link = inc.join(sub);
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(include_dir().join(sub), &link).unwrap();
    }
    let src = dir.join("probe.c");
    std::fs::write(&src, include_str!("guest_vk_probe.c")).unwrap();
    let obj = dir.join(format!("probe-{target}.o"));
    let out = Command::new("clang")
        .args([&format!("--target={target}"), "-ffreestanding", "-nostdlibinc", "-std=c11", "-w", "-c"])
        .arg("-I")
        .arg(&inc)
        .arg(&src)
        .arg("-o")
        .arg(&obj)
        .output()
        .expect("clang, which building Cordial already requires");
    assert!(
        out.status.success(),
        "the probe did not compile for {target} against {}: {}",
        include_dir().display(),
        String::from_utf8_lossy(&out.stderr)
    );
    elf_symbols(&obj)
}

/// Labels for the probe's words and bitfield images, from its source.
fn labels() -> (Vec<String>, Vec<String>) {
    let (mut words, mut bfs) = (Vec::new(), Vec::new());
    for line in include_str!("guest_vk_probe.c").lines().map(str::trim) {
        if let Some(r) = line.strip_prefix("S(") {
            let t = r.split(',').next().unwrap();
            words.extend([format!("sizeof({t})"), format!("alignof({t})"), format!("sType of {t}")]);
        } else if let Some(r) = line.strip_prefix("M(") {
            words.push(format!("offsetof({}", r.trim_end_matches(')').to_string() + ")"));
        } else if let Some(r) = line.strip_prefix("BF(") {
            let f: Vec<&str> = r.trim_end_matches(')').split(", ").collect();
            bfs.push(format!("{}.{}:{}", f[1], f[2], f[3]));
        }
    }
    words.push("terminator".into());
    (words, bfs)
}

fn words(o: &HashMap<String, Vec<u8>>) -> Vec<u64> {
    o["cordial_vk_probe"].chunks(8).map(|c| u64::from_le_bytes(c.try_into().unwrap())).collect()
}

fn differences(a: &HashMap<String, Vec<u8>>, b: &HashMap<String, Vec<u8>>) -> Vec<String> {
    let (lw, lb) = labels();
    let (wa, wb) = (words(a), words(b));
    assert_eq!(wa.len(), lw.len(), "probe words and labels disagree");
    let mut d: Vec<String> = lw
        .iter()
        .zip(wa.iter().zip(&wb))
        .filter(|(_, (x, y))| x != y)
        .map(|(l, (x, y))| format!("{l}: {x} against {y}"))
        .collect();
    for (i, l) in lb.iter().enumerate() {
        let k = format!("cordial_vk_bf_{i}");
        if a[&k] != b[&k] {
            d.push(format!("bitfield {l}: {:02x?} against {:02x?}", a[&k], b[&k]));
        }
    }
    d
}

/// Every struct the guest could hand the host must lay out identically. The
/// i686 control must differ, or the diff could be comparing nothing.
#[test]
fn layout_gate() {
    // The probe asserts the header version the table was generated from, so
    // other headers are skipped. `CORDIAL_VK_INCLUDE` points at matching
    // ones.
    let host = std::fs::read_to_string(include_dir().join("vulkan/vulkan_core.h")).ok().and_then(|h| {
        h.lines()
            .find_map(|l| l.strip_prefix("#define VK_HEADER_VERSION "))
            .and_then(|v| v.trim().parse::<u32>().ok())
    });
    if host != Some(table::HEADER_VERSION) {
        println!(
            "layout gate skipped: headers at {} are VK_HEADER_VERSION {:?}, the table was generated from {}",
            include_dir().display(),
            host,
            table::HEADER_VERSION
        );
        return;
    }
    if let Some(why) = super::layout_gate_cannot_compile() {
        println!("layout gate skipped: {why}");
        return;
    }
    let dir = std::env::temp_dir().join(format!("cordial-vk-gate-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let arm = compile_probe("aarch64-linux-android26", &dir);
    let x86 = compile_probe("x86_64-linux-gnu", &dir);
    let i686 = compile_probe("i686-linux-gnu", &dir);
    let (lw, lb) = labels();
    let types = lw.iter().filter(|l| l.starts_with("sizeof(")).count();
    let d = differences(&arm, &x86);
    let control = differences(&arm, &i686);
    println!(
        "layout gate: VK_HEADER_VERSION {}, vulkan_core.h, vulkan_android.h, vulkan_wayland.h at {}",
        table::HEADER_VERSION,
        include_dir().display()
    );
    println!("layout gate: {types} structs and unions, {} words, {} bitfield images", lw.len() - 1, lb.len());
    println!("layout gate: aarch64-linux-android26 against x86_64-linux-gnu: {} differences", d.len());
    for x in &d {
        println!("  {x}");
    }
    println!(
        "layout gate: control, aarch64-linux-android26 against i686-linux-gnu: {} differences, e.g. {}",
        control.len(),
        control.first().map_or("", String::as_str)
    );
    let _ = std::fs::remove_dir_all(&dir);
    assert!(d.is_empty(), "{} layout differences", d.len());
    assert!(control.len() > 100, "the control found only {} differences", control.len());

    // The generated sizes and callback offsets are these headers' too.
    let w = words(&x86);
    let mut size_of = HashMap::new();
    let mut stype_of = HashMap::new();
    let mut offset_of = HashMap::new();
    for (i, l) in lw.iter().enumerate() {
        if let Some(t) = l.strip_prefix("sizeof(").and_then(|r| r.strip_suffix(')')) {
            size_of.insert(t.to_owned(), w[i] as usize);
            stype_of.insert(t.to_owned(), w[i + 2]);
        } else if let Some(r) = l.strip_prefix("offsetof(").and_then(|r| r.strip_suffix(')')) {
            offset_of.insert(r.to_owned(), w[i] as usize);
        }
    }
    for &(st, name, size) in &table::STYPE_SIZES {
        assert_eq!(size_of.get(name), Some(&size), "{name}'s generated size");
        assert_eq!(stype_of.get(name), Some(&(st as u64)), "{name}'s generated sType");
    }
    // translate_chain reads sType at 0 and pNext at 8 of any link.
    for (t, &st) in &stype_of {
        if st != u64::MAX {
            assert_eq!(offset_of.get(&format!("{t}, sType")), Some(&0), "{t}.sType");
            assert_eq!(offset_of.get(&format!("{t}, pNext")), Some(&8), "{t}.pNext");
        }
    }
    for &(s, _, off, m, _) in &table::PFN_MEMBERS {
        assert_eq!(offset_of.get(&format!("{s}, {m}")), Some(&off), "{s}.{m}'s generated offset");
    }
}

#[test]
fn the_table_is_whole() {
    let mut seen = std::collections::HashSet::new();
    for (n, _, _) in &table::VK {
        assert!(seen.insert(*n), "{n} twice");
    }
    for n in [
        "vkGetInstanceProcAddr",
        "vkGetDeviceProcAddr",
        "vkCreateInstance",
        "vkCreateAndroidSurfaceKHR",
        "vkQueuePresentKHR",
        "vkCreateSwapchainKHR",
    ] {
        assert!(signatures().contains_key(n), "{n} missing");
    }
    assert!(table::CHAIN_ARGS.iter().all(|r| !r.3), "a callback-carrying array argument appeared");
    // Every callback member has a signature to build its entry from.
    for &(_, _, _, _, pfn) in &table::PFN_MEMBERS {
        assert!(callback_sig(pfn).is_some(), "{pfn}");
    }
    assert!(table::STYPE_SIZES.windows(2).all(|w| w[0].0 < w[1].0), "sType table not sorted and unique");
}

/// arm64 code in a mapping of its own, for the translator to read.
fn guest_code(words: &[u32]) -> cordial_guest::Mapping {
    let bytes: Vec<u8> = words.iter().flat_map(|w| w.to_le_bytes()).collect();
    cordial_guest::Mapping::with_contents(&bytes, 0)
}

const RET: u32 = 0xd65f_03c0;

/// The guest's allocation callbacks, called by the host as its own: each
/// function becomes an entry into guest code, the copy is stable across
/// calls, and the guest's struct is not written.
#[test]
fn allocator_callbacks_reach_guest_code() {
    let rt = Runtime::new(cordial_guest::Options::default());
    // pfnAllocation: return size + alignment. add x0, x1, x2; ret
    let alloc = guest_code(&[0x8b02_0020, RET]);
    // pfnFree: nothing. ret
    let free = guest_code(&[RET]);
    let g: [u64; 6] = [0x1234, alloc.addr(), 0, free.addr(), 0, 0];
    let h = allocator(&rt, g.as_ptr() as u64).unwrap();
    assert_ne!(h, g.as_ptr() as u64);
    assert_eq!(allocator(&rt, g.as_ptr() as u64).unwrap(), h, "one copy per allocator");
    // SAFETY: the copy this layer made.
    let hc = unsafe { (h as *const [u64; 6]).read() };
    assert_eq!(hc[0], 0x1234, "pUserData passes through");
    assert_eq!((hc[2], hc[4], hc[5]), (0, 0, 0), "absent optional functions stay absent");
    assert_ne!(hc[1], g[1], "pfnAllocation must not be the guest's arm64 address");
    for i in 0..1000u64 {
        // SAFETY: a host entry with PFN_vkAllocationFunction's signature.
        let f: extern "C" fn(*mut c_void, usize, usize, i32) -> *mut c_void =
            unsafe { std::mem::transmute(hc[1] as usize) };
        assert_eq!(f(std::ptr::null_mut(), 1000 + i as usize, 64, 1) as u64, 1064 + i);
        // SAFETY: as above, PFN_vkFreeFunction.
        let fr: extern "C" fn(*mut c_void, *mut c_void) = unsafe { std::mem::transmute(hc[3] as usize) };
        fr(std::ptr::null_mut(), std::ptr::null_mut());
    }
    assert_eq!(g, [0x1234, alloc.addr(), 0, free.addr(), 0, 0]);
}

/// A callback deep in a chain is translated, and the tail beyond it stays the
/// guest's own.
#[test]
fn a_callback_deep_in_a_chain_is_translated() {
    let rt = Runtime::new(cordial_guest::Options::default());
    // PFN_vkDebugUtilsMessengerCallbackEXT: return messageTypes. mov w0, w1; ret
    let cb = guest_code(&[0x2a01_03e0, RET]);
    let tail = [1000061000u64 /* VK_STRUCTURE_TYPE_VALIDATION_FLAGS_EXT */, 0, 0, 0];
    let mut messenger = [0u64; 6];
    messenger[0] = 1000128004; // VK_STRUCTURE_TYPE_DEBUG_UTILS_MESSENGER_CREATE_INFO_EXT
    messenger[1] = tail.as_ptr() as u64;
    messenger[4] = cb.addr(); // pfnUserCallback, offset 32
    messenger[5] = 0x5555; // pUserData
    let mut features = [0u64; 6];
    features[0] = 1000247000; // VK_STRUCTURE_TYPE_VALIDATION_FEATURES_EXT, 48 bytes
    features[1] = messenger.as_ptr() as u64;
    let mut info = [0u64; 8];
    info[0] = 1; // VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO
    info[1] = features.as_ptr() as u64;
    info[2] = 7; // flags, to see it copied
    let before = (info, features, messenger);
    let mut keep = Vec::new();
    // SAFETY: a well-formed chain of ours.
    let h = unsafe { translate_chain(&rt, "vkCreateInstance", info.as_ptr() as u64, &mut keep) }.unwrap();
    assert_ne!(h, info.as_ptr() as u64);
    // SAFETY: the copies in `keep`.
    unsafe {
        let hi = h as *const u64;
        assert_eq!((hi.read(), hi.add(2).read()), (1, 7));
        let hf = hi.add(1).read() as *const u64;
        assert_ne!(hf as u64, features.as_ptr() as u64);
        assert_eq!(hf.read(), 1000247000);
        let hm = hf.add(1).read() as *const u64;
        assert_ne!(hm as u64, messenger.as_ptr() as u64);
        assert_eq!(hm.add(1).read(), tail.as_ptr() as u64, "the tail is the guest's own");
        assert_eq!(hm.add(5).read(), 0x5555);
        let f: extern "C" fn(i32, u32, *const c_void, *mut c_void) -> u32 =
            std::mem::transmute(hm.add(4).read() as usize);
        assert_eq!(f(0x10, 0x4, std::ptr::null(), std::ptr::null_mut()), 0x4);
    }
    assert_eq!((info, features, messenger), before, "the guest's chain was written");

    // Nothing to translate: the guest's pointer, untouched.
    let plain = [1u64, tail.as_ptr() as u64, 0, 0, 0, 0, 0, 0];
    // SAFETY: as above.
    let p = unsafe { translate_chain(&rt, "vkCreateInstance", plain.as_ptr() as u64, &mut keep) }.unwrap();
    assert_eq!(p, plain.as_ptr() as u64);

    // A driver-loading list is refused by name.
    let list = [1000459001u64, 0, 0, 0, 0];
    let mut info2 = [0u64; 8];
    info2[0] = 1;
    info2[1] = list.as_ptr() as u64;
    // SAFETY: as above.
    match unsafe { translate_chain(&rt, "vkCreateInstance", info2.as_ptr() as u64, &mut keep) } {
        Err(Fault::Unsupported { why, .. }) => assert!(why.contains("VkDirectDriverLoadingListLUNARG"), "{why}"),
        other => panic!("not refused: {other:?}"),
    }
}

/// The whole path on the real host, every call through a generated stub:
/// `cargo test -p cordial-runtime --lib guest_vk -- --ignored --nocapture`.
#[test]
#[ignore = "needs a Vulkan driver on the host"]
fn guest_vulkan_reaches_the_host_gpu() {
    let rt = Runtime::new(cordial_guest::Options::default());
    let native = crate::android::vulkan::get_instance_proc_addr_symbol().expect("host Vulkan") as usize;
    let gipa = rt.register("vkGetInstanceProcAddr", get_instance_proc_addr(native));
    let call = |pc: u64, a: &[u64]| cordial_guest::guest_call(&rt, pc, a, &[]).unwrap().x0;
    let proc = |inst: u64, n: &CStr| {
        let s = call(gipa, &[inst, n.as_ptr() as u64]);
        assert!(rt.stub_name(s).is_some(), "{n:?} came back as {s:#x}, not a guest stub");
        s
    };

    // The messenger's callback counts its calls through pUserData:
    // ldr x8, [x3]; add x8, x8, #1; str x8, [x3]; mov w0, wzr; ret
    let cb = guest_code(&[0xf940_0068, 0x9100_0508, 0xf900_0068, 0x2a1f_03e0, RET]);
    let mut calls = 0u64;
    let messenger: [u64; 6] = [1000128004, 0, 0x1111 << 32, 0x7, cb.addr(), &mut calls as *mut u64 as u64];
    let app: [u64; 6] = [0, 0, 0, 0, 0, ((1u64 << 22) | (1 << 12)) << 32];
    let exts = [c"VK_EXT_debug_utils".as_ptr() as u64];
    let info: [u64; 8] = [1, messenger.as_ptr() as u64, 0, app.as_ptr() as u64, 0, 0, 1, exts.as_ptr() as u64];
    let mut inst = 0u64;
    let r = call(proc(0, c"vkCreateInstance"), &[info.as_ptr() as u64, 0, &mut inst as *mut u64 as u64]);
    println!("vkCreateInstance -> {} (instance {inst:#x}), messenger callback ran {calls} times", r as i32);
    assert_eq!(r as i32, 0);

    let enumerate = proc(inst, c"vkEnumeratePhysicalDevices");
    let mut n = 0u32;
    assert_eq!(call(enumerate, &[inst, &mut n as *mut u32 as u64, 0]) as i32, 0);
    let mut devs = vec![0u64; n as usize];
    assert_eq!(call(enumerate, &[inst, &mut n as *mut u32 as u64, devs.as_mut_ptr() as u64]) as i32, 0);
    let props_fn = proc(inst, c"vkGetPhysicalDeviceProperties");
    let mut chosen = None;
    for &d in &devs {
        let mut p = vec![0u8; 1024];
        call(props_fn, &[d, p.as_mut_ptr() as u64]);
        let vendor = u32::from_le_bytes(p[8..12].try_into().unwrap());
        let ty = u32::from_le_bytes(p[16..20].try_into().unwrap());
        let name = CStr::from_bytes_until_nul(&p[20..276]).unwrap().to_string_lossy().into_owned();
        println!("physical device {d:#x}: vendor {vendor:#06x}, type {ty}, {name}");
        if ty == 2 && chosen.is_none() {
            chosen = Some((d, name));
        }
    }
    let (dev, name) = chosen.expect("a discrete GPU");

    let qfp = proc(inst, c"vkGetPhysicalDeviceQueueFamilyProperties");
    let mut nq = 0u32;
    call(qfp, &[dev, &mut nq as *mut u32 as u64, 0]);
    let mut fams = vec![[0u32; 6]; nq as usize];
    call(qfp, &[dev, &mut nq as *mut u32 as u64, fams.as_mut_ptr() as u64]);
    let family = fams.iter().position(|f| f[0] & 1 != 0).expect("a graphics queue") as u64;
    let priority = 1.0f32;
    let queue: [u64; 5] = [2, 0, family << 32, 1, &priority as *const f32 as u64];
    let dinfo: [u64; 9] = [3, 0, 1 << 32, queue.as_ptr() as u64, 0, 0, 0, 0, 0];
    let mut device = 0u64;
    let r = call(proc(inst, c"vkCreateDevice"), &[dev, dinfo.as_ptr() as u64, 0, &mut device as *mut u64 as u64]);
    println!("vkCreateDevice on {name} -> {} (device {device:#x})", r as i32);
    assert_eq!(r as i32, 0);
    let gdpa = proc(inst, c"vkGetDeviceProcAddr");
    let destroy = call(gdpa, &[device, c"vkDestroyDevice".as_ptr() as u64]);
    assert!(rt.stub_name(destroy).is_some());
    call(destroy, &[device, 0]);
    call(proc(inst, c"vkDestroyInstance"), &[inst, 0]);
    assert!(calls > 0, "the loader's messages never reached the guest callback");
}
