//! The graphics card: what Cordial says about it and the fixes a driver needs.

#[cfg(all(feature = "vr", target_arch = "x86_64"))]
use super::CREATED_DEVICE;
use super::{host, report_create_failure, HOST_INSTANCE, PHYSICAL_DEVICE, VK_ERROR_INITIALIZATION_FAILED, VK_SUCCESS};
use crate::ffi_util::{fn_from_address, HostFn};
use std::ffi::{c_void, CStr};
use std::sync::OnceLock;

/// `vkCreateDevice`, forwarded unchanged after noting which physical device it
/// was called against.
/// The family of the first queue a `VkDeviceCreateInfo` asks for.
fn first_queue_family(create_info: *const c_void) -> Option<u32> {
    if create_info.is_null() {
        return None;
    }
    // SAFETY: the caller passes a valid `VkDeviceCreateInfo`, and only documented
    // fields are read. C layout: `queueCreateInfoCount` at 20, the array pointer
    // at 24, `queueFamilyIndex` at 20 in an element.
    unsafe {
        let base = create_info as *const u8;
        let count = std::ptr::read_unaligned(base.add(20) as *const u32);
        let infos = std::ptr::read_unaligned(base.add(24) as *const *const u8);
        (count > 0 && !infos.is_null()).then(|| std::ptr::read_unaligned(infos.add(20) as *const u32))
    }
}

pub(super) extern "C" fn vk_create_device(
    physical_device: *mut c_void,
    create_info: *const c_void,
    allocator: *const c_void,
    device_out: *mut *mut c_void,
) -> i32 {
    let Some(f) = HOST_CREATE_DEVICE.get() else { return VK_ERROR_INITIALIZATION_FAILED };
    PHYSICAL_DEVICE.store(physical_device as usize, std::sync::atomic::Ordering::Relaxed);
    announce_physical_device(physical_device);
    // For a capture, whose command pool is per family.
    if let Some(family) = first_queue_family(create_info) {
        crate::android::capture::QUEUE_FAMILY.store(u64::from(family), std::sync::atomic::Ordering::Relaxed);
    }
    let stripped = crate::android::etc_emulation::strip_device_features(physical_device, create_info);
    let info = stripped.as_ref().map_or(create_info, |s| s.as_ptr(create_info));
    let rc = f(physical_device, info, allocator, device_out);
    // Puts back anything cleared in the caller's own structures for the call.
    drop(stripped);
    report_create_failure("vkCreateDevice", rc);
    if rc == VK_SUCCESS && !device_out.is_null() {
        // SAFETY: the driver just wrote the handle there.
        let device = unsafe { *device_out };
        #[cfg(all(feature = "vr", target_arch = "x86_64"))]
        CREATED_DEVICE.store(device as usize, std::sync::atomic::Ordering::Relaxed);
        crate::android::etc_emulation::device_created(physical_device, device);
        STRIP_RELAXED_PRECISION.store(
            device_identity(physical_device)
                .is_some_and(|id| cordial_host_core::nvidia::relaxed_precision_crashes(&id.gate))
                && std::env::var_os("CORDIAL_KEEP_RELAXED_PRECISION").is_none(),
            std::sync::atomic::Ordering::Relaxed,
        );
    }
    rc
}

/// The host's command `name` and the physical device to ask it about, once the
/// engine has made both an instance and a device.
///
/// # Safety
/// `F` must be the C signature of the instance command `name`.
pub(super) unsafe fn physical_device_command<F: Copy>(name: &CStr) -> Option<(F, *mut c_void)> {
    let h = host()?;
    let instance = HOST_INSTANCE.load(std::sync::atomic::Ordering::Relaxed);
    let physical_device = PHYSICAL_DEVICE.load(std::sync::atomic::Ordering::Relaxed);
    if instance == 0 || physical_device == 0 {
        return None;
    }
    // SAFETY: `instance` is the real host `VkInstance` this shim created; the
    // signature is the caller's contract.
    let f = unsafe { fn_from_address((h.get_instance_proc_addr)(instance as *mut c_void, name.as_ptr())) }?;
    Some((f, physical_device as *mut c_void))
}

// ------------------------------------------------------------------- NVIDIA
//
// The NVIDIA workarounds run only for NVIDIA's `vendorID` (or under
// `CORDIAL_FORCE_GPU_VENDOR`). **None of it has run against a real NVIDIA
// driver.** See `cordial_host_core::nvidia`, `docs/analysis/nvidia-support.md`
// and ADR-046.

/// The host's `vkGetPhysicalDeviceProperties` result buffer. The struct is 824
/// bytes on 64-bit Linux; 1024 is headroom so the host can never write past it.
const PROPS_BUFFER_BYTES: usize = 1024;

/// What one physical device is, as the gate sees it.
#[derive(Clone)]
struct DeviceIdentity {
    name: String,
    vendor_id: u32,
    device_id: u32,
    gate: cordial_host_core::nvidia::Gate,
}

static DEVICE_IDENTITIES: std::sync::Mutex<Vec<(usize, DeviceIdentity)>> = std::sync::Mutex::new(Vec::new());

/// The override, read once.
fn gpu_vendor_override() -> Option<cordial_host_core::nvidia::VendorOverride> {
    static OVERRIDE: OnceLock<Option<cordial_host_core::nvidia::VendorOverride>> = OnceLock::new();
    *OVERRIDE.get_or_init(cordial_host_core::nvidia::override_from_env)
}

/// Ask the driver what `physical_device` is, once. `None` when it cannot be
/// asked, which callers treat as "not NVIDIA": a gate that could not be read must
/// not switch a workaround on.
fn device_identity(physical_device: *mut c_void) -> Option<DeviceIdentity> {
    if physical_device.is_null() {
        return None;
    }
    if let Ok(known) = DEVICE_IDENTITIES.lock()
        && let Some((_, id)) = known.iter().find(|(pd, _)| *pd == physical_device as usize)
    {
        return Some(id.clone());
    }
    let h = host()?;
    let instance = HOST_INSTANCE.load(std::sync::atomic::Ordering::Relaxed);
    if instance == 0 {
        return None;
    }
    // SAFETY: `instance` is the real host `VkInstance` this shim created and the
    // name is core Vulkan 1.0's own documented export.
    let f: extern "C" fn(*mut c_void, *mut u8) = unsafe {
        fn_from_address((h.get_instance_proc_addr)(instance as *mut c_void, c"vkGetPhysicalDeviceProperties".as_ptr()))
    }?;
    // `u64` elements so the buffer is 8-aligned, which the struct's `limits`
    // member wants; only its first 276 bytes are ever read back.
    let mut buffer = [0u64; PROPS_BUFFER_BYTES / 8];
    f(physical_device, buffer.as_mut_ptr() as *mut u8);
    let bytes: Vec<u8> = buffer.iter().flat_map(|w| w.to_ne_bytes()).collect();
    // The spec's C layout: apiVersion 0, driverVersion 4, vendorID 8, deviceID
    // 12, deviceType 16, deviceName 20..276.
    let word = |at: usize| u32::from_ne_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let driver_version = word(4);
    let vendor_id = word(8);
    let device_id = word(12);
    let name_bytes = &bytes[20..276];
    let end = name_bytes.iter().position(|&b| b == 0).unwrap_or(name_bytes.len());
    let name = String::from_utf8_lossy(&name_bytes[..end]).into_owned();
    let identity = DeviceIdentity {
        name,
        vendor_id,
        device_id,
        gate: cordial_host_core::nvidia::gate(vendor_id, driver_version, gpu_vendor_override()),
    };
    if let Ok(mut known) = DEVICE_IDENTITIES.lock() {
        known.push((physical_device as usize, identity.clone()));
    }
    Some(identity)
}

/// `vendorID:deviceID`, for what is remembered about one card (ADR-049).
pub(in crate::android) fn card_id(physical_device: *mut c_void) -> Option<String> {
    device_identity(physical_device).map(|id| format!("{:04x}:{:04x}", id.vendor_id, id.device_id))
}

/// Whether this physical device is one the NVIDIA behaviours apply to.
pub(super) fn is_nvidia_device(physical_device: *mut c_void) -> bool {
    device_identity(physical_device).is_some_and(|id| id.gate.nvidia())
}

/// Log which device the engine renders on, for every vendor, and warn about a
/// driver reported to crash it. The launcher's crash page reads this line.
/// Called from [`vk_create_device`], so it is the device actually used.
fn announce_physical_device(physical_device: *mut c_void) {
    let Some(id) = device_identity(physical_device) else { return };
    tracing::info!(
        target: "vulkan",
        "{}",
        cordial_host_core::nvidia::identity_line(&id.name, id.vendor_id, id.device_id, &id.gate)
    );
    if id.gate.nvidia() {
        if let Some(text) = cordial_host_core::nvidia::driver_advisory(id.gate.driver.major) {
            tracing::warn!(target: "vulkan", "{} {text}", cordial_host_core::nvidia::ADVISORY_MARKER);
        }
        if let Some(host) = cordial_host_core::nvidia::host_driver_version() {
            tracing::info!(target: "vulkan", "NVIDIA kernel module {host}");
        }
    }
}

/// `CORDIAL_MASK_MOBILE_TEXTURE_FORMATS=1`, read once and cached. See
/// [`vk_get_physical_device_format_properties`] for what this is for and why
/// it defaults off.
fn mask_mobile_texture_formats() -> bool {
    static MASK: OnceLock<bool> = OnceLock::new();
    *MASK.get_or_init(|| std::env::var_os("CORDIAL_MASK_MOBILE_TEXTURE_FORMATS").is_some())
}

/// Laid out exactly as the Vulkan specification defines it — see the `vulkan`
/// module doc's note on why interposing rather than reimplementing is right for a
/// struct whose ABI does not differ between Android and desktop Linux.
#[repr(C)]
pub(super) struct VkFormatProperties {
    linear_tiling_features: u32,
    optimal_tiling_features: u32,
    buffer_features: u32,
}

/// Which compressed family a `VkFormat` belongs to, for the report
/// (docs/analysis/mocktail-backlog.md).
pub(super) fn format_family(format: u32) -> &'static str {
    // Core 1.0 enumerants from `vulkan_core.h`: BC1 to BC7 are 131..=146, ETC2
    // and EAC 147..=156, ASTC 157..=184. ASTC HDR (extension numbers) is "other".
    match format {
        131..=146 => "bc",
        147..=156 => "etc2",
        157..=184 => "astc",
        _ => "other",
    }
}

/// Observes what the engine asks about compressed texture formats, and only with
/// `CORDIAL_MASK_MOBILE_TEXTURE_FORMATS=1` reports ETC2 and ASTC as unsupported.
/// The mask stands in for hardware this project lacks (ADR-042,
/// `docs/analysis/nvidia-texture-manager2.md`). `CORDIAL_ANDROID_TRACE=1` prints
/// every call and `CORDIAL_COUNT_GL=1` the totals.
pub(super) extern "C" fn vk_get_physical_device_format_properties(
    physical_device: *mut c_void,
    format: u32,
    out: *mut VkFormatProperties,
) {
    let Some(f) = HOST_GET_FORMAT_PROPS.get() else { return };
    f(physical_device, format, out as *mut c_void);
    crate::android::etc_emulation::patch_format_properties(physical_device, format, out as *mut c_void, f);

    let family = format_family(format);
    if (family == "etc2" || family == "astc") && mask_mobile_texture_formats() {
        // SAFETY: `out` is the caller's out-parameter; the host call above
        // has just written a complete `VkFormatProperties` into it, and this
        // function has exclusive access to it for the remainder of the call.
        let props = unsafe { &mut *out };
        props.linear_tiling_features = 0;
        props.optimal_tiling_features = 0;
        props.buffer_features = 0;
        crate::android::trace(format_args!(
            "vkGetPhysicalDeviceFormatProperties(format={format}, family={family}): \
             MASKED to unsupported (CORDIAL_MASK_MOBILE_TEXTURE_FORMATS=1)"
        ));
    }
    match family {
        "etc2" => crate::android::glcount::FORMAT_QUERY_ETC2.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        "astc" => crate::android::glcount::FORMAT_QUERY_ASTC.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        "bc" => crate::android::glcount::FORMAT_QUERY_BC.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
        _ => crate::android::glcount::FORMAT_QUERY_OTHER.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
    };
    // SAFETY: the host call above returns `void`, so it has always written a
    // complete `VkFormatProperties` to `out`.
    let props = unsafe { &*out };
    let unsupported = props.optimal_tiling_features == 0 && props.linear_tiling_features == 0;
    if unsupported {
        crate::android::glcount::FORMAT_QUERY_UNSUPPORTED.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    if family != "other" || unsupported {
        crate::android::trace(format_args!(
            "vkGetPhysicalDeviceFormatProperties(format={format}, family={family}): \
             linearTiling=0x{:x} optimalTiling=0x{:x} buffer=0x{:x}{}",
            props.linear_tiling_features,
            props.optimal_tiling_features,
            props.buffer_features,
            if unsupported { " UNSUPPORTED" } else { "" },
        ));
    }
}

/// The host's real `vkCreateShaderModule`, resolved once. Fetched through
/// either `vkGetInstanceProcAddr` or `vkGetDeviceProcAddr`, whichever the
/// engine asks first — see `device_command`.
pub(super) static HOST_CREATE_SHADER_MODULE: HostFn<
    extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut u64) -> i32,
> = HostFn::new();

/// Whether the engine's device needs [`without_relaxed_precision`]. One slot, as
/// for [`PHYSICAL_DEVICE`].
static STRIP_RELAXED_PRECISION: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `VkShaderModuleCreateInfo`, laid out as the specification defines it.
#[repr(C)]
#[derive(Clone, Copy)]
struct VkShaderModuleCreateInfo {
    s_type: i32,
    p_next: *const c_void,
    flags: u32,
    code_size: usize,
    p_code: *const u32,
}

/// A copy of the shader for a driver that crashes on `RelaxedPrecision`
/// ([`cordial_host_core::nvidia::relaxed_precision_crashes`], ADR-046). The
/// `Vec` owns the code the returned structure points at. `None` leaves the
/// engine's own to be passed on.
fn without_relaxed_precision(create_info: *const c_void) -> Option<(VkShaderModuleCreateInfo, Vec<u32>)> {
    // SAFETY: the caller passes a valid `VkShaderModuleCreateInfo` or null.
    let info = unsafe { (create_info as *const VkShaderModuleCreateInfo).as_ref() }?;
    if info.p_code.is_null() || !info.p_code.is_aligned() || info.code_size % 4 != 0 {
        return None;
    }
    // SAFETY: `code_size` bytes at `p_code` are the caller's to promise, and the
    // alignment `u32` needs was checked above.
    let code = unsafe { std::slice::from_raw_parts(info.p_code, info.code_size / 4) };
    let (code, removed) = cordial_host_core::nvidia::strip_relaxed_precision(code)?;
    // Once, at the first shader: it is there to prove this ran, and the crash it
    // works around leaves no later moment to print a total.
    static SAID: std::sync::Once = std::sync::Once::new();
    SAID.call_once(|| {
        tracing::info!(
            target: "vulkan",
            "removing RelaxedPrecision from shaders, which this NVIDIA driver crashes on \
             ({removed} in the first one); CORDIAL_KEEP_RELAXED_PRECISION=1 turns this off"
        );
    });
    Some((VkShaderModuleCreateInfo { code_size: code.len() * 4, p_code: code.as_ptr(), ..*info }, code))
}

/// Counted, and altered only for a driver that crashes on what the engine sends:
/// see [`without_relaxed_precision`].
pub(super) extern "C" fn vk_create_shader_module(
    device: *mut c_void,
    create_info: *const c_void,
    allocator: *const c_void,
    out: *mut u64,
) -> i32 {
    let Some(f) = HOST_CREATE_SHADER_MODULE.get() else { return VK_ERROR_INITIALIZATION_FAILED };
    let stripped = STRIP_RELAXED_PRECISION
        .load(std::sync::atomic::Ordering::Relaxed)
        .then(|| without_relaxed_precision(create_info))
        .flatten();
    let info = stripped.as_ref().map_or(create_info, |(info, _code)| info as *const _ as *const c_void);
    let rc = f(device, info, allocator, out);
    if rc == VK_SUCCESS {
        crate::android::glcount::CREATE_SHADER_MODULE.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    rc
}

/// The host's real `vkGetPhysicalDeviceFormatProperties`, resolved once.
pub(super) static HOST_GET_FORMAT_PROPS: HostFn<extern "C" fn(*mut c_void, u32, *mut c_void)> = HostFn::new();

pub(super) static HOST_CREATE_DEVICE: HostFn<
    extern "C" fn(*mut c_void, *const c_void, *const c_void, *mut *mut c_void) -> i32,
> = HostFn::new();
