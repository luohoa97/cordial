//! An on-screen keyboard for text boxes in VR (issue 498, ADR-092), drawn by
//! Cordial as a quad layer and typed on with the controllers' triggers.
//!
//! It lives entirely at the import boundary (ADR-001). Cordial's own action set
//! is added to host **copies** of the engine's `xrSuggestInteractionProfileBindings`,
//! `xrAttachSessionActionSets` and, while the keyboard is up, `xrSyncActions`;
//! the quad to a copy of `xrEndFrame`'s layer list. The one thing written back
//! is the state `xrGetActionState*` returns: a trigger pull that belongs to the
//! keyboard reads as released. With no box focused every call passes as the
//! engine made it, bar the two bindings calls.
//!
//! A runtime that refuses a copy gets the engine's own call instead
//! (`refused`). `CORDIAL_NO_XR_KEYBOARD=1` turns all of it off.

use std::collections::HashMap;
use std::ffi::{c_char, CStr};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use super::keys::{self, Field, Panel, Picture, Pose, Trigger};
use super::{host_export, off, say, say_once, Before, Observe, Observer, XR, XR_SUCCESS};
use crate::android::capture::{Readback, Target};
use crate::android::input::SoftKey;

const XR_TIMEOUT_EXPIRED: i32 = 1;

const TYPE_SWAPCHAIN_CREATE_INFO: u32 = 9;
const TYPE_ACTION_STATE_FLOAT: u32 = 24;
const TYPE_ACTION_SET_CREATE_INFO: u32 = 28;
const TYPE_ACTION_CREATE_INFO: u32 = 29;
const TYPE_COMPOSITION_LAYER_QUAD: u32 = 36;
const TYPE_REFERENCE_SPACE_CREATE_INFO: u32 = 37;
const TYPE_ACTION_SPACE_CREATE_INFO: u32 = 38;
const TYPE_SPACE_LOCATION: u32 = 42;
const TYPE_SWAPCHAIN_IMAGE_ACQUIRE_INFO: u32 = 55;
const TYPE_SWAPCHAIN_IMAGE_WAIT_INFO: u32 = 56;
const TYPE_SWAPCHAIN_IMAGE_RELEASE_INFO: u32 = 57;
const TYPE_ACTION_STATE_GET_INFO: u32 = 58;
const TYPE_SWAPCHAIN_IMAGE_VULKAN: u32 = 1_000_025_001;

const ACTION_FLOAT: i32 = 2;
const ACTION_POSE: i32 = 4;
const SPACE_VIEW: i32 = 1;
const SPACE_LOCAL: i32 = 2;
const USAGE_COLOR_ATTACHMENT: u64 = 0x1;
const USAGE_TRANSFER_DST: u64 = 0x10;
/// Position and orientation both valid.
const LOCATION_VALID: u64 = 0x1 | 0x2;
const IDENTITY: Pose = [0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0];

/// VkFormats in order of preference: the picture is sRGB-encoded bytes in B G R A
/// order, and the flag says whether red and blue must be swapped.
const FORMATS: [(i64, bool); 4] = [(50, false), (43, true), (44, false), (37, true)];

// The structures Cordial makes itself, held to the headers by
// `tests::the_structures_are_the_headers_sizes`.

#[repr(C)]
struct ActionSetCreateInfo {
    ty: u32,
    next: u64,
    name: [u8; 64],
    localized: [u8; 128],
    priority: u32,
}

#[repr(C)]
struct ActionCreateInfo {
    ty: u32,
    next: u64,
    name: [u8; 64],
    action_type: i32,
    subaction_count: u32,
    subactions: *const u64,
    localized: [u8; 128],
}

#[repr(C)]
struct ActionSpaceCreateInfo {
    ty: u32,
    next: u64,
    action: u64,
    subaction: u64,
    pose: Pose,
}

#[repr(C)]
struct ReferenceSpaceCreateInfo {
    ty: u32,
    next: u64,
    space_type: i32,
    pose: Pose,
}

#[repr(C)]
struct ActionStateGetInfo {
    ty: u32,
    next: u64,
    action: u64,
    subaction: u64,
}

#[repr(C)]
struct ActionStateFloat {
    ty: u32,
    next: u64,
    current: f32,
    changed: u32,
    changed_at: i64,
    active: u32,
}

#[repr(C)]
struct SpaceLocation {
    ty: u32,
    next: u64,
    flags: u64,
    pose: Pose,
}

#[repr(C)]
struct SwapchainCreateInfo {
    ty: u32,
    next: u64,
    create_flags: u64,
    usage: u64,
    format: i64,
    samples: u32,
    width: u32,
    height: u32,
    faces: u32,
    array: u32,
    mips: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct SwapchainImage {
    ty: u32,
    next: u64,
    image: u64,
}

/// XrSwapchainImage{Acquire,Release}Info.
#[repr(C)]
struct Bare {
    ty: u32,
    next: u64,
}

#[repr(C)]
struct WaitInfo {
    ty: u32,
    next: u64,
    timeout: i64,
}

/// XrSwapchainSubImage, apart so that it is padded out to eight bytes as the
/// header's is.
#[repr(C)]
struct SubImage {
    swapchain: u64,
    rect: [i32; 4],
    array_index: u32,
}

#[repr(C)]
struct Quad {
    ty: u32,
    next: u64,
    flags: u64,
    space: u64,
    eyes: u32,
    image: SubImage,
    pose: Pose,
    size: [f32; 2],
}

macro_rules! host_api {
    ($($field:ident = $name:literal ($($arg:ty),+);)+) => {
        /// The host loader's commands the keyboard calls for itself.
        #[derive(Clone, Copy)]
        struct Host { $($field: unsafe extern "C" fn($($arg),+) -> i32,)+ }

        impl Host {
            fn load() -> Option<Host> {
                Some(Host {
                    // SAFETY: the loader's export of this core command, whose
                    // signature is the one declared here.
                    $($field: unsafe {
                        std::mem::transmute::<usize, unsafe extern "C" fn($($arg),+) -> i32>(host_export($name)?)
                    },)+
                })
            }
        }
    };
}

host_api! {
    string_to_path = "xrStringToPath"(u64, *const c_char, *mut u64);
    path_to_string = "xrPathToString"(u64, u64, u32, *mut u32, *mut c_char);
    create_action_set = "xrCreateActionSet"(u64, *const ActionSetCreateInfo, *mut u64);
    create_action = "xrCreateAction"(u64, *const ActionCreateInfo, *mut u64);
    create_action_space = "xrCreateActionSpace"(u64, *const ActionSpaceCreateInfo, *mut u64);
    create_reference_space = "xrCreateReferenceSpace"(u64, *const ReferenceSpaceCreateInfo, *mut u64);
    float_state = "xrGetActionStateFloat"(u64, *const ActionStateGetInfo, *mut ActionStateFloat);
    locate_space = "xrLocateSpace"(u64, u64, i64, *mut SpaceLocation);
    create_swapchain = "xrCreateSwapchain"(u64, *const SwapchainCreateInfo, *mut u64);
    swapchain_images = "xrEnumerateSwapchainImages"(u64, u32, *mut u32, *mut SwapchainImage);
    acquire = "xrAcquireSwapchainImage"(u64, *const Bare, *mut u32);
    wait = "xrWaitSwapchainImage"(u64, *const WaitInfo);
    release = "xrReleaseSwapchainImage"(u64, *const Bare);
    destroy_swapchain = "xrDestroySwapchain"(u64);
}

/// The engine's Vulkan session binding: instance, physical device, device, queue
/// family and queue index.
type Binding = (u64, u64, u64, u32, u32);

type Upload = fn(&mut Option<Readback>, Binding, u64, &[u8]) -> Result<bool, String>;

/// Everything the keyboard reaches outside itself, so the tests can stand in for
/// the runtime, the box and the GPU.
struct Api {
    xr: Host,
    field: fn() -> Option<Field>,
    /// The box's contents and caret, in characters.
    text: fn() -> (String, usize),
    send: fn(SoftKey),
    formats: fn(u64) -> Option<Vec<i64>>,
    /// Copy the picture into a swapchain image; false while the last copy is
    /// still running.
    upload: Upload,
}

static API: OnceLock<Option<Api>> = OnceLock::new();

fn api() -> Option<&'static Api> {
    API.get_or_init(|| {
        Some(Api {
            xr: Host::load()?,
            field,
            text,
            send: crate::devctl::soft_key,
            formats: super::runtime_formats,
            upload,
        })
    })
    .as_ref()
}

fn field() -> Option<Field> {
    use cordial_native::game_activity as ga;
    ga::focused_textbox()?;
    let info = ga::focused_textbox_info();
    Some(Field {
        generation: ga::textbox_generation(),
        // Roblox's input types 5, 9 and 10, as the desktop editors have them.
        // A box nothing is known about is hidden too: the cost of guessing wrong
        // is a password drawn in the air.
        password: info.is_none_or(|i| matches!(i.text_input_type, 5 | 9 | 10)),
        multiline: info.is_some_and(|i| i.multiline != 0),
    })
}

fn text() -> (String, usize) {
    // Not `text_buffer_peek`, which can still hold the previous box's text: a
    // password, shown in the next box's preview.
    let (text, caret) = crate::android::input::text_buffer_snapshot();
    (text, caret.max(0) as usize)
}

/// On the thread inside `xrEndFrame`, one of the calls during which OpenXR has
/// the application synchronise the session's queue itself (Concurrency, in
/// XR_KHR_vulkan_enable2).
fn upload(
    staging: &mut Option<Readback>,
    (_, physical, device, family, index): Binding,
    image: u64,
    pixels: &[u8],
) -> Result<bool, String> {
    let gdpa = crate::android::vulkan::device_proc_getter()
        // Only set if somebody asked for it through `vkGetInstanceProcAddr`.
        .or_else(|| {
            let p = crate::android::vulkan::instance_fn(c"vkGetDeviceProcAddr")?;
            // SAFETY: the specification's signature for this name.
            unsafe { crate::ffi_util::fn_from_address(p) }
        })
        .ok_or("no vkGetDeviceProcAddr")?;
    // SAFETY: the specification's signatures for these two names.
    let (queue_of, memory): (extern "C" fn(u64, u32, u32, *mut u64), _) = unsafe {
        (
            crate::ffi_util::fn_from_address(gdpa(device, c"vkGetDeviceQueue".as_ptr()))
                .ok_or("no vkGetDeviceQueue")?,
            crate::android::vulkan::instance_fn(c"vkGetPhysicalDeviceMemoryProperties")
                .and_then(|p| crate::ffi_util::fn_from_address(p))
                .ok_or("no vkGetPhysicalDeviceMemoryProperties")?,
        )
    };
    let mut queue = 0;
    queue_of(device, family, index, &mut queue);
    let target = Target {
        device,
        queue,
        queue_family: family,
        image,
        // Where a runtime hands over a colour image and wants it back
        // (XR_KHR_vulkan_enable2).
        layout: crate::android::capture::LAYOUT_COLOR_ATTACHMENT_OPTIMAL,
        src_access: 0,
        layer: 0,
        rect: (0, 0, keys::WIDTH as u32, keys::HEIGHT as u32),
        format: 0,
    };
    if staging.is_none() {
        *staging = Some(Readback::new(&target, gdpa, memory, physical as *mut _)?);
    }
    staging.as_mut().map_or(Ok(false), |s| s.write(queue, &target, pixels))
}

struct Swapchain {
    handle: u64,
    images: Vec<u64>,
    swap_red_blue: bool,
    acquired: Option<u32>,
    waited: bool,
    /// What the last released image shows. `None` until one has been released,
    /// before which the runtime may not be handed the swapchain.
    drawn: Option<Picture>,
}

#[derive(Default)]
struct Keyboard {
    // Of the instance.
    instance: u64,
    set: u64,
    aim: u64,
    select: u64,
    hands: [u64; 2],
    priority: u32,
    /// The engine's actions bound to a trigger or select, as a mask of hands.
    engine_select: HashMap<u64, u8>,
    /// A runtime has taken at least one profile with Cordial's bindings in it.
    bound: bool,
    merging: bool,
    attaching: bool,
    max_layers: Option<u32>,
    // Of the session.
    /// Something was refused or failed; nothing more until the next session.
    /// A refusal need not be the keyboard's fault (a lost session fails the
    /// frame too), so it is not held against the instance.
    dead: bool,
    session: u64,
    local: u64,
    view: u64,
    aim_spaces: [u64; 2],
    swapchain: Option<Swapchain>,
    staging: Option<Readback>,
    // While it is up.
    panel: Panel,
    triggers: [Trigger; 2],
    hover: [Option<usize>; 2],
    placed: Option<Pose>,
    syncing: bool,
}

static KEYBOARD: Mutex<Option<Keyboard>> = Mutex::new(None);
static DISPLAY_TIME: AtomicI64 = AtomicI64::new(0);

fn with<R>(f: impl FnOnce(&mut Keyboard) -> R) -> R {
    f(KEYBOARD.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Keyboard::default))
}

impl Keyboard {
    fn drop_session(&mut self) {
        self.session = 0;
        self.dead = false;
        self.swapchain = None;
        self.staging = None;
        self.panel = Panel::default();
        self.release_all();
        self.placed = None;
    }

    fn release_all(&mut self) {
        self.triggers = Default::default();
        self.hover = [None; 2];
        self.syncing = false;
    }

    fn give_up(&mut self, why: String) {
        self.dead = true;
        self.panel.open = false;
        self.release_all();
        say(format!("VR keyboard off until the next session: {why}"));
    }
}

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let off = std::env::var_os("CORDIAL_NO_XR_KEYBOARD").is_some_and(|v| !v.is_empty() && v != "0");
        if off {
            say("CORDIAL_NO_XR_KEYBOARD: no on-screen keyboard".into());
        }
        !off
    })
}

type BeforeHook = fn(&mut [u64]) -> Option<Box<[u64]>>;
type AfterHook = fn(&[u64], i32);

/// Adds the keyboard's part to what the bridge already does around `name`.
pub(super) fn hooked(name: &str, mut o: Observer) -> Observer {
    let (before, after): (Option<BeforeHook>, Option<AfterHook>) = match name {
        "xrGetSystemProperties" => (None, Some(system)),
        "xrCreateActionSet" => (Some(note_priority), None),
        "xrSuggestInteractionProfileBindings" => (Some(suggest), Some(suggested)),
        "xrAttachSessionActionSets" => (Some(attach), Some(attached)),
        "xrSyncActions" => (Some(sync), Some(synced)),
        "xrGetActionStateFloat" | "xrGetActionStateBoolean" => (None, Some(state_read)),
        "xrWaitFrame" => (None, Some(frame_waited)),
        "xrEndFrame" => (Some(end_frame), None),
        "xrDestroySwapchain" => (Some(destroy_swapchain), None),
        "xrDestroySession" => (Some(destroy_session), None),
        "xrDestroyInstance" => (Some(destroy_instance), None),
        _ => return o,
    };
    if !enabled() {
        return o;
    }
    if let Some(ours) = before {
        let theirs: Option<Before> = o.before.take();
        o.before = Some(Box::new(move |v| {
            let kept = theirs.as_ref().and_then(|f| f(v));
            ours(v).or(kept)
        }));
    }
    if let Some(ours) = after {
        let theirs: Option<Observe> = o.after.take();
        o.after = Some(Box::new(move |v, r| {
            if let Some(f) = &theirs {
                f(v, r);
            }
            ours(v, r);
        }));
    }
    o
}

/// The runtime refused a call holding a copy; the engine's own is being made
/// instead.
pub(super) fn refused(name: &str, r: i32) {
    let why = format!("the runtime answered {} to {name} with the keyboard in it", super::result_name(r));
    with(|k| match name {
        // One profile's bindings, not the keyboard: a runtime may lack an input
        // for a controller nobody here holds.
        "xrSuggestInteractionProfileBindings" => {
            k.merging = false;
            say_once(format!("VR keyboard: {why}; that profile has the engine's bindings only"));
        }
        "xrAttachSessionActionSets" => {
            k.attaching = false;
            k.give_up(why);
        }
        _ => k.give_up(why),
    });
}

/// A host copy of the structure at `info`, `words` long, with the array it counts
/// at `count_at` and points at from `ptr_at` copied after it, `extra` appended to
/// that array, then `tail` zeroed words. Returns where the tail starts.
///
/// # Safety
///
/// `info` is such a structure of the guest's, its array of elements `elem` words
/// long.
unsafe fn extended(
    info: u64,
    words: usize,
    count_at: usize,
    ptr_at: usize,
    elem: usize,
    extra: &[u64],
    tail: usize,
) -> (Box<[u64]>, usize) {
    // SAFETY: as the caller promises.
    let (n, array) =
        unsafe { (*((info as usize + count_at) as *const u32) as usize, *((info as usize + ptr_at) as *const u64)) };
    let end = words + n * elem + extra.len();
    let mut b = vec![0u64; end + tail].into_boxed_slice();
    // SAFETY: `words` words of structure and `n` elements of the guest's.
    unsafe {
        std::ptr::copy_nonoverlapping(info as *const u64, b.as_mut_ptr(), words);
        if n != 0 {
            std::ptr::copy_nonoverlapping(array as *const u64, b.as_mut_ptr().add(words), n * elem);
        }
    }
    b[words + n * elem..end].copy_from_slice(extra);
    let base = b.as_mut_ptr();
    // SAFETY: within the copy made above.
    unsafe {
        *(base.cast::<u8>().add(count_at) as *mut u32) = (n + extra.len() / elem) as u32;
        *(base.cast::<u8>().add(ptr_at) as *mut u64) = base.add(words) as u64;
    }
    (b, end)
}

/// # Safety
///
/// `at` is readable as a `T`.
unsafe fn read<T>(at: u64) -> T {
    // SAFETY: as the caller promises.
    unsafe { std::ptr::read_unaligned(at as *const T) }
}

fn chars<const N: usize>(s: &str) -> [u8; N] {
    let mut out = [0; N];
    out[..s.len()].copy_from_slice(s.as_bytes());
    out
}

fn path(api: &Api, instance: u64, s: &str) -> Option<u64> {
    let c = std::ffi::CString::new(s).ok()?;
    let mut p = 0;
    // SAFETY: the host's xrStringToPath, a NUL-terminated name and an out-pointer.
    let r = unsafe { (api.xr.string_to_path)(instance, c.as_ptr(), &mut p) };
    (r == XR_SUCCESS).then_some(p)
}

fn path_name(api: &Api, instance: u64, p: u64) -> String {
    let mut buf = [0u8; 256];
    let mut n = 0;
    // SAFETY: the host's xrPathToString with a buffer of the length given.
    let r = unsafe { (api.xr.path_to_string)(instance, p, buf.len() as u32, &mut n, buf.as_mut_ptr().cast()) };
    if r != XR_SUCCESS {
        return String::new();
    }
    CStr::from_bytes_until_nul(&buf).map_or_else(|_| String::new(), |s| s.to_string_lossy().into_owned())
}

/// Cordial's action set, with an aim pose and a select for each hand.
fn make_actions(k: &mut Keyboard, api: &Api, instance: u64) -> Option<()> {
    let hands = [path(api, instance, "/user/hand/left")?, path(api, instance, "/user/hand/right")?];
    let info = ActionSetCreateInfo {
        ty: TYPE_ACTION_SET_CREATE_INFO,
        next: 0,
        name: chars("cordial_keyboard"),
        localized: chars("Cordial keyboard"),
        // The engine's own highest: a higher set than Cordial's would take the
        // trigger from it, and Cordial's higher would take it from the engine.
        priority: k.priority,
    };
    let mut set = 0;
    // SAFETY: the host's xrCreateActionSet with a complete structure.
    if unsafe { (api.xr.create_action_set)(instance, &info, &mut set) } != XR_SUCCESS {
        return None;
    }
    let action = |name: &str, label: &str, kind: i32| {
        let info = ActionCreateInfo {
            ty: TYPE_ACTION_CREATE_INFO,
            next: 0,
            name: chars(name),
            action_type: kind,
            subaction_count: 2,
            subactions: hands.as_ptr(),
            localized: chars(label),
        };
        let mut a = 0;
        // SAFETY: the host's xrCreateAction; `hands` outlives the call.
        (unsafe { (api.xr.create_action)(set, &info, &mut a) } == XR_SUCCESS).then_some(a)
    };
    k.aim = action("cordial_keyboard_aim", "Keyboard pointer", ACTION_POSE)?;
    k.select = action("cordial_keyboard_select", "Keyboard select", ACTION_FLOAT)?;
    (k.set, k.hands) = (set, hands);
    Some(())
}

fn system(v: &[u64], r: i32) {
    if r == XR_SUCCESS {
        // XrSystemGraphicsProperties: two sizes, then maxLayerCount.
        let at = off("XrSystemProperties", "graphicsProperties") + 8;
        // SAFETY: the XrSystemProperties the runtime just filled.
        let n = unsafe { read::<u32>(v[2] + at as u64) };
        with(|k| k.max_layers = Some(n));
    }
}

fn note_priority(v: &mut [u64]) -> Option<Box<[u64]>> {
    if v[1] != 0 {
        // SAFETY: the guest's XrActionSetCreateInfo.
        let p = unsafe { read::<u32>(v[1] + off("XrActionSetCreateInfo", "priority") as u64) };
        with(|k| k.priority = k.priority.max(p));
    }
    None
}

/// `xrSuggestInteractionProfileBindings(instance, info)`. A second call for a
/// profile **replaces** the first, so Cordial's bindings go into the engine's
/// own.
fn suggest(v: &mut [u64]) -> Option<Box<[u64]>> {
    let (instance, info) = (v[0], v[1]);
    let api = api().filter(|_| info != 0)?;
    with(|k| {
        if k.dead {
            return None;
        }
        // Before anything can fail, so that destroying it forgets the failure.
        k.instance = instance;
        if k.set == 0 && make_actions(k, api, instance).is_none() {
            k.give_up("its action set could not be made".into());
            return None;
        }
        let at = |m: &str| off("XrInteractionProfileSuggestedBinding", m);
        let (count_at, ptr_at) = (at("countSuggestedBindings"), at("suggestedBindings"));
        // SAFETY: the guest's XrInteractionProfileSuggestedBinding.
        let (profile, n, array) = unsafe {
            (
                read::<u64>(info + at("interactionProfile") as u64),
                read::<u32>(info + count_at as u64),
                read::<u64>(info + ptr_at as u64),
            )
        };
        let mut hand_held = false;
        for i in 0..n as u64 {
            // SAFETY: `n` XrActionSuggestedBinding, an action and a path each.
            let (action, p) = unsafe { (read::<u64>(array + i * 16), read::<u64>(array + i * 16 + 8)) };
            let name = path_name(api, instance, p);
            hand_held |= name.starts_with("/user/hand/");
            if let Some(hand) = keys::select_hand(&name) {
                *k.engine_select.entry(action).or_default() |= 1 << hand;
            }
        }
        // Eye gaze and body trackers have nothing to type with.
        if !hand_held {
            return None;
        }
        let select = keys::select_input(&path_name(api, instance, profile));
        let mut extra = Vec::new();
        for hand in ["left", "right"] {
            extra.extend([k.aim, path(api, instance, &format!("/user/hand/{hand}/input/aim/pose"))?]);
            extra.extend([k.select, path(api, instance, &format!("/user/hand/{hand}/{select}"))?]);
        }
        // SAFETY: as above; 40 bytes of structure, 16 an element.
        let (copy, _) = unsafe { extended(info, 5, count_at, ptr_at, 2, &extra, 0) };
        v[1] = copy.as_ptr() as u64;
        k.merging = true;
        Some(copy)
    })
}

fn suggested(_: &[u64], r: i32) {
    with(|k| k.bound |= std::mem::take(&mut k.merging) && r == XR_SUCCESS);
}

/// `xrAttachSessionActionSets(session, info)`, which a session allows once.
fn attach(v: &mut [u64]) -> Option<Box<[u64]>> {
    let info = v[1];
    with(|k| {
        k.drop_session();
        if k.dead || !k.bound || info == 0 {
            return None;
        }
        let at = |m: &str| off("XrSessionActionSetsAttachInfo", m);
        // SAFETY: the guest's XrSessionActionSetsAttachInfo, 32 bytes.
        let (copy, _) = unsafe { extended(info, 4, at("countActionSets"), at("actionSets"), 1, &[k.set], 0) };
        v[1] = copy.as_ptr() as u64;
        k.attaching = true;
        Some(copy)
    })
}

fn attached(v: &[u64], r: i32) {
    let Some(api) = api() else { return };
    let session = v[0];
    with(|k| {
        if !std::mem::take(&mut k.attaching) || r != XR_SUCCESS {
            return;
        }
        let reference = |kind: i32| {
            let info = ReferenceSpaceCreateInfo {
                ty: TYPE_REFERENCE_SPACE_CREATE_INFO,
                next: 0,
                space_type: kind,
                pose: IDENTITY,
            };
            let mut s = 0;
            // SAFETY: the host's xrCreateReferenceSpace.
            (unsafe { (api.xr.create_reference_space)(session, &info, &mut s) } == XR_SUCCESS).then_some(s)
        };
        let aim = |hand: u64| {
            let info = ActionSpaceCreateInfo {
                ty: TYPE_ACTION_SPACE_CREATE_INFO,
                next: 0,
                action: k.aim,
                subaction: hand,
                pose: IDENTITY,
            };
            let mut s = 0;
            // SAFETY: the host's xrCreateActionSpace.
            (unsafe { (api.xr.create_action_space)(session, &info, &mut s) } == XR_SUCCESS).then_some(s)
        };
        let spaces = (|| Some((reference(SPACE_LOCAL)?, reference(SPACE_VIEW)?, aim(k.hands[0])?, aim(k.hands[1])?)))();
        match spaces {
            Some((local, view, left, right)) => {
                (k.session, k.local, k.view, k.aim_spaces) = (session, local, view, [left, right]);
                say_once("VR keyboard ready: it opens when a text box takes focus".into());
            }
            None => k.give_up("its spaces could not be made".into()),
        }
    });
}

/// `xrSyncActions(session, info)`. Cordial's set is read only while the
/// keyboard is up or a pull it took is still held.
fn sync(v: &mut [u64]) -> Option<Box<[u64]>> {
    let (session, info) = (v[0], v[1]);
    let api = api().filter(|_| info != 0)?;
    with(|k| {
        if k.dead || session == 0 || k.session != session {
            return None;
        }
        if k.panel.update((api.field)(), Instant::now()) {
            k.placed = None;
            // The last picture is of another box: not to be shown while the
            // new one is on its way.
            if let Some(s) = k.swapchain.as_mut() {
                s.drawn = None;
            }
        }
        if !k.panel.open && !k.triggers.iter().any(|t| t.owned) {
            k.release_all();
            return None;
        }
        k.syncing = true;
        let at = |m: &str| off("XrActionsSyncInfo", m);
        // XrActiveActionSet: the set, and no subaction path.
        let ours = [k.set, 0];
        // SAFETY: the guest's XrActionsSyncInfo, 32 bytes, 16 an element.
        let (copy, _) = unsafe { extended(info, 4, at("countActiveActionSets"), at("activeActionSets"), 2, &ours, 0) };
        v[1] = copy.as_ptr() as u64;
        Some(copy)
    })
}

fn locate(api: &Api, space: u64, base: u64, time: i64) -> Option<Pose> {
    let mut l = SpaceLocation { ty: TYPE_SPACE_LOCATION, next: 0, flags: 0, pose: IDENTITY };
    // SAFETY: the host's xrLocateSpace into a complete XrSpaceLocation.
    let r = unsafe { (api.xr.locate_space)(space, base, time, &mut l) };
    (r == XR_SUCCESS && l.flags & LOCATION_VALID == LOCATION_VALID).then_some(l.pose)
}

/// After a sync with Cordial's set in it: point, press, type.
fn synced(v: &[u64], r: i32) {
    let Some(api) = api() else { return };
    let session = v[0];
    let time = DISPLAY_TIME.load(Ordering::Relaxed);
    with(|k| {
        if !k.syncing || k.session != session {
            return;
        }
        // XR_SESSION_NOT_FOCUSED is a success with every input inactive.
        if r != XR_SUCCESS {
            k.release_all();
            return;
        }
        if k.panel.open && k.placed.is_none() {
            k.placed = locate(api, k.view, k.local, time).map(keys::place);
        }
        for hand in 0..2 {
            let get = ActionStateGetInfo {
                ty: TYPE_ACTION_STATE_GET_INFO,
                next: 0,
                action: k.select,
                subaction: k.hands[hand],
            };
            let mut state = ActionStateFloat {
                ty: TYPE_ACTION_STATE_FLOAT,
                next: 0,
                current: 0.0,
                changed: 0,
                changed_at: 0,
                active: 0,
            };
            // SAFETY: the host's xrGetActionStateFloat with complete structures.
            let got = unsafe { (api.xr.float_state)(session, &get, &mut state) };
            let value = if got == XR_SUCCESS && state.active != 0 { state.current } else { 0.0 };
            let uv = k
                .placed
                .filter(|_| k.panel.open)
                .and_then(|panel| keys::ray(locate(api, k.aim_spaces[hand], k.local, time)?, panel));
            let symbols = k.panel.symbols;
            k.hover[hand] = uv.and_then(|uv| keys::key_at(symbols, uv));
            if k.triggers[hand].step(value, uv.is_some())
                && let Some(i) = k.hover[hand]
                && let Some(key) = k.panel.press(keys::cells(symbols)[i].key)
            {
                (api.send)(key);
            }
        }
    });
}

/// `xrGetActionState{Float,Boolean}(session, getInfo, state)`: a pull the
/// keyboard owns reads as released. Both states hold `currentState` and
/// `changedSinceLastSync` in the same places, four bytes each.
fn state_read(v: &[u64], r: i32) {
    if r != XR_SUCCESS || v[1] == 0 || v[2] == 0 {
        return;
    }
    with(|k| {
        let owned = k.triggers.iter().enumerate().fold(0u8, |m, (h, t)| m | (u8::from(t.owned) << h));
        if owned == 0 || k.session != v[0] {
            return;
        }
        let at = |m: &str| off("XrActionStateGetInfo", m) as u64;
        // SAFETY: the guest's XrActionStateGetInfo.
        let (action, sub) = unsafe { (read::<u64>(v[1] + at("action")), read::<u64>(v[1] + at("subactionPath"))) };
        let Some(&bound) = k.engine_select.get(&action) else { return };
        // With no subaction path the runtime has merged the hands.
        let asked = match k.hands.iter().position(|&h| h == sub) {
            _ if sub == 0 => 0b11,
            Some(h) => 1 << h,
            None => return,
        };
        if bound & asked & owned == 0 {
            return;
        }
        for m in ["currentState", "changedSinceLastSync"] {
            // SAFETY: the state the runtime has just written for the guest.
            unsafe { std::ptr::write_unaligned((v[2] as usize + off("XrActionStateFloat", m)) as *mut u32, 0) };
        }
    });
}

fn frame_waited(v: &[u64], r: i32) {
    if r == XR_SUCCESS && v[2] != 0 {
        // SAFETY: the XrFrameState the runtime just filled.
        let t = unsafe { read::<i64>(v[2] + off("XrFrameState", "predictedDisplayTime") as u64) };
        DISPLAY_TIME.store(t, Ordering::Relaxed);
    }
}

fn make_swapchain(api: &Api, session: u64) -> Result<Swapchain, String> {
    let formats = (api.formats)(session).ok_or("the runtime lists no swapchain formats")?;
    let &(format, swap_red_blue) =
        FORMATS.iter().find(|f| formats.contains(&f.0)).ok_or("the runtime has no 8-bit RGBA format")?;
    let info = SwapchainCreateInfo {
        ty: TYPE_SWAPCHAIN_CREATE_INFO,
        next: 0,
        create_flags: 0,
        usage: USAGE_COLOR_ATTACHMENT | USAGE_TRANSFER_DST,
        format,
        samples: 1,
        width: keys::WIDTH as u32,
        height: keys::HEIGHT as u32,
        faces: 1,
        array: 1,
        mips: 1,
    };
    let mut handle = 0;
    // SAFETY: the host's xrCreateSwapchain with a complete structure.
    let r = unsafe { (api.xr.create_swapchain)(session, &info, &mut handle) };
    if r != XR_SUCCESS {
        return Err(format!("xrCreateSwapchain -> {}", super::result_name(r)));
    }
    let mut n = 0;
    let mut images = [SwapchainImage { ty: TYPE_SWAPCHAIN_IMAGE_VULKAN, next: 0, image: 0 }; 16];
    // SAFETY: room for 16, and `n` says how many were written.
    let r = unsafe { (api.xr.swapchain_images)(handle, images.len() as u32, &mut n, images.as_mut_ptr()) };
    if r != XR_SUCCESS {
        return Err(format!("xrEnumerateSwapchainImages -> {}", super::result_name(r)));
    }
    let images = images[..(n as usize).min(images.len())].iter().map(|i| i.image).collect();
    Ok(Swapchain { handle, images, swap_red_blue, acquired: None, waited: false, drawn: None })
}

/// Bring the swapchain up to `picture`, without ever waiting: a step that is not
/// ready is left for the next frame, the compositor showing the last image
/// meanwhile.
fn paint(k: &mut Keyboard, api: &Api, binding: Binding, picture: Picture) -> Result<(), String> {
    if k.swapchain.is_none() {
        k.swapchain = Some(make_swapchain(api, k.session)?);
    }
    let Some(s) = k.swapchain.as_mut() else { return Ok(()) };
    if s.drawn.as_ref() == Some(&picture) {
        return Ok(());
    }
    let index = match s.acquired {
        Some(i) => i,
        None => {
            let info = Bare { ty: TYPE_SWAPCHAIN_IMAGE_ACQUIRE_INFO, next: 0 };
            let mut i = 0;
            // SAFETY: the host's xrAcquireSwapchainImage.
            let r = unsafe { (api.xr.acquire)(s.handle, &info, &mut i) };
            if r != XR_SUCCESS {
                return Err(format!("xrAcquireSwapchainImage -> {}", super::result_name(r)));
            }
            *s.acquired.insert(i)
        }
    };
    if !s.waited {
        let info = WaitInfo { ty: TYPE_SWAPCHAIN_IMAGE_WAIT_INFO, next: 0, timeout: 0 };
        // SAFETY: the host's xrWaitSwapchainImage.
        match unsafe { (api.xr.wait)(s.handle, &info) } {
            XR_SUCCESS => s.waited = true,
            XR_TIMEOUT_EXPIRED => return Ok(()),
            r => return Err(format!("xrWaitSwapchainImage -> {}", super::result_name(r))),
        }
    }
    let mut pixels = keys::draw(&picture).map_err(|e| format!("cairo: {e}"))?;
    if s.swap_red_blue {
        pixels.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.swap(0, 2));
    }
    let image = *s.images.get(index as usize).ok_or("an image index past the swapchain")?;
    if !(api.upload)(&mut k.staging, binding, image, &pixels)? {
        return Ok(());
    }
    let info = Bare { ty: TYPE_SWAPCHAIN_IMAGE_RELEASE_INFO, next: 0 };
    // SAFETY: the host's xrReleaseSwapchainImage, of the image waited for.
    let r = unsafe { (api.xr.release)(s.handle, &info) };
    if r != XR_SUCCESS {
        return Err(format!("xrReleaseSwapchainImage -> {}", super::result_name(r)));
    }
    (s.acquired, s.waited, s.drawn) = (None, false, Some(picture));
    Ok(())
}

/// `xrEndFrame(session, info)`: the keyboard over the engine's layers.
fn end_frame(v: &mut [u64]) -> Option<Box<[u64]>> {
    let (session, info) = (v[0], v[1]);
    if info == 0 {
        return None;
    }
    with(|k| {
        let placed = k.placed.filter(|_| !k.dead && k.panel.open && k.session == session)?;
        let api = api()?;
        let at = |m: &str| off("XrFrameEndInfo", m);
        // SAFETY: the guest's XrFrameEndInfo.
        let layers = unsafe { read::<u32>(info + at("layerCount") as u64) };
        // A frame the engine draws nothing in stays empty. 16 is the fewest a
        // runtime may allow.
        if layers == 0 || layers >= k.max_layers.unwrap_or(16) {
            return None;
        }
        let (text, caret) = (api.text)();
        // Focus may have moved since the sync that set `field`, so a password box
        // on either side hides. Asked after the text, not before.
        let password = k.panel.field.password || (api.field)().is_some_and(|f| f.password);
        let picture = Picture {
            symbols: k.panel.symbols,
            shift: k.panel.shift,
            multiline: k.panel.field.multiline,
            hover: k.hover,
            preview: keys::preview(&text, caret, password),
        };
        let Some(binding) = XR.lock().unwrap().binding else {
            k.give_up("no Vulkan session binding was seen".into());
            return None;
        };
        if let Err(e) = paint(k, api, binding, picture) {
            k.give_up(e);
            return None;
        }
        let swapchain = k.swapchain.as_ref().filter(|s| s.drawn.is_some())?.handle;
        // SAFETY: the guest's XrFrameEndInfo, 40 bytes, and its layer pointers.
        let (mut copy, tail) =
            unsafe { extended(info, 5, at("layerCount"), at("layers"), 1, &[0], size_of::<Quad>() / 8) };
        let quad = Quad {
            ty: TYPE_COMPOSITION_LAYER_QUAD,
            next: 0,
            flags: 0,
            space: k.local,
            eyes: 0,
            image: SubImage { swapchain, rect: [0, 0, keys::WIDTH, keys::HEIGHT], array_index: 0 },
            pose: placed,
            size: keys::SIZE,
        };
        // SAFETY: the tail is the size of a Quad and as aligned as its fields.
        unsafe { std::ptr::write(copy.as_mut_ptr().add(tail).cast::<Quad>(), quad) };
        copy[tail - 1] = copy[tail..].as_ptr() as u64;
        v[1] = copy.as_ptr() as u64;
        Some(copy)
    })
}

/// The engine is letting go of a swapchain of its own, which on leaving a
/// session is the last call before its Vulkan device goes: it then destroys the
/// instance and never the session, so Cordial's swapchain and staging buffer
/// would outlive the device and freeing them corrupts the heap (issue 499).
/// Both are made again at the next frame that needs them.
fn destroy_swapchain(_: &mut [u64]) -> Option<Box<[u64]>> {
    with(|k| {
        k.staging = None;
        if let (Some(s), Some(api)) = (k.swapchain.take(), api()) {
            // SAFETY: the host's xrDestroySwapchain, of a swapchain Cordial made
            // and has just forgotten.
            unsafe { (api.xr.destroy_swapchain)(s.handle) };
        }
    });
    None
}

fn destroy_session(v: &mut [u64]) -> Option<Box<[u64]>> {
    with(|k| {
        if k.session == v[0] {
            // Before the engine can destroy the device the staging buffer is on.
            k.drop_session();
        }
    });
    None
}

fn destroy_instance(v: &mut [u64]) -> Option<Box<[u64]>> {
    with(|k| {
        if k.instance == v[0] {
            *k = Keyboard::default();
        }
    });
    None
}

#[cfg(test)]
mod tests;
