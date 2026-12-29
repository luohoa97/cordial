//! The Graphics card row (#536, ADR-093). `CORDIAL_GPU` names one card, and the
//! engine's `vkEnumeratePhysicalDevices` answers with that one alone.
//!
//! Filtered here rather than left to driver variables: `MESA_VK_DEVICE_SELECT`
//! only reorders the list (ADR-042), needs Mesa's layer, cannot tell two
//! identical cards apart and means nothing to NVIDIA's driver.

use std::ffi::{c_void, CStr};
use std::sync::atomic::{AtomicBool, Ordering};

use cordial_host_core::gpu::{self, Card};
use cordial_host_core::vulkan_probe::{self, Device, PfnVoid};

pub const ENV: &str = "CORDIAL_GPU";

/// Variables that already choose a card or a driver. Whoever set one meant it, so
/// the setting stands aside. Not `__GLX_VENDOR_LIBRARY_NAME`, which some NVIDIA
/// setups set for the whole session.
const THEIRS: [&str; 8] = [
    "DRI_PRIME",
    "MESA_VK_DEVICE_SELECT",
    "MESA_VK_DEVICE_SELECT_FORCE_DEFAULT_DEVICE",
    "__NV_PRIME_RENDER_OFFLOAD",
    "__VK_LAYER_NV_optimus",
    "VK_DRIVER_FILES",
    "VK_ICD_FILENAMES",
    "VK_LOADER_DRIVERS_SELECT",
];

/// What to do about a choice, before any driver is loaded.
#[derive(Debug, PartialEq)]
enum Plan {
    /// The user's own variable: drop the choice.
    Theirs(&'static str),
    /// No adapter here matches, so there is nothing to point OpenGL ES at. The
    /// filter still looks at what Vulkan lists.
    NoAdapter,
    /// OpenGL ES has no device list to filter, so the driver is told.
    Driver(&'static str, String),
}

fn plan(choice: &str, is_set: impl Fn(&str) -> bool, cards: &[Card]) -> Plan {
    if let Some(name) = THEIRS.into_iter().find(|&name| is_set(name)) {
        return Plan::Theirs(name);
    }
    match gpu::pick(choice, cards.iter().map(|c| (c.vendor, c.device, Some(c.pci.as_str())))) {
        None => Plan::NoAdapter,
        Some(i) if cards[i].driver.as_deref() == Some("nvidia") => {
            Plan::Driver("__NV_PRIME_RENDER_OFFLOAD", "1".into())
        }
        Some(i) => Plan::Driver("DRI_PRIME", format!("pci-{}", cards[i].pci.replace([':', '.'], "_"))),
    }
}

fn chosen() -> Option<String> {
    std::env::var(ENV).ok().filter(|v| !v.is_empty())
}

/// Settle `CORDIAL_GPU` against the rest of the environment. Run while the
/// process has one thread (it writes variables) and after anything that
/// re-executes it, or the second pass would take its own `DRI_PRIME` for the
/// user's. Judged here and not in the launcher, which cannot see what a launch
/// wrapper such as `prime-run` sets.
pub fn apply() {
    let Some(choice) = chosen() else { return };
    match plan(&choice, |name| std::env::var_os(name).is_some(), &gpu::cards()) {
        Plan::Theirs(name) => {
            tracing::info!(target: "vulkan", "the graphics card choice ({choice}) is not applied: {name} is set");
            // SAFETY: one thread, per the doc above.
            unsafe { std::env::remove_var(ENV) };
        }
        Plan::NoAdapter => {
            tracing::warn!(target: "vulkan", "the graphics card chosen in Settings ({choice}) is not among this machine's display adapters, so OpenGL ES is left to the driver");
        }
        Plan::Driver(name, value) => {
            tracing::info!(target: "vulkan", "graphics card chosen in Settings: {choice} ({name}={value})");
            // SAFETY: one thread, per the doc above.
            unsafe { std::env::set_var(name, value) };
        }
    }
}

/// Whether [`enumerate`] has a choice to apply. With none, the engine gets the
/// host's own command and nothing here runs.
pub(super) fn active() -> bool {
    chosen().is_some()
}

type Enumerate = unsafe extern "C" fn(*mut c_void, *mut u32, *mut *mut c_void) -> i32;

/// `vkEnumeratePhysicalDevices`, answering with the chosen card alone. A card
/// Vulkan does not list leaves the host's own answer as it was, which is what
/// Automatic is.
///
/// ponytail: device groups are not filtered. Roblox has not been seen to use
/// them; if it does, the same answer goes in `vkEnumeratePhysicalDeviceGroups`.
pub(super) unsafe extern "C" fn enumerate(instance: *mut c_void, count: *mut u32, devices: *mut *mut c_void) -> i32 {
    let command = |name: &CStr| super::vulkan::instance_proc(instance, name);
    // SAFETY: resolved from the host loader for exactly this name, and a null
    // pointer is `None`.
    let host = unsafe { std::mem::transmute::<*mut c_void, Option<Enumerate>>(command(c"vkEnumeratePhysicalDevices")) };
    let Some(host) = host else { return super::vulkan::VK_ERROR_INITIALIZATION_FAILED };
    let mut total = 0;
    // SAFETY: the two-call idiom against the caller's own instance, with `all`
    // holding as many slots as `total` says.
    let all = unsafe {
        let mut rc = host(instance, &mut total, std::ptr::null_mut());
        let mut all = vec![std::ptr::null_mut(); total as usize];
        if rc == 0 {
            rc = host(instance, &mut total, all.as_mut_ptr());
        }
        all.truncate(if rc == 0 || rc == super::vulkan::VK_INCOMPLETE { total as usize } else { 0 });
        all
    };
    // SAFETY: a null pointer is `None`, and each name has the type `describe`
    // expects of it.
    let [props2, props1] = [c"vkGetPhysicalDeviceProperties2", c"vkGetPhysicalDeviceProperties"]
        .map(|name| unsafe { std::mem::transmute::<*mut c_void, PfnVoid>(command(name)) });
    // SAFETY: `all` came from this instance, as did the two commands.
    let described: Vec<(*mut c_void, Device)> =
        all.iter().filter_map(|&d| unsafe { vulkan_probe::describe(d, props2, props1) }.map(|id| (d, id))).collect();
    let choice = chosen().unwrap_or_default();
    let found = gpu::pick(&choice, described.iter().map(|(_, d)| (d.vendor_id, d.device_id, d.pci.as_deref())));
    report(&choice, found.map(|i| &described[i].1), described.len());
    match found {
        // SAFETY: the caller's own out-parameters, under the same contract.
        Some(i) => unsafe { answer(described[i].0, count, devices) },
        // SAFETY: as above.
        None => unsafe { host(instance, count, devices) },
    }
}

/// Once: the engine enumerates more than once a launch.
fn report(choice: &str, found: Option<&Device>, listed: usize) {
    static SAID: AtomicBool = AtomicBool::new(false);
    if SAID.swap(true, Ordering::Relaxed) {
        return;
    }
    match found {
        Some(d) => tracing::info!(
            target: "vulkan",
            "showing Roblox only the graphics card chosen in Settings: {} ({}), one of {listed} Vulkan lists",
            d.name,
            gpu::id(d.vendor_id, d.device_id, d.pci.as_deref()),
        ),
        None => tracing::warn!(
            target: "vulkan",
            "the graphics card chosen in Settings ({choice}) is not among the {listed} Vulkan lists, so Automatic is used"
        ),
    }
}

/// The two-call idiom over a list of one.
///
/// # Safety
///
/// `count` is writable, and `devices` is null or holds `*count` slots.
unsafe fn answer(card: *mut c_void, count: *mut u32, devices: *mut *mut c_void) -> i32 {
    // SAFETY: the caller's contract.
    unsafe {
        if !devices.is_null() {
            if *count == 0 {
                return super::vulkan::VK_INCOMPLETE;
            }
            *devices = card;
        }
        *count = 1;
    }
    0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(vendor: u32, pci: &str, driver: &str) -> Card {
        Card { vendor, device: 1, pci: pci.into(), driver: Some(driver.into()) }
    }

    fn laptop() -> [Card; 2] {
        [card(0x8086, "0000:00:02.0", "i915"), card(0x10de, "0000:01:00.0", "nvidia")]
    }

    #[test]
    fn each_driver_is_told_in_its_own_words() {
        let unset = |_: &str| false;
        assert_eq!(
            plan("8086:0001@0000:00:02.0", unset, &laptop()),
            Plan::Driver("DRI_PRIME", "pci-0000_00_02_0".into())
        );
        assert_eq!(
            plan("10de:0001@0000:01:00.0", unset, &laptop()),
            Plan::Driver("__NV_PRIME_RENDER_OFFLOAD", "1".into())
        );
        assert_eq!(plan("1002:0001@0000:03:00.0", unset, &laptop()), Plan::NoAdapter);
    }

    #[test]
    fn a_variable_the_user_set_wins() {
        for theirs in THEIRS {
            assert_eq!(plan("8086:0001", |name| name == theirs, &laptop()), Plan::Theirs(theirs));
        }
        assert!(matches!(plan("8086:0001", |name| name == "__GLX_VENDOR_LIBRARY_NAME", &laptop()), Plan::Driver(..)));
    }

    #[test]
    fn the_engine_reads_a_list_of_one_in_two_calls() {
        let chosen = std::ptr::without_provenance_mut::<c_void>(7);
        let mut slots = [std::ptr::null_mut(); 2];
        let mut count = 9;
        // SAFETY: `count` is a local, and `slots` holds as many as it is said to.
        unsafe {
            assert_eq!((answer(chosen, &mut count, std::ptr::null_mut()), count), (0, 1));
            count = 2;
            assert_eq!((answer(chosen, &mut count, slots.as_mut_ptr()), count), (0, 1));
            count = 0;
            assert_eq!(answer(chosen, &mut count, slots.as_mut_ptr()), 5);
        }
        assert_eq!(slots, [chosen, std::ptr::null_mut()]);
    }
}
