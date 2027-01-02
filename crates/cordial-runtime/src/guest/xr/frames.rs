//! Swapchains, session states and frames: following them for the log, and
//! capturing what the engine drew.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

use super::{off, result_name, say, say_once, type_size, views, XR_SUCCESS};

const XR_TYPE_EVENT_DATA_SESSION_STATE_CHANGED: u32 = 18;
/// An event of no particular kind, which an application passes over.
const XR_TYPE_EVENT_DATA_BUFFER: u32 = 16;
const XR_SESSION_STATE_EXITING: i32 = 8;

/// Set when the engine asks for its own session to exit, so that the EXITING
/// which follows is left to it.
pub(super) static ENGINE_ASKED_TO_EXIT: AtomicBool = AtomicBool::new(false);

pub(super) const XR_TYPE_COMPOSITION_LAYER_PROJECTION: u32 = 35;

const XR_TYPE_GRAPHICS_BINDING_VULKAN_KHR: u32 = 1_000_025_000;

pub(super) struct Swapchain {
    /// What the engine asked for.
    format: i64,
    /// What the runtime was asked for (`create_swapchain`).
    pub(super) made: i64,
    width: u32,
    height: u32,
    array: u32,
    samples: u32,
    pub(super) images: Vec<u64>,
    pub(super) acquired: VecDeque<u32>,
    /// Whether the images may be read by a transfer, which the mirror's
    /// blit needs (`widen_swapchain_usage`).
    pub(super) transfer_src: bool,
}

/// x, y, width, height.
type Rect = (i32, i32, u32, u32);

/// One eye of a projection layer: swapchain, array index, rect, field of view.
type Eye = (u64, u32, Rect, [f32; 4]);

#[derive(Default)]
pub(super) struct XrState {
    /// instance, physical device, device, queue family, queue index.
    pub(super) binding: Option<(u64, u64, u64, u32, u32)>,
    pub(super) swapchains: HashMap<u64, Swapchain>,
    /// The left eye of the last projection layer submitted while a capture
    /// was pending: swapchain, array index, rect.
    target: Option<(u64, u32, Rect)>,
    /// Both eyes of the last projection layer submitted, for the window
    /// mirror (`xr_mirror`): swapchain, array index, rect and field of view
    /// (angleLeft, angleRight, angleUp, angleDown), left first.
    mirror: Option<[Option<Eye>; 2]>,
}

pub(super) static XR: std::sync::LazyLock<Mutex<XrState>> = std::sync::LazyLock::new(|| Mutex::new(XrState::default()));

pub static END_FRAMES: AtomicU64 = AtomicU64::new(0);

pub(super) static LAST_PERIOD: AtomicU64 = AtomicU64::new(0);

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
pub(super) unsafe fn note_session(info: u64, out: u64, r: i32) {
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
pub(super) unsafe fn note_swapchain(info: u64, handle: u64, made: i64) {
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
pub(super) unsafe fn note_images(swapchain: u64, n: u32, arr: u64) {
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
pub(super) unsafe fn view_config_text(n: u32, arr: u64) -> String {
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
pub(super) unsafe fn end_frame(info: u64) {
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
pub(super) fn release(swapchain: u64) {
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
pub(super) unsafe fn note_event(ev: u64) {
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
        if s == XR_SESSION_STATE_EXITING && !ENGINE_ASKED_TO_EXIT.swap(false, Ordering::Relaxed) {
            say("the runtime asked the app to quit; closing, as when the window is closed".into());
            crate::android::looper::request_quit();
            // The engine must not see it: it destroys the session and then
            // asks for it again from another thread, which crashes it (issue
            // 499).
            // SAFETY: as the caller promises.
            unsafe { *(ev as *mut u32) = XR_TYPE_EVENT_DATA_BUFFER };
        }
    } else {
        say_once(format!("xrPollEvent: event type {ty}"));
    }
}
