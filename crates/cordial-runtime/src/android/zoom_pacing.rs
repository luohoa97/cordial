//! Above about 600 frames a second the avatar stays see-through, or fades back
//! over seconds, after zooming out of first person. For a moment after zoom
//! input frames are held to [`SAFE_FPS`]; nothing of Roblox's is changed
//! (ADR-001). `CORDIAL_NO_ZOOM_PACING=1` is the control.
//!
//! Frames already that far apart are not held, so a frame limit of [`SAFE_FPS`]
//! or less is as good as untouched and the limit need not be known. A camera
//! moved by the game or pushed in by a wall comes with no input and is not
//! covered.

use super::hitch::{timed, Call};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, OnceLock};
use std::time::{Duration, Instant};

/// The avatar faded properly at 360, 480 and 600 frames a second and not at
/// 800 (ADR-095). Below 600, since it may have passed by jitter (`INFERRED`).
const SAFE_FPS: u64 = 480;
/// How long after the last zoom input frames are held, enough for the fade.
const HOLD: Duration = Duration::from_millis(600);

/// Linux `KEY_I` and `KEY_O`, Roblox's own zoom keys.
const ZOOM_KEYS: [i32; 2] = [23, 24];

const INTERVAL_NS: u64 = 1_000_000_000 / SAFE_FPS;
const HOLD_NS: u64 = HOLD.as_nanos() as u64;

/// Times are nanoseconds from any fixed point.
struct Pacer {
    /// Frames are held until then: 0 for not at all, `u64::MAX` while a zoom key
    /// is down.
    until: AtomicU64,
    /// When the last held frame went.
    last: AtomicU64,
}

impl Pacer {
    const fn new() -> Self {
        Pacer { until: AtomicU64::new(0), last: AtomicU64::new(0) }
    }

    fn zoomed(&self, now: u64) {
        self.until.fetch_max(now + HOLD_NS, Ordering::Relaxed);
    }

    fn key(&self, down: bool, now: u64) {
        self.until.store(if down { u64::MAX } else { now + HOLD_NS }, Ordering::Relaxed);
    }

    /// How long to hold a frame that is ready at `now`: nothing outside a zoom,
    /// nor for one already a whole interval after the last.
    fn delay(&self, until: u64, now: u64) -> u64 {
        if now >= until {
            // Not if a new zoom has just moved it.
            let _ = self.until.compare_exchange(until, 0, Ordering::Relaxed, Ordering::Relaxed);
            return 0;
        }
        (self.last.load(Ordering::Relaxed) + INTERVAL_NS).saturating_sub(now)
    }
}

static PACER: Pacer = Pacer::new();

fn now_ns() -> u64 {
    static BASE: LazyLock<Instant> = LazyLock::new(Instant::now);
    BASE.elapsed().as_nanos() as u64
}

fn on() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_NO_ZOOM_PACING").is_none())
}

/// A wheel or touchpad scroll reached the game.
pub fn scrolled() {
    if on() {
        PACER.zoomed(now_ns());
    }
}

/// A key reached the game.
pub fn key(down: bool, evdev_code: i32) {
    if ZOOM_KEYS.contains(&evdev_code) && on() {
        PACER.key(down, now_ns());
    }
}

/// Hold this frame if a zoom is under way. Called on the presenting thread;
/// outside a zoom it is one relaxed load.
pub fn wait() {
    let until = PACER.until.load(Ordering::Relaxed);
    if until == 0 {
        return;
    }
    let delay = PACER.delay(until, now_ns());
    if delay > 0 {
        std::thread::sleep(Duration::from_nanos(delay));
    }
    PACER.last.store(now_ns(), Ordering::Relaxed);
}

/// `eglSwapBuffers` for the OpenGL ES path, paced like a Vulkan present.
extern "C" fn swap_buffers(display: *mut c_void, surface: *mut c_void) -> u32 {
    type Swap = extern "C" fn(*mut c_void, *mut c_void) -> u32;
    static HOST: OnceLock<Option<Swap>> = OnceLock::new();
    super::glcount::SWAP_BUFFERS.fetch_add(1, Ordering::Relaxed);
    wait();
    super::frame_pacing::record_present();
    // SAFETY: EGL's signature for this name.
    match HOST.get_or_init(|| unsafe { crate::bionic::host_fn(c"eglSwapBuffers") }) {
        Some(f) => timed(Call::Present, || super::wayland::present_canvas(|| f(display, surface))),
        None => 0, // EGL_FALSE
    }
}

pub fn overrides() -> Vec<(&'static str, *mut c_void)> {
    vec![("eglSwapBuffers", swap_buffers as *const () as *mut c_void)]
}

#[cfg(test)]
mod tests {
    use super::*;

    const MS: u64 = 1_000_000;

    /// The delay for a frame ready at `now`.
    fn delay(p: &Pacer, now: u64) -> u64 {
        p.delay(p.until.load(Ordering::Relaxed), now)
    }

    #[test]
    fn frames_are_held_only_after_a_zoom_and_only_when_early() {
        let p = Pacer::new();
        p.last.store(1000 * MS, Ordering::Relaxed);
        assert_eq!(delay(&p, 1000 * MS + 1), 0, "no zoom");
        p.zoomed(1000 * MS);
        assert_eq!(delay(&p, 1001 * MS), INTERVAL_NS - MS, "early");
        assert_eq!(delay(&p, 1000 * MS + INTERVAL_NS), 0, "on time");
        assert_eq!(delay(&p, 1050 * MS), 0, "slow already");
    }

    #[test]
    fn it_ends_after_the_last_zoom_input() {
        let p = Pacer::new();
        p.zoomed(1000 * MS);
        p.zoomed(1500 * MS);
        p.last.store(2000 * MS, Ordering::Relaxed);
        assert!(delay(&p, 2000 * MS) > 0, "the second notch restarted it");
        assert_eq!(delay(&p, 1500 * MS + HOLD_NS), 0);
        assert_eq!(p.until.load(Ordering::Relaxed), 0, "back to one load a frame");
    }

    #[test]
    fn a_held_zoom_key_lasts_until_it_is_let_go() {
        let p = Pacer::new();
        p.key(true, 1000 * MS);
        p.zoomed(2000 * MS);
        p.last.store(60_000 * MS, Ordering::Relaxed);
        assert!(delay(&p, 60_000 * MS) > 0);
        p.key(false, 60_000 * MS);
        assert_eq!(delay(&p, 60_000 * MS + HOLD_NS), 0);
    }
}
