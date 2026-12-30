//! Which present mode the engine's swapchain gets.
//!
//! The engine's own present mode is not a constant: older builds asked for FIFO,
//! current ones have asked for IMMEDIATE, so `CORDIAL_PRESENT_MODE=off` is not a
//! FIFO control on them (ADR-044). Read AGENTS.md on present counts before
//! measuring any of this.

use super::device::{is_nvidia_device, physical_device_command};
use super::swapchain::surface_capabilities;
use super::types::{
    present_mode_name, VkSwapchainCreateInfoKHR, VK_PRESENT_MODE_FIFO_KHR, VK_PRESENT_MODE_FIFO_RELAXED_KHR,
    VK_PRESENT_MODE_IMMEDIATE_KHR, VK_PRESENT_MODE_MAILBOX_KHR,
};
use super::{VK_ERROR_INITIALIZATION_FAILED, VK_SUCCESS};
use crate::ffi_util::HostFn;
use std::ffi::c_void;
use std::sync::OnceLock;

/// What the present-mode setting asked for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PresentModeChoice {
    /// Forward the engine's own mode (`CORDIAL_PRESENT_MODE=off`), the control
    /// for a measurement.
    Untouched,
    /// The first of these the driver advertises for this surface wins;
    /// if it advertises none of them, the engine's own choice stands.
    Prefer(&'static [i32]),
}

/// The flag-layer key that asks for a present mode. A `Cordial`-prefixed key
/// rides `flags.rs`'s precedence, and `client_settings.rs`'s `is_roblox_flag`
/// keeps it out of Roblox's settings.
///
/// It lets a plugin unlock the frame rate without being given the swapchain: the
/// effect, never the channel (ADR-007). It cannot name a mode the driver does
/// not advertise, and the user's `flags.json` beats every plugin's.
pub const PRESENT_MODE_KEY: &str = "CordialPresentMode";

/// `CORDIAL_PRESENT_MODE=off|auto|mailbox|immediate|fifo|fifo-relaxed`.
pub const PRESENT_MODE_ENV: &str = "CORDIAL_PRESENT_MODE";

/// One spelling of a present mode. `None` rather than a fallback, so
/// [`resolve_present_mode`] can say which setting was unreadable.
fn parse_present_mode(text: &str) -> Option<PresentModeChoice> {
    match text.trim().to_ascii_lowercase().as_str() {
        "" | "auto" => Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR])),
        "off" | "engine" => Some(PresentModeChoice::Untouched),
        "mailbox" => Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR])),
        "immediate" => Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_IMMEDIATE_KHR])),
        // MAILBOX uncaps without tearing where the driver has it, and IMMEDIATE
        // is the fallback.
        "uncapped" => Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR, VK_PRESENT_MODE_IMMEDIATE_KHR])),
        "fifo" => Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_FIFO_KHR])),
        "fifo-relaxed" | "fifo_relaxed" => Some(PresentModeChoice::Prefer(&[VK_PRESENT_MODE_FIFO_RELAXED_KHR])),
        _ => None,
    }
}

/// The spellings a setting may use, for an error message that lists them.
const PRESENT_MODE_NAMES: &str = "off, auto, mailbox, immediate, uncapped, fifo, fifo-relaxed";

/// Which present mode is in force, and who asked: environment, then flag layers,
/// then `auto`, so a measurement run or the shell can overrule a plugin. Pure,
/// so it is testable without a driver.
pub(super) fn resolve_present_mode(
    from_env: Option<String>,
    from_flags: Option<(String, String)>,
) -> (PresentModeChoice, String) {
    let auto = PresentModeChoice::Prefer(&[VK_PRESENT_MODE_MAILBOX_KHR]);

    if let Some(text) = from_env.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
        match parse_present_mode(text) {
            // An explicit `auto` from the environment still lets a plugin have
            // its say, the same way `graphics.rs` treats `automatic`: the user
            // said "you decide", not "ignore everything".
            Some(choice) if choice == auto && text.eq_ignore_ascii_case("auto") => {}
            Some(choice) => return (choice, format!("{PRESENT_MODE_ENV}={text}")),
            None => {
                tracing::warn!(
                    target: "vulkan",
                    "{PRESENT_MODE_ENV}={text:?} is not a present mode; \
                     using auto. Known: {PRESENT_MODE_NAMES}"
                );
                return (auto, format!("auto, after an unusable {PRESENT_MODE_ENV}"));
            }
        }
    }

    if let Some((source, text)) = from_flags {
        match parse_present_mode(&text) {
            Some(choice) => return (choice, format!("{PRESENT_MODE_KEY}={text} from {source}")),
            None => {
                tracing::warn!(
                    target: "vulkan",
                    "{PRESENT_MODE_KEY}={text:?} from {source} is not a \
                     present mode; using auto. Known: {PRESENT_MODE_NAMES}"
                );
                return (auto, format!("auto, after an unusable {PRESENT_MODE_KEY}"));
            }
        }
    }

    (auto, "auto".to_string())
}

/// What the flag layers say about [`PRESENT_MODE_KEY`], if anything.
fn present_mode_from_flags() -> Option<(String, String)> {
    let resolved = crate::flags::resolve(crate::flags::collect());
    let entry = resolved.get(PRESENT_MODE_KEY)?;
    Some((entry.source.describe(), entry.value.clone()))
}

/// The present mode this process will ask for. `auto` is MAILBOX for latency:
/// FIFO queues presents against the display clock and the mouse feels floaty
/// (ADR-044). Decided once, because changing it needs a new swapchain, which the
/// engine controls.
fn present_mode_choice() -> PresentModeChoice {
    static CHOICE: OnceLock<PresentModeChoice> = OnceLock::new();
    *CHOICE.get_or_init(|| {
        let (choice, source) = resolve_present_mode(std::env::var(PRESENT_MODE_ENV).ok(), present_mode_from_flags());
        tracing::info!(target: "vulkan", "present mode setting is {source}");
        choice
    })
}

/// What the driver supports for this surface, or `None` if the query failed, in
/// which case the engine's present mode is left alone rather than guessed.
fn supported_present_modes(surface: u64) -> Option<Vec<i32>> {
    type Fn_ = extern "C" fn(*mut c_void, u64, *mut u32, *mut i32) -> i32;
    // SAFETY: the specification's signature for this name.
    let (f, physical_device) = unsafe { physical_device_command::<Fn_>(c"vkGetPhysicalDeviceSurfacePresentModesKHR") }?;

    // The two-call idiom, the same one
    // `vk_enumerate_instance_extension_properties` runs against the host.
    let mut count: u32 = 0;
    if f(physical_device, surface, &mut count, std::ptr::null_mut()) != VK_SUCCESS {
        return None;
    }
    let mut modes = vec![0i32; count as usize];
    if count > 0 && f(physical_device, surface, &mut count, modes.as_mut_ptr()) != VK_SUCCESS {
        return None;
    }
    modes.truncate(count as usize);
    Some(modes)
}

/// The surface's `(minImageCount, maxImageCount)`, max 0 meaning no limit.
/// `None` when the question cannot be asked.
fn surface_image_count_limits(surface: u64) -> Option<(u32, u32)> {
    surface_capabilities(surface).map(|c| (c.min_image_count, c.max_image_count))
}

/// `info` with `presentMode` substituted when the driver has something better
/// than what the engine asked for. This overrides a choice the engine made, so
/// the chosen mode is always logged and `CORDIAL_PRESENT_MODE=off` forwards the
/// engine's own. FIFO is the fallback on every path, the one mode the
/// specification guarantees.
///
/// Sober #2180 is this renderer crashing on the first render-target resize on
/// NVIDIA 535 and 550 only (`docs/analysis/nvidia-support.md`), so it says
/// nothing about #35 or #39; `CORDIAL_GRAPHICS=gles` is something for those
/// reporters to try, not an established mitigation.
pub(super) fn with_present_mode(info: &VkSwapchainCreateInfoKHR) -> VkSwapchainCreateInfoKHR {
    // One line per swapchain: with a clipped or letterboxed client, the size it
    // was built at is the first thing to know.
    tracing::info!(
        target: "vulkan",
        "vkCreateSwapchainKHR extent {}x{}, minImageCount {} (old swapchain {})",
        info.image_extent.width,
        info.image_extent.height,
        info.min_image_count,
        if info.old_swapchain == 0 { "none" } else { "recreated" },
    );
    let asked = info.present_mode;

    let PresentModeChoice::Prefer(preferences) = present_mode_choice() else {
        tracing::info!(
            target: "vulkan",
            "swapchain present mode {} (the engine's own choice; \
             CORDIAL_PRESENT_MODE=off)",
            present_mode_name(asked)
        );
        return *info;
    };

    let Some(supported) = supported_present_modes(info.surface) else {
        tracing::info!(
            target: "vulkan",
            "swapchain present mode {} (could not ask the driver what it \
             supports, so the engine's own choice stands)",
            present_mode_name(asked)
        );
        return *info;
    };
    let advertised: Vec<&str> = supported.iter().map(|&m| present_mode_name(m)).collect();

    let chosen = preferences.iter().copied().find(|m| supported.contains(m)).unwrap_or(asked);
    if chosen == asked {
        tracing::info!(
            target: "vulkan",
            "swapchain present mode {} (unchanged; driver offers {})",
            present_mode_name(asked),
            advertised.join(", ")
        );
        return *info;
    }

    tracing::info!(
        target: "vulkan",
        "swapchain present mode {} -> {} (driver offers {})",
        present_mode_name(asked),
        present_mode_name(chosen),
        advertised.join(", ")
    );
    // FIFO works with two images, but MAILBOX and IMMEDIATE replace the pending
    // one, and with two the renderer stalls in `vkAcquireNextImageKHR`. Raised
    // to 3, never lowered, within `maxImageCount` (0 means no limit). The engine
    // has asked for 3 or 4 so far.
    let mut images = info.min_image_count;
    if !matches!(chosen, VK_PRESENT_MODE_FIFO_KHR | VK_PRESENT_MODE_FIFO_RELAXED_KHR) && images < 3 {
        match surface_image_count_limits(info.surface) {
            Some((_, max)) if max != 0 && max < 3 => tracing::debug!(
                target: "vulkan",
                "minImageCount stays {images}; {} wants three and the driver \
                 caps this surface at {max}",
                present_mode_name(chosen),
            ),
            Some(_) => {
                tracing::debug!(
                    target: "vulkan",
                    "minImageCount {images} -> 3 (a replacement mode needs a \
                     spare image; two would stall the renderer on the refresh {} exists to skip)",
                    present_mode_name(chosen),
                );
                images = 3;
            }
            None => tracing::debug!(
                target: "vulkan",
                "minImageCount stays {images}; could not ask the driver how \
                 many images this surface allows"
            ),
        }
    }
    VkSwapchainCreateInfoKHR { present_mode: chosen, min_image_count: images, ..*info }
}

/// `vkGetPhysicalDeviceSurfacePresentModesKHR`, retried on NVIDIA if it fails
/// the way hybrid laptops under Wayland have been reported to: `VK_ERROR_UNKNOWN`
/// on the first launch of a boot, fatal to the engine, cured by using the GPU
/// once. **`INFERRED` that a pause and a second ask helps.** See
/// [`cordial_host_core::nvidia::retry`].
pub(super) extern "C" fn vk_get_physical_device_surface_present_modes_khr(
    physical_device: *mut c_void,
    surface: u64,
    count: *mut u32,
    modes: *mut i32,
) -> i32 {
    let Some(f) = HOST_GET_PRESENT_MODES.get() else { return VK_ERROR_INITIALIZATION_FAILED };
    if !is_nvidia_device(physical_device) {
        return f(physical_device, surface, count, modes);
    }
    static ARMED: std::sync::Once = std::sync::Once::new();
    ARMED.call_once(|| {
        tracing::info!(target: "vulkan", "NVIDIA device: present-mode queries will be retried if the driver refuses them")
    });
    let injected = injected_failures_left();
    let result = cordial_host_core::nvidia::retry(
        || {
            // Test-only: fail the call while the counter lasts. `fetch_update` is
            // renamed `try_update` from Rust 1.95; the old name builds everywhere.
            #[allow(deprecated)]
            let took = injected.fetch_update(
                std::sync::atomic::Ordering::Relaxed,
                std::sync::atomic::Ordering::Relaxed,
                |n| n.checked_sub(1),
            );
            if took.is_ok() {
                -13
            } else {
                f(physical_device, surface, count, modes)
            }
        },
        |ms| std::thread::sleep(std::time::Duration::from_millis(ms)),
        cordial_host_core::nvidia::retryable_present_modes_error,
    );
    if result.attempts > 1 {
        tracing::warn!(
            target: "vulkan",
            "NVIDIA present-modes query took {} attempts and ended at {}",
            result.attempts, result.rc
        );
    }
    if cordial_host_core::nvidia::retryable_present_modes_error(result.rc) {
        tracing::warn!(
            target: "vulkan",
            "{} (last result {}); the engine will report it",
            cordial_host_core::nvidia::PRESENT_MODES_GAVE_UP_MARKER,
            result.rc
        );
    }
    result.rc
}

pub(super) static HOST_GET_PRESENT_MODES: HostFn<extern "C" fn(*mut c_void, u64, *mut u32, *mut i32) -> i32> =
    HostFn::new();

/// How many more calls `CORDIAL_TEST_FAIL_PRESENT_MODES` will fail.
pub(super) fn injected_failures_left() -> &'static std::sync::atomic::AtomicU32 {
    static LEFT: OnceLock<std::sync::atomic::AtomicU32> = OnceLock::new();
    LEFT.get_or_init(|| {
        let n = std::env::var(cordial_host_core::nvidia::FAIL_PRESENT_MODES_ENV)
            .ok()
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0);
        std::sync::atomic::AtomicU32::new(n)
    })
}
