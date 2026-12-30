//! What the engine is told: ETC2 is supported, where the driver says it is not.

use super::{
    chain_find, disabled, etc_format_on, forced, largest_device_local_heap, memory_properties, ran_out_marker, rd,
    trace, FEATURE_BC, H_FEATURES, H_FEATURES2, H_FORMAT_PROPS2, H_IMAGE_FORMAT_PROPS, H_IMAGE_FORMAT_PROPS2,
    VK_ERROR_FORMAT_NOT_SUPPORTED, VK_ERROR_INITIALIZATION_FAILED, VK_SUCCESS,
};
use crate::ffi_util::fn_from_address;
use std::ffi::c_void;
use std::path::Path;
use std::sync::Mutex;

pub(super) const ST_PHYSICAL_DEVICE_FEATURES_2: u32 = 1_000_059_000;

const ST_FORMAT_PROPERTIES_3: u32 = 1_000_360_000;

pub(super) const FEATURE_COUNT: usize = 55;

pub(super) const FEATURE_ETC2: usize = 20;

const FEATURE_ASTC_LDR: usize = 21;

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

pub(super) const IMAGE_CREATE_CUBE_COMPATIBLE: u32 = 0x10;

const EMULATED_CREATE_FLAGS: u32 = IMAGE_CREATE_MUTABLE_FORMAT | IMAGE_CREATE_CUBE_COMPATIBLE;

pub(super) const IMAGE_TILING_OPTIMAL: u32 = 0;

const SAMPLE_COUNT_1: u32 = 0x1;

/// Whether to emulate on a device whose `textureCompressionETC2` is `native`.
/// Gated on that bit, which the engine reads, not on the vendor id as ADR-046's
/// NVIDIA workarounds are (ADR-049).
pub(super) fn should_emulate(native: bool, forced: bool) -> bool {
    !native || forced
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
pub(super) fn bc_wanted(vram: Option<u64>, force: bool, off: bool, ran_out: bool) -> bool {
    !off && (force || ran_out || vram.is_none_or(|v| v < BC_BELOW_VRAM))
}

pub(super) fn ran_out_before(marker: &Path, card: &str) -> bool {
    std::fs::read_to_string(marker).is_ok_and(|s| s.trim() == card)
}

pub(super) fn wr<T: Copy>(base: *mut c_void, offset: usize, value: T) {
    // SAFETY: not checked here. Every caller must pass a Vulkan structure and an offset
    // inside it, from the 64-bit layout in the Vulkan headers.
    unsafe { std::ptr::write_unaligned((base as *mut u8).add(offset) as *mut T, value) }
}

pub(super) fn host_features(pd: *mut c_void) -> Option<[u32; FEATURE_COUNT]> {
    let f: extern "C" fn(*mut c_void, *mut u32) =
        // SAFETY: the specification's signature for this name.
        unsafe { fn_from_address(crate::android::vulkan::host_instance_proc(c"vkGetPhysicalDeviceFeatures")) }?;
    let mut feats = [0u32; FEATURE_COUNT];
    f(pd, feats.as_mut_ptr());
    Some(feats)
}

pub fn emulate_for(pd: *mut c_void) -> bool {
    decide(pd).0
}

/// Whether ETC2 on this physical device is re-encoded as BC rather than
/// decoded to RGBA8. Only ever true where it is emulated at all.
pub(super) fn bc_for(pd: *mut c_void) -> bool {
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
            let ran_out = e && crate::android::vulkan::card_id(pd).is_some_and(|card| ran_out_before(&marker, &card));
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

pub(super) extern "C" fn get_features(pd: *mut c_void, out: *mut u32) {
    let Some(f) = H_FEATURES.get() else {
        return;
    };
    f(pd, out);
    if out.is_null() {
        return;
    }
    patch_features(pd, out as *mut c_void, "vkGetPhysicalDeviceFeatures");
}

pub(super) extern "C" fn get_features2(pd: *mut c_void, out: *mut c_void) {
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

pub(super) extern "C" fn get_format_props2(pd: *mut c_void, format: u32, out: *mut c_void) {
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

pub(super) fn image_request_ok(tiling: u32, usage: u32, flags: u32) -> bool {
    tiling == IMAGE_TILING_OPTIMAL && usage & !EMULATED_USAGE == 0 && flags & !EMULATED_CREATE_FLAGS == 0
}

pub(super) type ImageFormatPropsFn = extern "C" fn(*mut c_void, u32, u32, u32, u32, u32, *mut c_void) -> i32;

pub(super) extern "C" fn get_image_format_props(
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

pub(super) extern "C" fn get_image_format_props2(pd: *mut c_void, info: *const c_void, out: *mut c_void) -> i32 {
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
pub(super) fn strip_with(emulate: bool, bc: bool, info: *const c_void) -> Option<Stripped> {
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
