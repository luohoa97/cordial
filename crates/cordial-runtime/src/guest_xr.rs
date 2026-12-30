//! The arm64 guest's `libopenxr_loader.so` (docs/vr/dynarmic-design.md §3.2).
//!
//! Every OpenXR command is a stub that moves AAPCS64 arguments into a call on the
//! **host's own loader**. Signatures are generated from `xr.xml`
//! (`tools/vr/gen-guest-xr.py`); structs lay out identically
//! (`tests::layout_gate`), so plain data crosses unchanged.
//!
//! The exceptions: `xrInitializeLoaderKHR` is accepted here, the desktop loader
//! needing nothing. `xrCreateInstance` drops
//! `XR_KHR_android_create_instance` from a copy and wraps a debug callback.
//! `pfnGetInstanceProcAddr` becomes Cordial's native one, with the nested Vulkan
//! chains translated by `guest_vk`, so the handles work with the guest's stubs.
//! Frames are counted at `xrEndFrame`, since an XR engine never presents.
//!
//! `guest_xr_keyboard` adds a keyboard for text boxes to host copies of some
//! calls' arguments, and hides a trigger pull it owns from the engine.
//!
//! No guest memory is written except where a command's contract writes it.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicI32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use cordial_guest::{Fault, Handler, Ret, Runtime, Ty};

#[path = "guest_xr_table.rs"]
#[allow(dead_code)]
mod table;

#[path = "guest_xr_input.rs"]
mod input;

#[path = "guest_xr_keyboard.rs"]
mod keyboard;

#[path = "guest_xr_keys.rs"]
mod keys;

#[path = "guest_xr_views.rs"]
mod views;

const XR_SUCCESS: i32 = 0;
const XR_ERROR_VALIDATION_FAILURE: i32 = -1;
const XR_ERROR_FUNCTION_UNSUPPORTED: i32 = -7;
const XR_ERROR_HANDLE_INVALID: i32 = -12;
const XR_ERROR_RUNTIME_UNAVAILABLE: i32 = -51;

const XR_TYPE_EVENT_DATA_SESSION_STATE_CHANGED: u32 = 18;
const XR_TYPE_SWAPCHAIN_CREATE_INFO: u32 = 9;
const XR_TYPE_COMPOSITION_LAYER_PROJECTION: u32 = 35;
const XR_TYPE_INSTANCE_CREATE_INFO_ANDROID_KHR: u32 = 1_000_008_000;
const XR_TYPE_GRAPHICS_BINDING_VULKAN_KHR: u32 = 1_000_025_000;
const XR_TYPE_LOADER_INIT_INFO_ANDROID_KHR: u32 = 1_000_089_000;
const ANDROID_CREATE_INSTANCE: &[u8] = b"XR_KHR_android_create_instance";

fn unsupported(thunk: &str, why: String) -> Fault {
    Fault::Unsupported { thunk: thunk.to_owned(), why }
}

/// Offset of `member` in `strukt`, from the generated table (x86-64, equal to
/// aarch64 by the gate). A name missing from the table is a bug here, caught
/// by `tests::every_offset_used_is_generated`.
fn off(strukt: &str, member: &str) -> usize {
    table::OFFSETS
        .iter()
        .find(|r| r.0 == strukt && r.1 == member)
        .unwrap_or_else(|| panic!("{strukt}.{member} is not in the generated offsets"))
        .2
}

fn signature(name: &str) -> Option<(&'static str, &'static [Ty], Ret)> {
    static S: OnceLock<HashMap<&'static str, (&'static [Ty], Ret)>> = OnceLock::new();
    S.get_or_init(|| table::XR.iter().map(|&(n, a, r)| (n, (a, r))).collect())
        .get_key_value(name)
        .map(|(&n, &(a, r))| (n, a, r))
}

fn type_size(ty: u32) -> Option<(&'static str, usize)> {
    table::TYPE_SIZES.binary_search_by_key(&ty, |r| r.0).ok().map(|i| (table::TYPE_SIZES[i].1, table::TYPE_SIZES[i].2))
}

// ------------------------------------------------------------ host loader

struct HostXr {
    lib: usize,
}

unsafe extern "C" {
    // The host's dlopen, as in `android::vulkan`: the guest's own dlopen is
    // the bionic linker's, which is what this module answers for.
    fn dlopen(filename: *const c_char, flags: i32) -> *mut c_void;
    fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
}

/// The host loader, opened once. `CORDIAL_NO_OPENXR=1` makes it absent, which
/// is the control: every command then answers as M5's virtual loader did.
fn host() -> Option<&'static HostXr> {
    static H: OnceLock<Option<HostXr>> = OnceLock::new();
    H.get_or_init(|| {
        if std::env::var_os("CORDIAL_NO_OPENXR").is_some() {
            eprintln!("[guest] openxr: CORDIAL_NO_OPENXR is set; no host loader");
            return None;
        }
        for name in [c"libopenxr_loader.so.1", c"libopenxr_loader.so"] {
            // SAFETY: literal sonames; the handle is never closed.
            let lib = unsafe { dlopen(name.as_ptr(), 2) };
            if lib.is_null() {
                continue;
            }
            // SAFETY: the loader's documented export.
            if unsafe { dlsym(lib, c"xrGetInstanceProcAddr".as_ptr()) }.is_null() {
                continue;
            }
            eprintln!(
                "[guest] openxr: host loader {} (XR_RUNTIME_JSON={})",
                name.to_string_lossy(),
                std::env::var("XR_RUNTIME_JSON").unwrap_or_else(|_| "unset, so the active runtime".into())
            );
            return Some(HostXr { lib: lib as usize });
        }
        eprintln!("[guest] openxr: no host libopenxr_loader.so.1; answering as a loader with no runtime");
        None
    })
    .as_ref()
}

/// The host function for a command the engine imports directly: the
/// loader's own export, which dispatches through the instance.
fn host_export(name: &str) -> Option<usize> {
    let h = host()?;
    let c = std::ffi::CString::new(name).ok()?;
    // SAFETY: the open loader, a NUL-terminated name.
    let p = unsafe { dlsym(h.lib as *mut c_void, c.as_ptr()) };
    (!p.is_null()).then_some(p as usize)
}

// ------------------------------------------------------------- stub making

/// The guest stub for a directly imported OpenXR command. The host function
/// is looked up at the first call, so linking the engine never opens the
/// host loader.
pub fn import(name: &str) -> Handler {
    let name: &'static str = Box::leak(name.to_owned().into_boxed_str());
    let resolved: OnceLock<Option<Handler>> = OnceLock::new();
    Box::new(move |c| {
        let h = resolved.get_or_init(|| {
            if name == "xrInitializeLoaderKHR" {
                return Some(initialize_loader());
            }
            let host = host_export(name)?;
            Some(handler(c.runtime(), name, host))
        });
        match h {
            Some(h) => h(c),
            None => {
                no_runtime(c, name);
                Ok(())
            }
        }
    })
}

/// M5's answer, kept for a host with no loader: the entry points that need
/// no handle report `XR_ERROR_RUNTIME_UNAVAILABLE`, and everything else,
/// which needs a handle nothing could have issued, `XR_ERROR_HANDLE_INVALID`.
fn no_runtime(c: &cordial_guest::Call, name: &str) {
    let r = match name {
        "xrCreateInstance" | "xrEnumerateInstanceExtensionProperties" | "xrEnumerateApiLayerProperties" => {
            XR_ERROR_RUNTIME_UNAVAILABLE
        }
        "xrGetInstanceProcAddr" => {
            if c.x(2) != 0 {
                // SAFETY: the guest's PFN_xrVoidFunction*, cleared on failure as
                // the specification requires.
                unsafe { (c.x(2) as *mut u64).write(0) };
            }
            if c.x(0) == 0 {
                XR_ERROR_RUNTIME_UNAVAILABLE
            } else {
                XR_ERROR_HANDLE_INVALID
            }
        }
        _ => XR_ERROR_HANDLE_INVALID,
    };
    say_once(format!("{name} -> {} (no host loader)", result_name(r)));
    c.set_x(0, r as i64 as u64);
}

/// What a fetched stub calls now, or the `XrResult` it answers with instead.
type Slot = Arc<Mutex<Result<Arc<Handler>, i32>>>;

struct Fetched {
    stub: u64,
    /// The host `xrGetInstanceProcAddr` the command came from.
    gipa: usize,
    slot: Slot,
}

/// Every stub `xrGetInstanceProcAddr` has handed the guest, one per command. A
/// host pointer is good for its own instance only, but the engine keeps the
/// guest's stub across instances, so what is behind it is re-resolved. Keeping
/// the loader library loaded instead (`RTLD_NODELETE`) kept SteamVR's record of
/// the destroyed `VkInstance` and aborted the Vulkan loader (#154).
static FETCHED: std::sync::LazyLock<Mutex<HashMap<&'static str, Fetched>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// The commands the loader answers itself, with or without an instance: they
/// have to work between two instances, and the loader is never closed.
const LOADERS_OWN: [&str; 4] = [
    "xrGetInstanceProcAddr",
    "xrCreateInstance",
    "xrEnumerateInstanceExtensionProperties",
    "xrEnumerateApiLayerProperties",
];

/// The guest's stub for command `name`, over `host` until the instance goes:
/// what `xrGetInstanceProcAddr` hands the guest.
fn wrap(rt: &Arc<Runtime>, name: &str, gipa: usize, host: usize) -> Option<u64> {
    let (name, _, _) = signature(name)?;
    let mut fetched = FETCHED.lock().unwrap();
    let f = fetched.entry(name).or_insert_with(|| {
        let slot: Slot = Arc::new(Mutex::new(Err(XR_ERROR_HANDLE_INVALID)));
        let behind = slot.clone();
        let stub = rt.register(
            name,
            Box::new(move |c| {
                // Taken out of the lock: the call may block, and
                // xrDestroyInstance's own replaces what is in the slot.
                let now = behind.lock().unwrap().clone();
                match now {
                    Ok(h) => h(c),
                    Err(r) => {
                        say_once(format!("{name} -> {} (kept from an earlier instance)", result_name(r)));
                        c.set_x(0, r as i64 as u64);
                        Ok(())
                    }
                }
            }),
        );
        Fetched { stub, gipa, slot }
    });
    let mut now = f.slot.lock().unwrap();
    if now.is_err() {
        *now = Ok(Arc::new(handler(rt, name, host)));
    }
    Some(f.stub)
}

/// After `xrCreateInstance`: every stub the guest already holds is put over the
/// new instance's function, or over the error the runtime gives for it.
fn refetch(rt: &Arc<Runtime>, instance: u64) -> Result<(), Fault> {
    for (&name, f) in FETCHED.lock().unwrap().iter().filter(|(n, _)| !LOADERS_OWN.contains(n)) {
        let (r, host) = lookup(f.gipa, instance, name)?;
        *f.slot.lock().unwrap() = if host == 0 { Err(r) } else { Ok(Arc::new(handler(rt, name, host))) };
    }
    Ok(())
}

/// After `xrDestroyInstance`: the runtime may be unmapped, so no stub may call
/// into it. No handle is valid now, which is what each answers.
fn forget() {
    for (_, f) in FETCHED.lock().unwrap().iter().filter(|(n, _)| !LOADERS_OWN.contains(n)) {
        *f.slot.lock().unwrap() = Err(XR_ERROR_HANDLE_INVALID);
    }
}

/// The host's `xrGetInstanceProcAddr(instance, name)`: its result, and the
/// function, 0 exactly when the result is an error.
fn lookup(gipa: usize, instance: u64, name: &str) -> Result<(i32, usize), Fault> {
    let Ok(name) = std::ffi::CString::new(name) else { return Ok((XR_ERROR_VALIDATION_FAILURE, 0)) };
    let mut f = 0u64;
    // SAFETY: the host loader's xrGetInstanceProcAddr, a NUL-terminated name
    // and an out-pointer, both alive for the call.
    let r = unsafe {
        cordial_guest::invoke(
            "xrGetInstanceProcAddr",
            gipa as *const c_void,
            &[Ty::U64, Ty::Ptr, Ty::Ptr],
            &[instance, name.as_ptr() as u64, &mut f as *mut u64 as u64],
        )
    }?
    .rax as i32;
    Ok(match (r, f) {
        (r, _) if r < 0 => (r, 0),
        (_, 0) => (XR_ERROR_FUNCTION_UNSUPPORTED, 0),
        (r, f) => (r, f as usize),
    })
}

/// The handler for one command over its host function.
fn handler(_rt: &Arc<Runtime>, name: &'static str, host: usize) -> Handler {
    let Some((_, args, ret)) = signature(name) else {
        let why = table::REFUSED.iter().find(|r| r.0 == name).map_or("not in the generated table", |r| r.1);
        let why = why.to_owned();
        return Box::new(move |_| Err(unsupported(name, why.clone())));
    };
    match name {
        "xrGetInstanceProcAddr" => get_instance_proc_addr(host),
        "xrInitializeLoaderKHR" => initialize_loader(),
        "xrCreateInstance" => create_instance(host),
        "xrCreateDebugUtilsMessengerEXT" => create_messenger(host),
        "xrCreateVulkanInstanceKHR" => create_vulkan(name, host, "XrVulkanInstanceCreateInfoKHR"),
        "xrCreateVulkanDeviceKHR" => create_vulkan(name, host, "XrVulkanDeviceCreateInfoKHR"),
        "xrCreateSwapchain" => create_swapchain(host),
        "xrApplyHapticFeedback" => apply_haptic(host),
        "xrStopHapticFeedback" => stop_haptic(host),
        _ => {
            let after = keyboard::hooked(name, observer(name));
            let logged = input::hook(name);
            let said: Mutex<BTreeSet<i32>> = Mutex::new(BTreeSet::new());
            Box::new(move |c| {
                let mut vals = cordial_guest::collect(c, args);
                let copy = after.before.as_ref().and_then(|before| before(&mut vals));
                // SAFETY: the host loader's function for `name`, whose SysV
                // signature `args` describes, with the guest's values; every
                // pointer is identity-mapped and every struct laid out alike.
                let mut out = unsafe { cordial_guest::invoke(name, host as *const c_void, args, &vals) }?;
                // Only the keyboard replaces an argument. A runtime that will not
                // have its copy is given the engine's own call.
                if copy.is_some() && (out.rax as i32) < 0 {
                    keyboard::refused(name, out.rax as i32);
                    vals = cordial_guest::collect(c, args);
                    // SAFETY: as above, with the guest's values unchanged.
                    out = unsafe { cordial_guest::invoke(name, host as *const c_void, args, &vals) }?;
                }
                cordial_guest::write_ret(c, ret, &out);
                let r = out.rax as i32;
                if let Some(obs) = &after.after {
                    obs(&vals, r);
                }
                if let Some(obs) = &logged {
                    obs(&vals, r);
                }
                if worth_saying(&mut said.lock().unwrap(), r, after.quiet_success) {
                    say(format!("{name} -> {}", result_name(r)));
                }
                Ok(())
            })
        }
    }
}

/// Whether a result is new enough to log: once per code, errors included, or a
/// per-frame failure pushes everything else out of a saved log (#154).
fn worth_saying(said: &mut BTreeSet<i32>, r: i32, quiet_success: bool) -> bool {
    said.insert(r) && (r < 0 || !quiet_success)
}

type Observe = Box<dyn Fn(&[u64], i32) + Send + Sync>;
/// May replace an argument, returning whatever the replacement points into so
/// it outlives the call.
type Before = Box<dyn Fn(&mut [u64]) -> Option<Box<[u64]>> + Send + Sync>;

/// What the bridge notes around a pass-through command: frame timing, the
/// swapchains and session the capture needs, and session state.
struct Observer {
    before: Option<Before>,
    after: Option<Observe>,
    /// Said at the first result only, not once per distinct success code:
    /// the per-frame commands.
    quiet_success: bool,
}

fn observer(name: &str) -> Observer {
    let none = Observer { before: None, after: None, quiet_success: false };
    let after = |f: Observe| Observer { before: None, after: Some(f), quiet_success: false };
    match name {
        "xrEnumerateInstanceExtensionProperties" => after(Box::new(|v, r| {
            if r == XR_SUCCESS && v[2] != 0 && v[3] != 0 {
                // SAFETY: the guest's count and XrExtensionProperties array,
                // just filled by the loader.
                let n = unsafe { *(v[2] as *const u32) } as usize;
                let stride = type_size(2).map_or(152, |t| t.1);
                // SAFETY: `n` entries of `stride` bytes, extensionName at 16.
                let names: Vec<String> = (0..n)
                    .map(|i| unsafe {
                        CStr::from_ptr((v[3] as usize + i * stride + 16) as *const c_char)
                            .to_string_lossy()
                            .into_owned()
                    })
                    .collect();
                say_once(format!("the runtime reports {n} instance extensions: {}", names.join(" ")));
            }
        })),
        "xrGetSystemProperties" => after(Box::new(|v, r| {
            if r == XR_SUCCESS {
                // SAFETY: the XrSystemProperties the guest passed, just filled.
                let name = unsafe {
                    CStr::from_ptr((v[2] as usize + off("XrSystemProperties", "systemName")) as *const c_char)
                };
                // SAFETY: as above.
                let vendor = unsafe { *((v[2] as usize + off("XrSystemProperties", "vendorId")) as *const u32) };
                let g = v[2] as usize + off("XrSystemProperties", "graphicsProperties");
                // SAFETY: the XrSystemGraphicsProperties inside it: three uint32_t.
                let (w, h, layers) =
                    unsafe { (*(g as *const u32), *((g + 4) as *const u32), *((g + 8) as *const u32)) };
                say_once(format!(
                    "system \"{}\", vendor {vendor:#x}, max swapchain {w}x{h}, {layers} layers",
                    name.to_string_lossy()
                ));
            }
        })),
        "xrCreateSession" => after(Box::new(|v, r| {
            // SAFETY: the guest's XrSessionCreateInfo chain, read only.
            unsafe { note_session(v[1], v[2], r) };
        })),
        "xrDestroyInstance" => after(Box::new(|_, r| {
            if r == XR_SUCCESS {
                forget();
            }
        })),
        "xrDestroySwapchain" => after(Box::new(|v, _| {
            XR.lock().unwrap().swapchains.remove(&v[0]);
        })),
        "xrEnumerateSwapchainImages" => after(Box::new(|v, r| {
            if r == XR_SUCCESS && v[3] != 0 {
                // SAFETY: the count and XrSwapchainImageVulkanKHR array the
                // runtime just filled.
                unsafe { note_images(v[0], *(v[2] as *const u32), v[3]) };
            }
        })),
        "xrAcquireSwapchainImage" => Observer {
            before: None,
            after: Some(Box::new(|v, r| {
                if r == XR_SUCCESS && v[2] != 0 {
                    // SAFETY: the index the runtime just wrote.
                    let i = unsafe { *(v[2] as *const u32) };
                    if let Some(s) = XR.lock().unwrap().swapchains.get_mut(&v[0]) {
                        s.acquired.push_back(i);
                    }
                }
            })),
            quiet_success: true,
        },
        "xrReleaseSwapchainImage" => Observer {
            before: Some(Box::new(|v| {
                release(v[0]);
                None
            })),
            after: None,
            quiet_success: true,
        },
        "xrWaitFrame" => Observer {
            before: None,
            after: Some(Box::new(|v, r| {
                if r == XR_SUCCESS && v[2] != 0 {
                    // SAFETY: the XrFrameState the runtime just filled.
                    let p = unsafe { *((v[2] as usize + off("XrFrameState", "predictedDisplayPeriod")) as *const i64) };
                    LAST_PERIOD.store(p as u64, Ordering::Relaxed);
                }
            })),
            quiet_success: true,
        },
        "xrEndFrame" => Observer {
            // SAFETY: the guest's XrFrameEndInfo, read only.
            before: Some(Box::new(|v| {
                unsafe { end_frame(v[1]) };
                None
            })),
            after: None,
            quiet_success: true,
        },
        "xrPollEvent" => Observer {
            before: None,
            after: Some(Box::new(|v, r| {
                if r == XR_SUCCESS && v[1] != 0 {
                    // SAFETY: the XrEventDataBuffer the runtime just filled.
                    unsafe { note_event(v[1]) };
                }
            })),
            quiet_success: true,
        },
        "xrRequestDisplayRefreshRateFB" => Observer {
            before: None,
            after: Some(Box::new(|v, r| {
                say_once(format!(
                    "xrRequestDisplayRefreshRateFB({} Hz) -> {}",
                    f32::from_bits(v[1] as u32),
                    result_name(r)
                ));
            })),
            quiet_success: true,
        },
        "xrGetDisplayRefreshRateFB" => after(Box::new(|v, r| {
            if r == XR_SUCCESS && v[1] != 0 {
                // SAFETY: the float the runtime just wrote.
                say_once(format!("xrGetDisplayRefreshRateFB -> {} Hz", unsafe { *(v[1] as *const f32) }));
            }
        })),
        "xrEnumerateViewConfigurationViews" => after(Box::new(|v, r| {
            if r == XR_SUCCESS && v[4] != 0 && v[5] != 0 {
                // SAFETY: the guest's count and XrViewConfigurationView array,
                // just filled by the runtime.
                let sizes = unsafe { view_config_text(*(v[4] as *const u32), v[5]) };
                say_once(format!("the runtime recommends for each eye: {sizes}"));
            }
        })),
        "xrCreateReferenceSpace" => after(Box::new(|v, r| {
            if r == XR_SUCCESS && v[1] != 0 && v[2] != 0 {
                let g = |m: &str| v[1] as usize + off("XrReferenceSpaceCreateInfo", m);
                // SAFETY: the guest's XrReferenceSpaceCreateInfo and the handle
                // just written.
                let (ty, pose, h) = unsafe {
                    (
                        *(g("referenceSpaceType") as *const u32),
                        std::ptr::read_unaligned(g("poseInReferenceSpace") as *const [f32; 7]),
                        *(v[2] as *const u64),
                    )
                };
                let name = match ty {
                    1 => "VIEW",
                    2 => "LOCAL",
                    3 => "STAGE",
                    1_000_426_000 => "LOCAL_FLOOR",
                    _ => "other",
                };
                say(format!("xrCreateReferenceSpace {h:#x}: type {ty} ({name}), at {pose:?}"));
            }
        })),
        "xrLocateViews" => {
            let parallel = views::wanted_parallel();
            Observer {
                before: None,
                after: Some(Box::new(move |v, r| {
                    if r == XR_SUCCESS && v[4] != 0 {
                        // SAFETY: the guest's XrViewLocateInfo, count and XrView
                        // array, the last two just written by the runtime.
                        unsafe { views::located(v[1], *(v[4] as *const u32), v[5], parallel) };
                    }
                })),
                quiet_success: true,
            }
        }
        "xrBeginFrame"
        | "xrLocateSpace"
        | "xrSyncActions"
        | "xrGetActionStateBoolean"
        | "xrGetActionStateFloat"
        | "xrWaitSwapchainImage"
        | "xrGetActionStatePose"
        | "xrApplyHapticFeedback"
        | "xrStopHapticFeedback"
        | "xrGetActionStateVector2f" => Observer { quiet_success: true, ..none },
        _ => none,
    }
}

// --------------------------------------------------------- special commands

/// `xrGetInstanceProcAddr`: the host's answer as a stub.
/// `xrInitializeLoaderKHR` is answered here (see `initialize_loader`).
fn get_instance_proc_addr(host: usize) -> Handler {
    Box::new(move |c| {
        let (inst, name_ptr, out) = (c.x(0), c.x(1), c.x(2) as *mut u64);
        if name_ptr == 0 || out.is_null() {
            c.set_x(0, XR_ERROR_VALIDATION_FAILURE as i64 as u64);
            return Ok(());
        }
        // SAFETY: the guest's NUL-terminated command name.
        let name = unsafe { CStr::from_ptr(name_ptr as *const c_char) }.to_string_lossy().into_owned();
        let (r, stub) = if name == "xrInitializeLoaderKHR" {
            (XR_SUCCESS, c.runtime().register("xrInitializeLoaderKHR", initialize_loader()))
        } else {
            match lookup(host, inst, &name)? {
                (r, 0) => (r, 0),
                (r, f) => match wrap(c.runtime(), &name, host, f) {
                    Some(s) => (r, s),
                    None => {
                        say_once(format!(
                            "xrGetInstanceProcAddr(\"{name}\"): the runtime has it, but it is not \
                                          in the generated table; answered XR_ERROR_FUNCTION_UNSUPPORTED"
                        ));
                        (XR_ERROR_FUNCTION_UNSUPPORTED, 0)
                    }
                },
            }
        };
        // SAFETY: the guest's PFN_xrVoidFunction*; null on failure, as the
        // specification requires.
        unsafe { out.write(stub) };
        say_once(format!("xrGetInstanceProcAddr(instance {inst:#x}, \"{name}\") -> {}", result_name(r)));
        c.set_x(0, r as i64 as u64);
        Ok(())
    })
}

/// `xrInitializeLoaderKHR`. The desktop loader needs no initialisation, so success
/// is truthful; the Android structure is recorded, not passed.
fn initialize_loader() -> Handler {
    Box::new(|c| {
        let info = c.x(0);
        let r = if info == 0 {
            XR_ERROR_VALIDATION_FAILURE
        } else {
            // SAFETY: the guest's structure, read only.
            let ty = unsafe { *(info as *const u32) };
            if ty == XR_TYPE_LOADER_INIT_INFO_ANDROID_KHR {
                // SAFETY: as above; an XrLoaderInitInfoAndroidKHR.
                let (vm, ctx) = unsafe {
                    (
                        *((info as usize + off("XrLoaderInitInfoAndroidKHR", "applicationVM")) as *const u64),
                        *((info as usize + off("XrLoaderInitInfoAndroidKHR", "applicationContext")) as *const u64),
                    )
                };
                say(format!(
                    "xrInitializeLoaderKHR(XrLoaderInitInfoAndroidKHR: applicationVM {vm:#x}, \
                             applicationContext {ctx:#x}) -> XR_SUCCESS; the desktop loader needs no \
                             initialisation, and the Android structure is not passed to it"
                ));
            } else {
                say(format!(
                    "xrInitializeLoaderKHR(type {ty}) -> XR_SUCCESS; the desktop loader needs no initialisation"
                ));
            }
            XR_SUCCESS
        };
        c.set_x(0, r as i64 as u64);
        Ok(())
    })
}

/// Host copies of a `next` chain's links, dropping those of type `strip` and
/// wrapping callback members. The top structure is always copied, so the caller
/// can edit it. A link type the headers do not declare is refused by name, since
/// its size is needed.
///
/// # Safety
///
/// `top` is a guest structure whose chain is well formed.
unsafe fn copy_chain(
    rt: &Arc<Runtime>,
    cmd: &str,
    top: u64,
    strip: &[u32],
    keep: &mut Vec<Box<[u64]>>,
) -> Result<(u64, Vec<u32>), Fault> {
    let mut nodes = Vec::new();
    let mut stripped = Vec::new();
    let mut p = top;
    while p != 0 {
        if nodes.len() + stripped.len() > 256 {
            return Err(unsupported(cmd, "a next chain longer than 256 links, or a cycle".into()));
        }
        // SAFETY: a link of the guest's chain: type at 0, next at 8.
        let ty = unsafe { *(p as *const u32) };
        if p != top && strip.contains(&ty) {
            stripped.push(ty);
        } else {
            nodes.push(p);
        }
        // SAFETY: as above.
        p = unsafe { *((p + 8) as *const u64) };
    }
    let mut copies: Vec<Box<[u64]>> = Vec::with_capacity(nodes.len());
    for &n in &nodes {
        // SAFETY: as above.
        let ty = unsafe { *(n as *const u32) };
        let (sname, size) = type_size(ty).ok_or_else(|| {
            unsupported(cmd, format!("type {ty} in the next chain is not in openxr.h or openxr_platform.h"))
        })?;
        let mut b = vec![0u64; size.div_ceil(8)].into_boxed_slice();
        // SAFETY: `size` bytes of the guest's structure, laid out as the host's.
        unsafe { std::ptr::copy_nonoverlapping(n as *const u8, b.as_mut_ptr().cast::<u8>(), size) };
        for &(_, _, moff, member, pfn) in table::PFN_MEMBERS.iter().filter(|r| r.1 == Some(ty)) {
            if pfn == "PFN_vkGetInstanceProcAddr" && n == top {
                continue; // create_vulkan's own to replace
            }
            if pfn != "PFN_xrDebugUtilsMessengerCallbackEXT" {
                return Err(unsupported(cmd, format!("{sname}.{member} in a next chain")));
            }
            b[moff / 8] = callback_entry(rt, pfn, b[moff / 8])?;
        }
        copies.push(b);
    }
    for i in 0..copies.len() {
        copies[i][1] = if i + 1 < copies.len() { copies[i + 1].as_ptr() as u64 } else { 0 };
    }
    let head = copies[0].as_ptr() as u64;
    keep.extend(copies);
    Ok((head, stripped))
}

fn callback_entry(rt: &Arc<Runtime>, pfn: &str, pc: u64) -> Result<u64, Fault> {
    static ENTRIES: Mutex<Option<HashMap<u64, u64>>> = Mutex::new(None);
    if pc == 0 {
        return Ok(0);
    }
    let mut m = ENTRIES.lock().unwrap();
    let m = m.get_or_insert_with(HashMap::new);
    if let Some(&e) = m.get(&pc) {
        return Ok(e);
    }
    let &(_, args, ret) = table::CALLBACKS
        .iter()
        .find(|r| r.0 == pfn)
        .ok_or_else(|| unsupported(pfn, "no generated signature".into()))?;
    let e =
        cordial_guest::host_entry(rt, pfn, pc, args.to_vec(), ret, None).map_err(|why| unsupported(pfn, why))? as u64;
    m.insert(pc, e);
    Ok(e)
}

/// The strings of a guest `const char* const*` array.
///
/// # Safety
///
/// `arr` holds `n` pointers to NUL-terminated strings.
unsafe fn strings(arr: u64, n: usize) -> Vec<(u64, String)> {
    (0..n)
        .map(|i| {
            // SAFETY: as the caller promises.
            let p = unsafe { *((arr as usize + i * 8) as *const u64) };
            // SAFETY: as the caller promises.
            (p, unsafe { CStr::from_ptr(p as *const c_char) }.to_string_lossy().into_owned())
        })
        .collect()
}

/// `xrCreateInstance(const XrInstanceCreateInfo*, XrInstance*)`.
fn create_instance(host: usize) -> Handler {
    Box::new(move |c| {
        let (info, out) = (c.x(0), c.x(1));
        if info == 0 {
            c.set_x(0, XR_ERROR_VALIDATION_FAILURE as i64 as u64);
            return Ok(());
        }
        let mut keep = Vec::new();
        // SAFETY: the guest's create info.
        let (copy, stripped) = unsafe {
            copy_chain(c.runtime(), "xrCreateInstance", info, &[XR_TYPE_INSTANCE_CREATE_INFO_ANDROID_KHR], &mut keep)
        }?;
        let (n_off, a_off) = (
            off("XrInstanceCreateInfo", "enabledExtensionCount"),
            off("XrInstanceCreateInfo", "enabledExtensionNames"),
        );
        let app = info as usize + off("XrInstanceCreateInfo", "applicationInfo");
        // SAFETY: the guest's structure, read only; XrApplicationInfo is
        // applicationName[128], applicationVersion, engineName[128],
        // engineVersion, apiVersion (the gate checks the enclosing offsets).
        let (app_name, engine, api) = unsafe {
            (
                CStr::from_ptr(app as *const c_char).to_string_lossy().into_owned(),
                CStr::from_ptr((app + 132) as *const c_char).to_string_lossy().into_owned(),
                *((app + 264) as *const u64),
            )
        };
        // SAFETY: as above.
        let (n, arr) =
            unsafe { (*((info as usize + n_off) as *const u32) as usize, *((info as usize + a_off) as *const u64)) };
        // SAFETY: the guest's extension-name array of `n` strings.
        let names = unsafe { strings(arr, n) };
        let kept: Vec<u64> =
            names.iter().filter(|(_, s)| s.as_bytes() != ANDROID_CREATE_INSTANCE).map(|(p, _)| *p).collect();
        let kept = kept.into_boxed_slice();
        let hc = copy as *mut u8;
        // SAFETY: the host copy, at least sizeof(XrInstanceCreateInfo) long.
        unsafe {
            *(hc.add(n_off) as *mut u32) = kept.len() as u32;
            *(hc.add(a_off) as *mut u64) = kept.as_ptr() as u64;
        }
        say(format!(
            "xrCreateInstance: application \"{app_name}\", engine \"{engine}\", API {}.{}.{}, extensions [{}]; \
                     passed on without XR_KHR_android_create_instance{}",
            api >> 48,
            (api >> 32) & 0xffff,
            api & 0xffff_ffff,
            names.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>().join(" "),
            if stripped.is_empty() { "" } else { " and its XrInstanceCreateInfoAndroidKHR link" }
        ));
        // SAFETY: the host loader's xrCreateInstance, a host copy that lives
        // in `keep`/`kept` for the call, and the guest's out-pointer.
        let r = unsafe {
            cordial_guest::invoke("xrCreateInstance", host as *const c_void, &[Ty::Ptr, Ty::Ptr], &[copy, out])
        }?
        .rax as i32;
        // SAFETY: the instance the runtime just wrote.
        let inst = if r == XR_SUCCESS && out != 0 { unsafe { *(out as *const u64) } } else { 0 };
        say(format!("xrCreateInstance -> {} (instance {inst:#x})", result_name(r)));
        if inst != 0 {
            refetch(c.runtime(), inst)?;
        }
        drop(kept);
        drop(keep);
        c.set_x(0, r as i64 as u64);
        Ok(())
    })
}

// ------------------------------------------------------------ swapchains
//
// The engine asks for `VK_FORMAT_R8G8B8A8_UNORM` without enumerating formats.
// OpenXR reads UNORM as linear and sRGB-encodes it, but the engine's bytes are
// already display-referred, giving a washed-out picture (design §9.7). So the
// runtime's swapchain is the sRGB twin with `MUTABLE_FORMAT`, which keeps the
// engine's UNORM views valid. `CORDIAL_XR_SWAPCHAIN_AS_ASKED=1` is the control.

const XR_SWAPCHAIN_USAGE_COLOR_ATTACHMENT_BIT: u64 = 0x1;
const XR_SWAPCHAIN_USAGE_MUTABLE_FORMAT_BIT: u64 = 0x40;

fn vk_format_name(f: i64) -> &'static str {
    match f {
        37 => "R8G8B8A8_UNORM",
        43 => "R8G8B8A8_SRGB",
        44 => "B8G8R8A8_UNORM",
        50 => "B8G8R8A8_SRGB",
        64 => "A2B10G10R10_UNORM_PACK32",
        97 => "R16G16B16A16_SFLOAT",
        91 => "R16G16B16A16_UNORM",
        122 => "B10G11R11_UFLOAT_PACK32",
        124 => "D16_UNORM",
        125 => "X8_D24_UNORM_PACK32",
        126 => "D32_SFLOAT",
        129 => "D24_UNORM_S8_UINT",
        130 => "D32_SFLOAT_S8_UINT",
        100 => "R32_SFLOAT",
        109 => "R32G32B32A32_SFLOAT",
        _ => "?",
    }
}

/// The 8-bit UNORM colour formats with an sRGB twin of the same layout.
fn srgb_twin(f: i64) -> Option<i64> {
    match f {
        37 => Some(43),
        44 => Some(50),
        _ => None,
    }
}

/// The runtime's own `xrEnumerateSwapchainFormats` for `session`, in its
/// order, which the engine never asks for.
fn runtime_formats(session: u64) -> Option<Vec<i64>> {
    let f = host_export("xrEnumerateSwapchainFormats")?;
    let call = |cap: u32, n: *mut u32, out: *mut i64| {
        // SAFETY: the loader's export, (XrSession, uint32_t, uint32_t*, int64_t*).
        unsafe {
            cordial_guest::invoke(
                "xrEnumerateSwapchainFormats",
                f as *const c_void,
                &[Ty::U64, Ty::U32, Ty::Ptr, Ty::Ptr],
                &[session, cap as u64, n as u64, out as u64],
            )
        }
        .ok()
        .map(|o| o.rax as i32)
    };
    let mut n = 0u32;
    if call(0, &mut n, std::ptr::null_mut())? != XR_SUCCESS {
        return None;
    }
    let mut v = vec![0i64; n as usize];
    if call(n, &mut n, v.as_mut_ptr())? != XR_SUCCESS {
        return None;
    }
    v.truncate(n as usize);
    Some(v)
}

// Offsets into XrHapticActionInfo and XrHapticVibration, 32 bytes each on both
// architectures (`tests::haptic_structs_are_the_sizes_these_offsets_assume`).
const HAPTIC_ACTION: usize = 16;
const HAPTIC_SUBACTION: usize = 24;
const HAPTIC_DURATION: usize = 16;
const HAPTIC_FREQUENCY: usize = 24;
const HAPTIC_AMPLITUDE: usize = 28;
const XR_TYPE_HAPTIC_VIBRATION: u32 = 13;

type LastBuzz = HashMap<(u64, u64), (i64, u32, u32, Instant)>;

/// The last vibration forwarded per (action, subaction path): its duration,
/// frequency and amplitude, and when.
static HAPTICS: std::sync::LazyLock<Mutex<LastBuzz>> = std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));
static HAPTIC_CALLS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static HAPTIC_DROPPED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// `xrApplyHapticFeedback`, answering a repeat of the vibration still playing.
///
/// A hover tick buzzed constantly through WiVRn; that this is one vibration
/// re-applied every frame is INFERRED (design §9.12). An identical call for the
/// same action and path within half its duration is answered with success, then
/// forwarded, so a sustained vibration stays continuous. A non-positive duration
/// counts as 100 ms. `CORDIAL_XR_HAPTIC_COALESCE=0` is the control;
/// `CORDIAL_XR_HAPTIC_HOLD_MS` widens the window, since the engine's 1000 ns UI
/// tick never matches.
fn apply_haptic(host: usize) -> Handler {
    let coalesce = std::env::var_os("CORDIAL_XR_HAPTIC_COALESCE").is_none_or(|v| v != "0");
    let hold = std::env::var("CORDIAL_XR_HAPTIC_HOLD_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .map_or(std::time::Duration::ZERO, std::time::Duration::from_millis);
    if !hold.is_zero() {
        say(format!("CORDIAL_XR_HAPTIC_HOLD_MS: identical haptic repeats within {hold:?} are answered here"));
    }
    Box::new(move |c| {
        let (session, info, feedback) = (c.x(0), c.x(1), c.x(2));
        let n = HAPTIC_CALLS.fetch_add(1, Ordering::Relaxed) + 1;
        let mut skip = false;
        let mut seen = None;
        if info != 0 && feedback != 0 {
            // SAFETY: the guest's XrHapticActionInfo and XrHapticBaseHeader.
            let (action, path, ty) = unsafe {
                (
                    *((info as usize + HAPTIC_ACTION) as *const u64),
                    *((info as usize + HAPTIC_SUBACTION) as *const u64),
                    *(feedback as *const u32),
                )
            };
            if ty == XR_TYPE_HAPTIC_VIBRATION {
                // SAFETY: an XrHapticVibration, by its type.
                let (duration, frequency, amplitude) = unsafe {
                    (
                        *((feedback as usize + HAPTIC_DURATION) as *const i64),
                        *((feedback as usize + HAPTIC_FREQUENCY) as *const u32),
                        *((feedback as usize + HAPTIC_AMPLITUDE) as *const u32),
                    )
                };
                if n <= 20 {
                    say(format!(
                        "xrApplyHapticFeedback #{n}: action {action:#x} path {path:#x}, duration {duration} ns, \
                         frequency {} Hz, amplitude {}",
                        f32::from_bits(frequency),
                        f32::from_bits(amplitude)
                    ));
                }
                let now = Instant::now();
                let mut g = HAPTICS.lock().unwrap_or_else(|e| e.into_inner());
                if coalesce && let Some(&(d, f, a, at)) = g.get(&(action, path)) {
                    let lasts = std::time::Duration::from_nanos(if d > 0 { d as u64 } else { 100_000_000 });
                    skip = d == duration
                        && f == frequency
                        && a == amplitude
                        && now.duration_since(at) < (lasts / 2).max(hold);
                }
                if !skip {
                    g.insert((action, path), (duration, frequency, amplitude, now));
                }
                seen = Some((action, path, duration, f32::from_bits(frequency), f32::from_bits(amplitude)));
            }
        }
        if let Some((action, path, d, f, a)) = seen.filter(|_| input::enabled()) {
            input::haptic(Some((d, f, a)), action, path, !skip);
        }
        if n.is_power_of_two() && n >= 64 {
            say(format!(
                "xrApplyHapticFeedback: {n} calls, {} answered here as repeats of a vibration still playing",
                HAPTIC_DROPPED.load(Ordering::Relaxed)
            ));
        }
        if skip {
            HAPTIC_DROPPED.fetch_add(1, Ordering::Relaxed);
            c.set_x(0, XR_SUCCESS as i64 as u64);
            return Ok(());
        }
        // SAFETY: the host function, called with the guest's own arguments.
        let r = unsafe {
            cordial_guest::invoke(
                "xrApplyHapticFeedback",
                host as *const c_void,
                &[Ty::U64, Ty::Ptr, Ty::Ptr],
                &[session, info, feedback],
            )
        }?
        .rax as i32;
        c.set_x(0, r as i64 as u64);
        Ok(())
    })
}

/// `xrStopHapticFeedback(session, const XrHapticActionInfo*)`: always
/// forwarded, and forgets the vibration so the next one is never taken for a
/// repeat.
fn stop_haptic(host: usize) -> Handler {
    Box::new(move |c| {
        let (session, info) = (c.x(0), c.x(1));
        if info != 0 {
            // SAFETY: the guest's XrHapticActionInfo.
            let key = unsafe {
                (*((info as usize + HAPTIC_ACTION) as *const u64), *((info as usize + HAPTIC_SUBACTION) as *const u64))
            };
            HAPTICS.lock().unwrap_or_else(|e| e.into_inner()).remove(&key);
            if input::enabled() {
                input::haptic(None, key.0, key.1, true);
            }
        }
        // SAFETY: the host function, called with the guest's own arguments.
        let r = unsafe {
            cordial_guest::invoke("xrStopHapticFeedback", host as *const c_void, &[Ty::U64, Ty::Ptr], &[session, info])
        }?
        .rax as i32;
        c.set_x(0, r as i64 as u64);
        Ok(())
    })
}

/// `xrCreateSwapchain(session, const XrSwapchainCreateInfo*, XrSwapchain*)`.
fn create_swapchain(host: usize) -> Handler {
    let as_asked = std::env::var_os("CORDIAL_XR_SWAPCHAIN_AS_ASKED").is_some();
    Box::new(move |c| {
        let (session, info, out) = (c.x(0), c.x(1), c.x(2));
        let formats = runtime_formats(session);
        if let Some(fs) = &formats {
            let named: Vec<String> = fs.iter().map(|&f| format!("{f} {}", vk_format_name(f))).collect();
            say_once(format!(
                "xrEnumerateSwapchainFormats, asked by the bridge (the engine never asks): {} formats, \
                              in the runtime's order: [{}]",
                fs.len(),
                named.join(", ")
            ));
        }
        let fo = off("XrSwapchainCreateInfo", "format");
        let uo = off("XrSwapchainCreateInfo", "usageFlags");
        // SAFETY: the guest's XrSwapchainCreateInfo.
        let (asked, usage) = unsafe { (*((info as usize + fo) as *const i64), *((info as usize + uo) as *const u64)) };
        let twin = srgb_twin(asked).filter(|t| formats.as_ref().is_some_and(|fs| fs.contains(t)));
        let left_as_asked = as_asked && twin.is_some();
        let twin = twin.filter(|_| !as_asked);
        // The window mirror blits from the left eye, which needs TRANSFER_SRC.
        // Added to the host copy only, never the guest's struct.
        let transfer_src = crate::android::xr_mirror::XR_USAGE_TRANSFER_SRC;
        let widen = crate::android::xr_mirror::enabled() && usage & XR_SWAPCHAIN_USAGE_COLOR_ATTACHMENT_BIT != 0;
        let mut new_usage = usage;
        if twin.is_some() {
            new_usage |= XR_SWAPCHAIN_USAGE_MUTABLE_FORMAT_BIT;
        }
        if widen {
            new_usage |= transfer_src;
        }
        let mut copy: Vec<u8>;
        let mut pass = info;
        let made = twin.unwrap_or(asked);
        if made != asked || new_usage != usage {
            let size = type_size(XR_TYPE_SWAPCHAIN_CREATE_INFO).map_or(64, |t| t.1);
            // SAFETY: `size` bytes of the guest's create info; the copy keeps
            // its `next` pointer, which is the guest's own chain.
            copy = unsafe { std::slice::from_raw_parts(info as *const u8, size) }.to_vec();
            copy[fo..fo + 8].copy_from_slice(&made.to_ne_bytes());
            copy[uo..uo + 8].copy_from_slice(&new_usage.to_ne_bytes());
            pass = copy.as_ptr() as u64;
            if new_usage & transfer_src != usage & transfer_src {
                say_once(format!(
                    "xrCreateSwapchain: usage {usage:#x} -> {new_usage:#x} in a host copy, so the \
                                  window mirror may read it"
                ));
            }
        }
        // SAFETY: the host function, the guest's session and out-pointer, and
        // the guest's create info or a copy that outlives the call.
        let r = unsafe {
            cordial_guest::invoke(
                "xrCreateSwapchain",
                host as *const c_void,
                &[Ty::U64, Ty::Ptr, Ty::Ptr],
                &[session, pass, out],
            )
        }?
        .rax as i32;
        if made != asked {
            say(format!(
                "xrCreateSwapchain: the engine asked for VkFormat {asked} ({}); made as {made} ({}) with \
                         MUTABLE_FORMAT, since its bytes are sRGB-encoded -> {}",
                vk_format_name(asked),
                vk_format_name(made),
                result_name(r)
            ));
        } else if left_as_asked {
            say_once(format!(
                "xrCreateSwapchain: CORDIAL_XR_SWAPCHAIN_AS_ASKED is set; VkFormat {asked} ({}) passed through",
                vk_format_name(asked)
            ));
        }
        say_once(format!("xrCreateSwapchain -> {}", result_name(r)));
        if r == XR_SUCCESS {
            // SAFETY: the guest's create info and the handle the runtime wrote.
            // SAFETY: the handle the runtime just wrote.
            let handle = unsafe { *(out as *const u64) };
            // SAFETY: the guest's create info.
            unsafe { note_swapchain(info, handle, made) };
            if let Some(s) = XR.lock().unwrap().swapchains.get_mut(&handle) {
                s.transfer_src = new_usage & transfer_src != 0;
            }
        }
        c.set_x(0, r as i64 as u64);
        Ok(())
    })
}

/// Whether `image` is one of the runtime's swapchain images, and the
/// format the runtime made it with.
pub(crate) fn swapchain_image_format(image: u64) -> Option<i64> {
    XR.lock().unwrap().swapchains.values().find(|s| s.images.contains(&image)).map(|s| s.made)
}

/// `xrCreateDebugUtilsMessengerEXT(instance, const XrDebugUtilsMessengerCreateInfoEXT*, XrDebugUtilsMessengerEXT*)`.
fn create_messenger(host: usize) -> Handler {
    Box::new(move |c| {
        let mut keep = Vec::new();
        // SAFETY: the guest's create info.
        let (copy, _) = unsafe { copy_chain(c.runtime(), "xrCreateDebugUtilsMessengerEXT", c.x(1), &[], &mut keep) }?;
        // SAFETY: the host function, the guest's handle and out-pointer, and a host copy.
        let r = unsafe {
            cordial_guest::invoke(
                "xrCreateDebugUtilsMessengerEXT",
                host as *const c_void,
                &[Ty::U64, Ty::Ptr, Ty::Ptr],
                &[c.x(0), copy, c.x(2)],
            )
        }?
        .rax as i32;
        say(format!("xrCreateDebugUtilsMessengerEXT -> {}, callback behind a host-to-guest entry", result_name(r)));
        c.set_x(0, r as i64 as u64);
        Ok(())
    })
}

/// `xrCreateVulkanInstanceKHR`/`DeviceKHR`: the guest's getter becomes Cordial's
/// native one and the nested chain and allocator are translated as `guest_vk`
/// does.
fn create_vulkan(cmd: &'static str, host: usize, sname: &'static str) -> Handler {
    Box::new(move |c| {
        let rt = c.runtime();
        let info = c.x(1);
        if info == 0 {
            c.set_x(0, XR_ERROR_VALIDATION_FAILURE as i64 as u64);
            return Ok(());
        }
        let mut keep = Vec::new();
        // SAFETY: the guest's create info.
        let (copy, _) = unsafe { copy_chain(rt, cmd, info, &[], &mut keep) }?;
        let hc = copy as *mut u8;
        let pfn_off = off(sname, "pfnGetInstanceProcAddr");
        // SAFETY: the host copy.
        let guest_gipa = unsafe { *(hc.add(pfn_off) as *const u64) };
        let host_gipa = crate::guest_vk::host_gipa_for(rt, guest_gipa).ok_or_else(|| {
            unsupported(
                cmd,
                format!(
                    "pfnGetInstanceProcAddr {guest_gipa:#x} is not the guest's own vkGetInstanceProcAddr stub, and an \
             arm64 function cannot be handed to the runtime"
                ),
            )
        })?;
        let ci_off = off(sname, "vulkanCreateInfo");
        let al_off = off(sname, "vulkanAllocator");
        let mut vk_keep = Vec::new();
        // SAFETY: the host copy's fields, which still hold the guest's pointers.
        let (ci, al) = unsafe { (*(hc.add(ci_off) as *const u64), *(hc.add(al_off) as *const u64)) };
        // SAFETY: the guest's VkInstanceCreateInfo or VkDeviceCreateInfo.
        let host_ci = unsafe { crate::guest_vk::translate_chain(rt, cmd, ci, &mut vk_keep) }?;
        let host_al = crate::guest_vk::allocator(rt, al)?;
        // SAFETY: the host copy.
        unsafe {
            *(hc.add(pfn_off) as *mut u64) = host_gipa as u64;
            *(hc.add(ci_off) as *mut u64) = host_ci;
            *(hc.add(al_off) as *mut u64) = host_al;
        }
        // VkInstanceCreateInfo and VkDeviceCreateInfo both have
        // enabledExtensionCount at 48 and ppEnabledExtensionNames at 56.
        let exts = if ci == 0 {
            Vec::new()
        } else {
            // SAFETY: the guest's Vulkan create info, read only.
            unsafe { strings(*((ci + 56) as *const u64), *((ci + 48) as *const u32) as usize) }
        };
        let phys = if sname == "XrVulkanDeviceCreateInfoKHR" {
            // SAFETY: vulkanPhysicalDevice, a handle.
            unsafe { *(hc.add(off(sname, "vulkanPhysicalDevice")) as *const u64) }
        } else {
            0
        };
        // SAFETY: the host function, the guest's handle and out-pointers, and
        // host copies alive for the call.
        let r = unsafe {
            cordial_guest::invoke(
                cmd,
                host as *const c_void,
                &[Ty::U64, Ty::Ptr, Ty::Ptr, Ty::Ptr],
                &[c.x(0), copy, c.x(2), c.x(3)],
            )
        }?
        .rax as i32;
        // SAFETY: the guest's out-pointers, written by the runtime.
        let (handle, vkr) = unsafe {
            (
                if c.x(2) != 0 { *(c.x(2) as *const u64) } else { 0 },
                if c.x(3) != 0 { *(c.x(3) as *const i32) } else { 0 },
            )
        };
        let mut line = format!(
            "{cmd}: the engine's {} Vulkan extensions [{}], pfnGetInstanceProcAddr {guest_gipa:#x} \
                                (the guest stub) -> Cordial's native one -> {} (VkResult {vkr}, handle {handle:#x})",
            exts.len(),
            exts.iter().map(|(_, s)| s.as_str()).collect::<Vec<_>>().join(" "),
            result_name(r)
        );
        if sname == "XrVulkanDeviceCreateInfoKHR" && r == XR_SUCCESS {
            let (seen_phys, seen_dev) = crate::android::vulkan::created_device();
            line += &format!(
                "; physical device {phys:#x}; Cordial's vkCreateDevice saw physical {seen_phys:#x}, \
                              device {seen_dev:#x}: {}",
                if seen_dev == handle && seen_phys == phys { "the same host handles" } else { "DIFFERENT" }
            );
        }
        say(line);
        drop(keep);
        drop(vk_keep);
        c.set_x(0, r as i64 as u64);
        Ok(())
    })
}

// ----------------------------------------------------- frames and capture

struct Swapchain {
    /// What the engine asked for.
    format: i64,
    /// What the runtime was asked for (`create_swapchain`).
    made: i64,
    width: u32,
    height: u32,
    array: u32,
    samples: u32,
    images: Vec<u64>,
    acquired: VecDeque<u32>,
    /// Whether the images may be read by a transfer, which the mirror's
    /// blit needs (`widen_swapchain_usage`).
    transfer_src: bool,
}

/// x, y, width, height.
type Rect = (i32, i32, u32, u32);
/// One eye of a projection layer: swapchain, array index, rect, field of view.
type Eye = (u64, u32, Rect, [f32; 4]);

#[derive(Default)]
struct XrState {
    /// instance, physical device, device, queue family, queue index.
    binding: Option<(u64, u64, u64, u32, u32)>,
    swapchains: HashMap<u64, Swapchain>,
    /// The left eye of the last projection layer submitted while a capture
    /// was pending: swapchain, array index, rect.
    target: Option<(u64, u32, Rect)>,
    /// Both eyes of the last projection layer submitted, for the window
    /// mirror (`xr_mirror`): swapchain, array index, rect and field of view
    /// (angleLeft, angleRight, angleUp, angleDown), left first.
    mirror: Option<[Option<Eye>; 2]>,
}

static XR: std::sync::LazyLock<Mutex<XrState>> = std::sync::LazyLock::new(|| Mutex::new(XrState::default()));

pub static END_FRAMES: AtomicU64 = AtomicU64::new(0);
static LAST_PERIOD: AtomicU64 = AtomicU64::new(0);
static SESSION_STATE: AtomicI32 = AtomicI32::new(-1);

fn state_name(s: i32) -> &'static str {
    match s {
        0 => "UNKNOWN",
        1 => "IDLE",
        2 => "READY",
        3 => "SYNCHRONIZED",
        4 => "VISIBLE",
        5 => "FOCUSED",
        6 => "STOPPING",
        7 => "LOSS_PENDING",
        8 => "EXITING",
        -1 => "none",
        _ => "?",
    }
}

/// For `cordial_info`: XR frames are `xrEndFrame` calls, not presents.
pub fn info() -> Option<String> {
    let n = END_FRAMES.load(Ordering::Relaxed);
    let s = SESSION_STATE.load(Ordering::Relaxed);
    if n == 0 && s < 0 {
        return None;
    }
    Some(format!(
        "xr_frames={n} (xrEndFrame calls; an XR engine never presents) xr_session={} \
                  xr_predicted_period_ns={} {}",
        state_name(s),
        LAST_PERIOD.load(Ordering::Relaxed),
        crate::android::xr_mirror::info()
    ))
}

/// # Safety
///
/// `info` is the guest's XrSessionCreateInfo; `out` its XrSession*.
unsafe fn note_session(info: u64, out: u64, r: i32) {
    // SAFETY: as the caller promises; next is at 8.
    let mut p = if info == 0 { 0 } else { unsafe { *((info + 8) as *const u64) } };
    while p != 0 {
        // SAFETY: a link of the guest's chain.
        if unsafe { *(p as *const u32) } == XR_TYPE_GRAPHICS_BINDING_VULKAN_KHR {
            let g = |m: &str| p as usize + off("XrGraphicsBindingVulkanKHR", m);
            // SAFETY: an XrGraphicsBindingVulkanKHR.
            let b = unsafe {
                (
                    *(g("instance") as *const u64),
                    *(g("physicalDevice") as *const u64),
                    *(g("device") as *const u64),
                    *(g("queueFamilyIndex") as *const u32),
                    *(g("queueIndex") as *const u32),
                )
            };
            // SAFETY: the handle the runtime just wrote.
            let session = if r == XR_SUCCESS && out != 0 { unsafe { *(out as *const u64) } } else { 0 };
            say(format!(
                "xrCreateSession -> {} (session {session:#x}), Vulkan binding: instance {:#x}, physical \
                         device {:#x}, device {:#x}, queue family {} index {}",
                result_name(r),
                b.0,
                b.1,
                b.2,
                b.3,
                b.4
            ));
            if r == XR_SUCCESS {
                XR.lock().unwrap().binding = Some(b);
                crate::android::xr_mirror::SESSION.store(true, Ordering::Relaxed);
            }
            return;
        }
        // SAFETY: a link of the guest's chain.
        p = unsafe { *((p + 8) as *const u64) };
    }
    say(format!("xrCreateSession -> {} with no Vulkan graphics binding", result_name(r)));
}

/// # Safety
///
/// `info` is the guest's XrSwapchainCreateInfo.
unsafe fn note_swapchain(info: u64, handle: u64, made: i64) {
    let g = |m: &str| info as usize + off("XrSwapchainCreateInfo", m);
    // SAFETY: as the caller promises.
    let s = unsafe {
        Swapchain {
            format: *(g("format") as *const i64),
            made,
            width: *(g("width") as *const u32),
            height: *(g("height") as *const u32),
            array: *(g("arraySize") as *const u32),
            samples: *(g("sampleCount") as *const u32),
            images: Vec::new(),
            acquired: VecDeque::new(),
            transfer_src: false,
        }
    };
    // SAFETY: as the caller promises.
    let usage = unsafe { *(g("usageFlags") as *const u64) };
    let mut s = s;
    s.transfer_src = usage & crate::android::xr_mirror::XR_USAGE_TRANSFER_SRC != 0;
    say(format!(
        "xrCreateSwapchain {handle:#x}: {}x{}, {} layers, VkFormat {}, {} samples, usage {usage:#x}",
        s.width, s.height, s.array, s.format, s.samples
    ));
    XR.lock().unwrap().swapchains.insert(handle, s);
}

/// # Safety
///
/// `arr` holds `n` XrSwapchainImageVulkanKHR the runtime filled.
unsafe fn note_images(swapchain: u64, n: u32, arr: u64) {
    let stride = type_size(1_000_025_001).map_or(24, |t| t.1);
    let at = off("XrSwapchainImageVulkanKHR", "image");
    // SAFETY: as the caller promises.
    let images: Vec<u64> =
        (0..n as usize).map(|i| unsafe { *((arr as usize + i * stride + at) as *const u64) }).collect();
    if let Some(s) = XR.lock().unwrap().swapchains.get_mut(&swapchain) {
        say_once(format!(
            "xrEnumerateSwapchainImages {swapchain:#x}: {n} VkImages, first {:#x}",
            images.first().copied().unwrap_or(0)
        ));
        s.images = images;
    }
}

/// The frame log, `CORDIAL_XR_FRAME_LOG=<path>`: one line per `xrEndFrame`,
/// monotonic nanoseconds and the last `predictedDisplayPeriod`.
fn frame_log(now_ns: u64) {
    use std::io::Write;
    static LOG: OnceLock<Option<Mutex<std::io::BufWriter<std::fs::File>>>> = OnceLock::new();
    let log = LOG.get_or_init(|| {
        let p = std::env::var_os("CORDIAL_XR_FRAME_LOG")?;
        std::fs::File::create(&p).ok().map(|f| Mutex::new(std::io::BufWriter::new(f)))
    });
    if let Some(l) = log {
        let mut w = l.lock().unwrap();
        let _ = writeln!(w, "{now_ns} {}", LAST_PERIOD.load(Ordering::Relaxed));
        if END_FRAMES.load(Ordering::Relaxed).is_multiple_of(32) {
            let _ = w.flush();
        }
    }
}

fn monotonic_ns() -> u64 {
    static T0: OnceLock<Instant> = OnceLock::new();
    T0.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// # Safety
///
/// `arr` holds `n` XrViewConfigurationView the runtime filled.
unsafe fn view_config_text(n: u32, arr: u64) -> String {
    // recommendedImageRectWidth and recommendedImageRectHeight at 16 and 24 of
    // 40 bytes, held to the headers by `tests::layout_gate`.
    let one = |i: usize| {
        let at = arr as usize + i * 40;
        // SAFETY: as the caller promises.
        unsafe { format!("{}x{}", *((at + 16) as *const u32), *((at + 24) as *const u32)) }
    };
    (0..n as usize).map(one).collect::<Vec<_>>().join(", ")
}

/// Before `xrEndFrame`: count, time and note the left eye. The eye is read at the
/// *next* release of that swapchain, since the engine releases images before it
/// ends the frame.
///
/// # Safety
///
/// `info` is the guest's XrFrameEndInfo.
unsafe fn end_frame(info: u64) {
    let n = END_FRAMES.fetch_add(1, Ordering::Relaxed) + 1;
    frame_log(monotonic_ns());
    // An XR engine never presents, so without this the health line of a VR run
    // said "nothing was drawn" and held no frame times.
    crate::android::frame_pacing::record_present();
    if info == 0 {
        return;
    }
    let pending = crate::android::capture::pending();
    let mirror = crate::android::xr_mirror::enabled();
    let say_it = n.is_power_of_two();
    if n > 1 && !pending && !mirror && !say_it {
        return;
    }
    let mut left = None;
    let mut eyes: [Option<Eye>; 2] = [None, None];
    let f = |m: &str| info as usize + off("XrFrameEndInfo", m);
    // SAFETY: as the caller promises, and the layer array it points at.
    let (count, layers) = unsafe { (*(f("layerCount") as *const u32), *(f("layers") as *const u64)) };
    // SAFETY: as above.
    let time = unsafe { *(f("displayTime") as *const i64) };
    let mut desc = Vec::new();
    for i in 0..count as usize {
        // SAFETY: `count` layer pointers.
        let l = unsafe { *((layers as usize + i * 8) as *const u64) };
        if l == 0 {
            continue;
        }
        // SAFETY: a non-null layer pointer from the guest's array.
        let ty = unsafe { *(l as *const u32) };
        if ty != XR_TYPE_COMPOSITION_LAYER_PROJECTION {
            desc.push(format!("type {ty}"));
            continue;
        }
        let pl = |m: &str| l as usize + off("XrCompositionLayerProjection", m);
        // SAFETY: the projection layer the guest submitted.
        let (vc, views) = unsafe { (*(pl("viewCount") as *const u32), *(pl("views") as *const u64)) };
        let stride = type_size(48).map_or(96, |t| t.1);
        let mut vs = Vec::new();
        let mut submitted = Vec::new();
        // The loop runs over the layer's views, and `eyes` holds only the first two.
        #[allow(clippy::needless_range_loop)]
        for v in 0..vc as usize {
            let sub = views as usize + v * stride + off("XrCompositionLayerProjectionView", "subImage");
            // SAFETY: a projection view's XrSwapchainSubImage.
            let (sc, rect, idx) = unsafe {
                let r = sub + off("XrSwapchainSubImage", "imageRect");
                (
                    *(sub as *const u64),
                    (*(r as *const i32), *((r + 4) as *const i32), *((r + 8) as *const u32), *((r + 12) as *const u32)),
                    *((sub + off("XrSwapchainSubImage", "imageArrayIndex")) as *const u32),
                )
            };
            if v == 0 {
                left = Some((sc, idx, rect));
            }
            let at = |m: &str| views as usize + v * stride + off("XrCompositionLayerProjectionView", m);
            // SAFETY: the view's XrPosef and the XrFovf after it.
            let view = unsafe { std::ptr::read_unaligned(at("pose") as *const views::View) };
            if v < 2 {
                eyes[v] = Some((sc, idx, rect, view.fov));
            }
            if say_it {
                vs.push(format!("swapchain {sc:#x} layer {idx} rect {},{} {}x{}", rect.0, rect.1, rect.2, rect.3));
                submitted.push(view);
            }
        }
        if say_it {
            // SAFETY: the layer's XrSpace.
            let space = unsafe { *(pl("space") as *const u64) };
            let eyes = <&[views::View; 2]>::try_from(submitted.as_slice()).map_or(String::new(), |e| {
                format!(" in space {space:#x}: {}; {}", views::pair_text(e), views::compared(time, space, e))
            });
            desc.push(format!("projection, {vc} views: {}{eyes}", vs.join("; ")));
        }
    }
    if left.is_some() && (pending || mirror) {
        let mut st = XR.lock().unwrap();
        if pending {
            st.target = left;
        }
        if mirror {
            st.mirror = Some(eyes);
        }
    }
    if say_it {
        let tid = crate::ffi_util::gettid();
        say(format!(
            "xrEndFrame #{n} on thread {tid}, display period {:.2} ms: {count} layers [{}]",
            LAST_PERIOD.load(Ordering::Relaxed) as f64 / 1e6,
            desc.join(" | ")
        ));
    }
}

/// Before `xrReleaseSwapchainImage`: the image is complete and in
/// `COLOR_ATTACHMENT_OPTIMAL`, XR's equivalent of a present. Capture or mirror the
/// left eye here (`xr_mirror` says why its queue is safe to submit on).
fn release(swapchain: u64) {
    let mut st = XR.lock().unwrap();
    let binding = st.binding;
    let target = st.target;
    let mirror = st.mirror;
    let Some(s) = st.swapchains.get_mut(&swapchain) else { return };
    let Some(index) = s.acquired.pop_front() else { return };
    let (image, samples, format, transfer_src) =
        (s.images.get(index as usize).copied(), s.samples, s.format, s.transfer_src);

    if crate::android::capture::pending()
        && let Some((_, layer, rect)) = target.filter(|t| t.0 == swapchain)
    {
        let Some((inst, phys, dev, family, qindex)) = binding else {
            crate::android::capture::abandon("no Vulkan session binding was recorded");
            return;
        };
        let Some(image) = image else {
            crate::android::capture::abandon("the released image index is outside the enumerated images");
            return;
        };
        if samples > 1 {
            crate::android::capture::abandon("the left-eye swapchain is multisampled");
            return;
        }
        let t = crate::android::capture::Target {
            device: dev,
            queue: 0,
            queue_family: family,
            image,
            layout: crate::android::capture::LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
            src_access: crate::android::capture::ACCESS_COLOR_ATTACHMENT_WRITE,
            layer,
            rect,
            format: format as u32,
        };
        st.target = None;
        crate::android::vulkan::capture_image(inst, phys, qindex, t);
    }

    let Some([Some((_, layer, rect, fov)), _]) = mirror.filter(|m| m[0].is_some_and(|l| l.0 == swapchain)) else {
        return;
    };
    let (Some((_, phys, _, family, qindex)), Some(image)) = (binding, image) else { return };
    if samples > 1 || !transfer_src {
        say_once(format!(
            "the window mirror skips swapchain {swapchain:#x}: {}",
            if samples > 1 { "multisampled" } else { "its usage has no TRANSFER_SRC" }
        ));
        return;
    }
    // Held across the mirror, so an `xrDestroySwapchain` on another thread
    // cannot free the image mid-blit.
    crate::android::xr_mirror::frame(&crate::android::xr_mirror::Eye {
        physical_device: phys,
        queue_family: family,
        queue_index: qindex,
        image,
        format: format as u32,
        layer,
        rect,
        fov,
    });
    drop(st);
}

/// # Safety
///
/// `ev` is the XrEventDataBuffer the runtime just filled.
unsafe fn note_event(ev: u64) {
    // SAFETY: as the caller promises.
    let ty = unsafe { *(ev as *const u32) };
    if ty == XR_TYPE_EVENT_DATA_SESSION_STATE_CHANGED {
        // SAFETY: the event the runtime just wrote, of the type checked above.
        let s = unsafe { *((ev as usize + off("XrEventDataSessionStateChanged", "state")) as *const i32) };
        SESSION_STATE.store(s, Ordering::Relaxed);
        say(format!(
            "session state -> XR_SESSION_STATE_{} (after {} XR frames)",
            state_name(s),
            END_FRAMES.load(Ordering::Relaxed)
        ));
    } else {
        say_once(format!("xrPollEvent: event type {ty}"));
    }
}

// ------------------------------------------------------------------ saying

fn say(s: String) {
    eprintln!("[guest] openxr: {s}");
}

fn say_once(s: String) {
    static SAID: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());
    if SAID.lock().unwrap().insert(s.clone()) {
        say(s);
    }
}

fn result_name(r: i32) -> String {
    match table::RESULTS.binary_search_by_key(&r, |e| e.0) {
        Ok(i) => table::RESULTS[i].1.to_owned(),
        Err(_) => format!("XrResult {r}"),
    }
}

#[cfg(test)]
mod tests;
