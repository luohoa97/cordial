//! The engine's swapchain: creating it, its surface's limits while the window is
//! resized, and the copy the VR mirror draws into.

use super::device::physical_device_command;
use super::present_mode::with_present_mode;
use super::types::{VkExtent2D, VkSurfaceCapabilitiesKHR, VkSwapchainCreateInfoKHR};
use super::{report_create_failure, VK_ERROR_INITIALIZATION_FAILED, VK_SUCCESS};
use crate::ffi_util::HostFn;
use std::ffi::c_void;
use std::sync::OnceLock;

/// The sRGB format with the same layout as a UNORM one, for the two the
/// engine has asked for a window swapchain in.
#[cfg(feature = "vr")]
fn srgb_twin(format: i32) -> Option<i32> {
    match format {
        37 => Some(43), // R8G8B8A8_UNORM -> R8G8B8A8_SRGB
        44 => Some(50), // B8G8R8A8_UNORM -> B8G8R8A8_SRGB
        _ => None,
    }
}

/// Whether the host offers `format` in `color_space` for `surface`.
#[cfg(feature = "vr")]
fn surface_supports(surface: u64, format: i32, color_space: i32) -> bool {
    type Fn_ = extern "C" fn(*mut c_void, u64, *mut u32, *mut [i32; 2]) -> i32;
    // SAFETY: the specification's signature for this name.
    let Some((f, physical_device)) =
        (unsafe { physical_device_command::<Fn_>(c"vkGetPhysicalDeviceSurfaceFormatsKHR") })
    else {
        return false;
    };
    let mut n = 0u32;
    if f(physical_device, surface, &mut n, std::ptr::null_mut()) != VK_SUCCESS {
        return false;
    }
    let mut formats = vec![[0i32; 2]; n as usize];
    if f(physical_device, surface, &mut n, formats.as_mut_ptr()) != VK_SUCCESS {
        return false;
    }
    formats.iter().take(n as usize).any(|&[fmt, cs]| fmt == format && cs == color_space)
}

/// The host's own answer for `surface`, unpatched.
pub(super) fn surface_capabilities(surface: u64) -> Option<VkSurfaceCapabilitiesKHR> {
    type Fn_ = extern "C" fn(*mut c_void, u64, *mut VkSurfaceCapabilitiesKHR) -> i32;
    // SAFETY: the specification's signature for this name.
    let (f, physical_device) = unsafe { physical_device_command::<Fn_>(c"vkGetPhysicalDeviceSurfaceCapabilitiesKHR") }?;
    let mut caps = VkSurfaceCapabilitiesKHR {
        min_image_count: 0,
        max_image_count: 0,
        current_extent: VkExtent2D { width: 0, height: 0 },
        min_image_extent: VkExtent2D { width: 0, height: 0 },
        max_image_extent: VkExtent2D { width: 0, height: 0 },
        max_image_array_layers: 0,
        supported_transforms: 0,
        current_transform: 0,
        supported_composite_alpha: 0,
        supported_usage_flags: 0,
    };
    if f(physical_device, surface, &mut caps) != VK_SUCCESS {
        return None;
    }
    Some(caps)
}

/// `vkCreateSwapchainKHR` with the present mode of [`with_present_mode`]. It
/// records what a capture needs in one place, because capturing against a stale
/// handle crashes the driver. `vkDestroySwapchainKHR` is interposed only for the
/// XR mirror.
pub(super) extern "C" fn vk_create_swapchain_khr(
    device: *mut c_void,
    create_info: *const VkSwapchainCreateInfoKHR,
    allocator: *const c_void,
    swapchain_out: *mut u64,
) -> i32 {
    let Some(f) = HOST_CREATE_SWAPCHAIN.get() else {
        report_create_failure("vkCreateSwapchainKHR", VK_ERROR_INITIALIZATION_FAILED);
        return VK_ERROR_INITIALIZATION_FAILED;
    };
    // SAFETY: the caller's own struct, read only. A null one is the caller's bug,
    // forwarded so the host reports it on its own terms.
    let Some(&info) = (unsafe { create_info.as_ref() }) else {
        let rc = f(device, create_info, allocator, swapchain_out);
        report_create_failure("vkCreateSwapchainKHR", rc);
        return rc;
    };
    #[cfg(feature = "vr")]
    let (info, replaced_mirror) = for_the_mirror(info);
    let rc = f(device, &with_present_mode(&info), allocator, swapchain_out);
    report_create_failure("vkCreateSwapchainKHR", rc);
    if rc != VK_SUCCESS {
        return rc;
    }
    #[cfg(feature = "vr")]
    if let Some(replaced) = replaced_mirror {
        vk_destroy_swapchain_khr(device, replaced, std::ptr::null());
        MIRROR_RESIZE.lock().unwrap_or_else(|e| e.into_inner()).take();
    }
    // SAFETY: the driver has just reported success, so it is written.
    if let Some(&swapchain) = unsafe { swapchain_out.as_ref() } {
        let VkExtent2D { width, height } = info.image_extent;
        crate::android::capture::DEVICE.store(device as usize, std::sync::atomic::Ordering::Relaxed);
        crate::android::capture::note_swapchain(swapchain, width, height, info.image_format as u32);
        #[cfg(feature = "vr")]
        note_for_the_mirror(device, swapchain, info);
    }
    rc
}

/// The window swapchain an OpenXR session's mirror (`xr_mirror`) can blit into,
/// which needs `TRANSFER_DST`. Changed only with an XR session (`xrCreateSession`
/// has preceded this in every run logged) and if the surface allows it. Also the
/// mirror's own swapchain, when this one replaces it.
#[cfg(feature = "vr")]
fn for_the_mirror(mut info: VkSwapchainCreateInfoKHR) -> (VkSwapchainCreateInfoKHR, Option<u64>) {
    let want = crate::android::xr_mirror::USAGE_TRANSFER_DST;
    if crate::android::xr_mirror::SESSION.load(std::sync::atomic::Ordering::Relaxed)
        && crate::android::xr_mirror::enabled()
        && info.image_usage & want == 0
    {
        match surface_capabilities(info.surface) {
            Some(c) if c.supported_usage_flags & want != 0 => {
                tracing::debug!(
                    target: "vulkan",
                    "window swapchain usage {:#x} -> {:#x} for the XR mirror",
                    info.image_usage,
                    info.image_usage | want
                );
                info.image_usage |= want;
                // The left eye is the sRGB twin of the engine's UNORM request
                // (`guest::xr::create_swapchain`), so a blit decodes it to
                // linear. Only an sRGB window image encodes it again; a UNORM
                // one shows crushed shadows.
                if let Some(t) =
                    srgb_twin(info.image_format).filter(|&t| surface_supports(info.surface, t, info.image_color_space))
                {
                    tracing::debug!(
                        target: "vulkan",
                        "window swapchain format {} -> {t} for the XR mirror, to match \
                         the sRGB left eye",
                        info.image_format
                    );
                    info.image_format = t;
                }
            }
            _ => tracing::warn!(
                target: "vulkan",
                "window swapchain usage {:#x} left alone: the surface does not \
                 allow a transfer into it, so the XR mirror cannot write it",
                info.image_usage
            ),
        }
    }
    // The mirror may have recreated the engine's window swapchain. The engine
    // still holds the retired handle, which may not be passed as `oldSwapchain`
    // again, so the mirror's current one stands in.
    let replaced = mirror_swapchain_for_retired(info.old_swapchain).filter(|_| info.old_swapchain != 0);
    info.old_swapchain = replaced.unwrap_or(info.old_swapchain);
    (info, replaced)
}

/// Tell the mirror about the engine's new window swapchain, and keep what
/// [`recreate_mirror_swapchain`] needs to make another.
#[cfg(feature = "vr")]
fn note_for_the_mirror(device: *mut c_void, swapchain: u64, info: VkSwapchainCreateInfoKHR) {
    if crate::android::xr_mirror::SESSION.load(std::sync::atomic::Ordering::Relaxed) {
        let mut kept = info;
        kept.p_next = std::ptr::null();
        kept.old_swapchain = 0;
        if kept.image_sharing_mode != 0 {
            // Concurrent sharing names queue families through a pointer the
            // caller owns; the mirror does not recreate a swapchain it cannot
            // describe.
            kept.queue_family_index_count = 0;
        }
        kept.p_queue_family_indices = std::ptr::null();
        *WINDOW_SHAPE.lock().unwrap_or_else(|e| e.into_inner()) = Some(SendShape(kept));
    }
    crate::android::xr_mirror::note_window_swapchain(
        device as u64,
        info.surface,
        swapchain,
        info.image_extent.width,
        info.image_extent.height,
        info.image_format as u32,
        info.image_usage,
    );
}

#[cfg(feature = "vr")]
static HOST_DESTROY_SWAPCHAIN: HostFn<extern "C" fn(*mut c_void, u64, *const c_void)> = HostFn::new();

/// What to hand back for `vkDestroySwapchainKHR`: without the XR mirror the
/// driver's own entry point, so a null stays null.
#[cfg(not(feature = "vr"))]
pub(super) fn destroy_swapchain_entry(host: *mut c_void) -> *mut c_void {
    host
}

#[cfg(feature = "vr")]
pub(super) fn destroy_swapchain_entry(host: *mut c_void) -> *mut c_void {
    if host.is_null() || crate::profile::build() != crate::profile::Build::Quest {
        return host;
    }
    // SAFETY: the host's answer for this name, whose signature the slot has.
    unsafe { HOST_DESTROY_SWAPCHAIN.set(host) };
    vk_destroy_swapchain_khr as *const () as *mut c_void
}

/// `vkDestroySwapchainKHR`, unchanged, after the XR mirror has let go of the
/// swapchain: the mirror presents to the engine's swapchain from the XR
/// thread, and the engine may destroy it from another.
#[cfg(feature = "vr")]
extern "C" fn vk_destroy_swapchain_khr(device: *mut c_void, swapchain: u64, allocator: *const c_void) {
    crate::android::xr_mirror::forget_swapchain(swapchain);
    if let Some(f) = HOST_DESTROY_SWAPCHAIN.get() {
        f(device, swapchain, allocator);
    }
}

/// The engine's window swapchain create info, as last created in an XR
/// session: what the mirror recreates from when the window is resized.
#[cfg(feature = "vr")]
struct SendShape(VkSwapchainCreateInfoKHR);

// SAFETY: its pointers are nulled before it is stored.
#[cfg(feature = "vr")]
unsafe impl Send for SendShape {}

#[cfg(feature = "vr")]
static WINDOW_SHAPE: std::sync::Mutex<Option<SendShape>> = std::sync::Mutex::new(None);

/// `(the engine's retired handle, the mirror's current swapchain)` once the
/// mirror has resized the window swapchain under the engine.
#[cfg(feature = "vr")]
static MIRROR_RESIZE: std::sync::Mutex<Option<(u64, u64)>> = std::sync::Mutex::new(None);

#[cfg(feature = "vr")]
fn mirror_swapchain_for_retired(old: u64) -> Option<u64> {
    let g = MIRROR_RESIZE.lock().unwrap_or_else(|e| e.into_inner());
    g.filter(|&(retired, _)| retired == old).map(|(_, current)| current)
}

/// Recreate the window swapchain at `width`x`height` for the XR mirror, because
/// an engine rendering to OpenXR never presents to its window and so never
/// learns it is out of date. The engine's create info is reused with only the
/// extent changed. Call without the mirror's lock held: the create reports back
/// to the mirror through [`vk_create_swapchain_khr`].
#[cfg(feature = "vr")]
pub(in crate::android) fn recreate_mirror_swapchain(
    device: u64,
    old: u64,
    width: u32,
    height: u32,
) -> Result<u64, String> {
    let Some(SendShape(mut info)) =
        WINDOW_SHAPE.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|s| SendShape(s.0))
    else {
        return Err("no window swapchain create info to recreate from".into());
    };
    if info.image_sharing_mode != 0 {
        return Err("the window swapchain uses concurrent sharing".into());
    }
    if let Some(c) = surface_capabilities(info.surface) {
        info.image_extent = VkExtent2D {
            width: width.clamp(c.min_image_extent.width.max(1), c.max_image_extent.width.max(1)),
            height: height.clamp(c.min_image_extent.height.max(1), c.max_image_extent.height.max(1)),
        };
    } else {
        info.image_extent = VkExtent2D { width: width.max(1), height: height.max(1) };
    }
    info.old_swapchain = old;
    let mut out = 0u64;
    let rc = vk_create_swapchain_khr(device as *mut c_void, &info, std::ptr::null(), &mut out);
    if rc != VK_SUCCESS {
        return Err(format!("vkCreateSwapchainKHR returned {rc}"));
    }
    let mut g = MIRROR_RESIZE.lock().unwrap_or_else(|e| e.into_inner());
    match *g {
        // A second resize: the previous one was the mirror's own, retired now.
        Some((retired, previous)) if previous == old => {
            *g = Some((retired, out));
            drop(g);
            vk_destroy_swapchain_khr(device as *mut c_void, old, std::ptr::null());
        }
        _ => *g = Some((old, out)),
    }
    Ok(out)
}

/// `currentExtent` of `0xFFFFFFFF` in both dimensions is Wayland's documented
/// "the swapchain decides the size": the surface has none of its own.
const VK_WHOLE_SIZE_UNDEFINED_EXTENT: u32 = 0xFFFF_FFFF;

/// How long a raw extent must be still before [`settle_resize_extent`] hands it
/// to the engine. A fullscreen transition has logged steps 48 ms apart (issue
/// #39), so 120 ms collapses the tail of a resize to one. `INFERRED`, not run
/// live against it. This is about rebuild cost, not #39's crash (see
/// [`super::vk_acquire_next_image_khr`]).
pub(super) const RESIZE_SETTLE: std::time::Duration = std::time::Duration::from_millis(120);

/// The longest a changing extent is held back since the previous commit, or a
/// drag, which sends a new size every frame, would never commit under
/// [`RESIZE_SETTLE`]. 100 ms is about ten rebuilds a second and above the 48 ms
/// animation steps; below about 50 ms it limits nothing. A judgement, not a
/// measurement.
/// `CORDIAL_RESIZE_MAX_LAG_MS` overrides it.
pub(super) const RESIZE_MAX_LAG: std::time::Duration = std::time::Duration::from_millis(100);

/// [`RESIZE_MAX_LAG`], or `CORDIAL_RESIZE_MAX_LAG_MS` if set, read once.
fn resize_max_lag() -> std::time::Duration {
    static LAG: OnceLock<std::time::Duration> = OnceLock::new();
    *LAG.get_or_init(|| {
        std::env::var("CORDIAL_RESIZE_MAX_LAG_MS")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .map(std::time::Duration::from_millis)
            .unwrap_or(RESIZE_MAX_LAG)
    })
}

/// State for [`settle_resize_extent`]: the extent last handed to the engine
/// and when, the most recent raw extent observed, and when that raw extent
/// was first seen.
#[derive(Clone, Copy)]
pub(super) struct ResizeSettleState {
    pub(super) committed: (u32, u32),
    pub(super) committed_at: std::time::Instant,
    pub(super) pending: (u32, u32),
    pub(super) pending_since: std::time::Instant,
}

/// The throttle state behind [`vk_get_physical_device_surface_capabilities_khr`].
/// `None` until the first call, so the very first extent this process ever
/// reports needs no settling.
static RESIZE_SETTLE_STATE: std::sync::Mutex<Option<ResizeSettleState>> = std::sync::Mutex::new(None);

/// Rate-limit the extents handed to the engine: one per settled size, and one
/// per `max_lag` while it keeps changing. A pure step so it is testable; the
/// caller owns the state ([`RESIZE_SETTLE_STATE`]).
///
/// The reported extent takes the newest one once it has been still for
/// [`RESIZE_SETTLE`] or `max_lag` has passed, so it always ends on the final size
/// and never reports one the window did not have. It only advances when the
/// engine asks for the surface capabilities.
pub(super) fn settle_resize_extent(
    state: Option<ResizeSettleState>,
    raw: (u32, u32),
    now: std::time::Instant,
    max_lag: std::time::Duration,
) -> ((u32, u32), ResizeSettleState) {
    let mut state =
        state.unwrap_or(ResizeSettleState { committed: raw, committed_at: now, pending: raw, pending_since: now });
    if raw != state.pending {
        state.pending = raw;
        state.pending_since = now;
    }
    if state.pending != state.committed
        && (now.duration_since(state.pending_since) >= RESIZE_SETTLE
            || now.duration_since(state.committed_at) >= max_lag)
    {
        state.committed = state.pending;
        state.committed_at = now;
    }
    (state.committed, state)
}

/// `vkGetPhysicalDeviceSurfaceCapabilitiesKHR`, patched on Wayland only. Mesa
/// reports `currentExtent` as `0xFFFFFFFF` there, and the engine, written for
/// Android where there is always a real size, never creates a swapchain and the
/// window stays blank (`docs/analysis/log-window-graphics.md`). Cordial reports
/// its own window's size instead. (A similar `Invalid currentExtent` line on X11
/// is a harmless periodic check.)
pub(super) extern "C" fn vk_get_physical_device_surface_capabilities_khr(
    physical_device: *mut c_void,
    surface: *mut c_void,
    out: *mut VkSurfaceCapabilitiesKHR,
) -> i32 {
    let Some(f) = HOST_GET_SURFACE_CAPS.get() else { return VK_ERROR_INITIALIZATION_FAILED };
    let rc = f(physical_device, surface, out);
    if rc != VK_SUCCESS || crate::android::backend() != crate::android::Backend::Wayland {
        return rc;
    }
    // SAFETY: `out` is the caller's out-parameter and on `VK_SUCCESS` Mesa has
    // written a complete `VkSurfaceCapabilitiesKHR` of this layout.
    let Some(caps) = (unsafe { out.as_mut() }) else {
        return rc;
    };
    if caps.current_extent.width == VK_WHOLE_SIZE_UNDEFINED_EXTENT
        && caps.current_extent.height == VK_WHOLE_SIZE_UNDEFINED_EXTENT
        && let Some(w) = crate::android::wayland::current()
    {
        let (width, height, _) = w.geometry();
        // `CORDIAL_INSTR=1`: log the extent the swapchain is built from. If it
        // disagrees with the window after a fullscreen toggle, the content is
        // offset (issue #7).
        static INSTR: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *INSTR.get_or_init(|| std::env::var_os("CORDIAL_INSTR").is_some()) {
            tracing::info!(target: "instr", "surface_caps currentExtent <- geometry() {width}x{height}");
        }
        // Clamped into the advertised range, so the substitution cannot
        // return an out-of-range extent.
        let clamp = |v: i32, lo: u32, hi: u32| (v.max(0) as u32).clamp(lo, hi);
        let raw = (
            clamp(width, caps.min_image_extent.width, caps.max_image_extent.width),
            clamp(height, caps.min_image_extent.height, caps.max_image_extent.height),
        );
        // Throttled, see `settle_resize_extent` (issue #39).
        let settled = {
            let mut guard = RESIZE_SETTLE_STATE.lock().unwrap();
            let (reported, next) = settle_resize_extent(*guard, raw, std::time::Instant::now(), resize_max_lag());
            *guard = Some(next);
            reported
        };
        caps.current_extent.width = settled.0;
        caps.current_extent.height = settled.1;
        crate::android::trace(format_args!(
            "wayland: vkGetPhysicalDeviceSurfaceCapabilitiesKHR currentExtent was undefined \
                 (0xFFFFFFFF), reporting the window's own {}x{} (raw {}x{})",
            caps.current_extent.width, caps.current_extent.height, raw.0, raw.1,
        ));
        // Logged once per change: on Wayland this is the only source of the
        // surface size, and a per-call line would be unreadable.
        let packed = ((caps.current_extent.width as u64) << 32) | caps.current_extent.height as u64;
        static LAST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        if LAST.swap(packed, std::sync::atomic::Ordering::Relaxed) != packed {
            tracing::debug!(
                target: "vulkan",
                "reporting surface extent {}x{} to the engine",
                caps.current_extent.width, caps.current_extent.height,
            );
        }
    }
    rc
}

pub(super) static HOST_CREATE_SWAPCHAIN: HostFn<
    extern "C" fn(*mut c_void, *const VkSwapchainCreateInfoKHR, *const c_void, *mut u64) -> i32,
> = HostFn::new();

pub(super) static HOST_GET_SURFACE_CAPS: HostFn<
    extern "C" fn(*mut c_void, *mut c_void, *mut VkSurfaceCapabilitiesKHR) -> i32,
> = HostFn::new();
