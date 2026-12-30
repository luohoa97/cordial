//! Where a guest frame's time goes, for the `[guest] frames:` line of the log
//! (docs/vr/dynarmic-design.md §9.14). CPU use alone cannot say why a VR game
//! misses the headset's rate while no thread is busy: the thread that ends the
//! frame may be waiting for the headset, the graphics card or another thread.
//!
//! A frame ends at `xrEndFrame`, or at a present for a phone build. Calls that
//! can block are timed on both the wall and the thread's own CPU clock, so only
//! the part spent blocked counts, and what no timed call explains is a wait for
//! another thread or for a processor.

use std::cell::Cell;
use std::sync::Mutex;
use std::time::Duration;

use cordial_guest::Handler;

/// An interval longer than this is a session restarting, not a frame.
const GAP_NS: u64 = 1_000_000_000;

/// What a timed call blocks on: an index into the sums below.
const PACE: usize = 0;
const RUNTIME: usize = 1;
const GRAPHICS: usize = 2;

type Blocked = [u64; 3];

fn blocks_on(name: &str) -> Option<usize> {
    Some(match name {
        "xrWaitFrame" => PACE,
        "xrBeginFrame"
        | "xrEndFrame"
        | "xrAcquireSwapchainImage"
        | "xrWaitSwapchainImage"
        | "xrReleaseSwapchainImage" => RUNTIME,
        "vkWaitForFences"
        | "vkWaitSemaphores"
        | "vkWaitSemaphoresKHR"
        | "vkQueueWaitIdle"
        | "vkDeviceWaitIdle"
        | "vkGetQueryPoolResults"
        | "vkQueueSubmit"
        | "vkQueueSubmit2"
        | "vkQueueSubmit2KHR"
        | "vkAcquireNextImageKHR"
        | "vkQueuePresentKHR" => GRAPHICS,
        _ => return None,
    })
}

#[derive(Clone, Copy)]
struct Clocks {
    wall: u64,
    cpu: u64,
}

impl Clocks {
    fn now() -> Clocks {
        let read = |id| {
            let mut t = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            // SAFETY: a clock every Linux has, and a timespec to fill.
            unsafe { libc::clock_gettime(id, &mut t) };
            t.tv_sec as u64 * 1_000_000_000 + t.tv_nsec as u64
        };
        Clocks { wall: read(libc::CLOCK_MONOTONIC), cpu: read(libc::CLOCK_THREAD_CPUTIME_ID) }
    }

    /// Wall and CPU time from `self` to `end`.
    fn until(self, end: Clocks) -> (u64, u64) {
        (end.wall.saturating_sub(self.wall), end.cpu.saturating_sub(self.cpu))
    }
}

#[derive(Default)]
struct Window {
    frames: u64,
    /// The thread that ended the last frame.
    tid: i32,
    wall: u64,
    cpu: u64,
    /// The runtime's predicted display period for each frame. 0 outside OpenXR.
    period: u64,
    /// Blocked on the frame thread, and on every thread.
    own: Blocked,
    all: Blocked,
}

type Sums = Mutex<Window>;

const fn sums() -> Sums {
    Mutex::new(Window { frames: 0, tid: 0, wall: 0, cpu: 0, period: 0, own: [0; 3], all: [0; 3] })
}

static SUMS: Sums = sums();

thread_local! {
    /// This thread's blocked time since it last ended a frame.
    static OWN: Cell<Blocked> = const { Cell::new([0; 3]) };
    static LAST: Cell<Option<Clocks>> = const { Cell::new(None) };
}

/// `inner` with its blocked time counted, if command `name` can block.
pub(super) fn timed(name: &str, inner: Handler) -> Handler {
    timed_into(&SUMS, name, inner)
}

fn timed_into(sums: &'static Sums, name: &str, inner: Handler) -> Handler {
    let Some(on) = blocks_on(name) else { return inner };
    let ends_frame = matches!(name, "xrEndFrame" | "vkQueuePresentKHR");
    Box::new(move |c| {
        let start = Clocks::now();
        let out = inner(c);
        let end = Clocks::now();
        let (wall, cpu) = start.until(end);
        blocked(sums, on, wall.saturating_sub(cpu));
        if ends_frame {
            frame(sums, end);
        }
        out
    })
}

fn blocked(sums: &Sums, on: usize, ns: u64) {
    let mut own = OWN.get();
    own[on] += ns;
    OWN.set(own);
    sums.lock().unwrap().all[on] += ns;
}

fn frame(sums: &Sums, now: Clocks) {
    let own = OWN.take();
    let Some(last) = LAST.replace(Some(now)) else { return };
    let (wall, cpu) = last.until(now);
    if wall > GAP_NS {
        return;
    }
    let mut w = sums.lock().unwrap();
    w.frames += 1;
    w.tid = crate::ffi_util::gettid();
    w.wall += wall;
    w.cpu += cpu;
    w.period += super::xr::display_period_ns();
    for (sum, ns) in w.own.iter_mut().zip(own) {
        *sum += ns;
    }
}

/// The frames since the last call as one line, or `None` if there were none.
pub fn report(over: Duration) -> Option<String> {
    let w = std::mem::take(&mut *SUMS.lock().unwrap());
    (w.frames > 0).then(|| line(&w, over))
}

fn line(w: &Window, over: Duration) -> String {
    let ms = |ns: u64| ns as f64 / 1e6 / w.frames as f64;
    let named: u64 = w.own.iter().sum();
    let others: [u64; 3] = std::array::from_fn(|i| w.all[i].saturating_sub(w.own[i]));
    let period = if w.period > 0 { format!(" (display period {:.1} ms)", ms(w.period)) } else { String::new() };
    format!(
        "frames: {} in {:.1}s, each {:.1} ms{period} on thread {}: {:.1} running, blocked {:.1} in xrWaitFrame, {:.1} in \
         other OpenXR calls, {:.1} on graphics, {:.1} on other threads or a processor; other threads blocked \
         {:.1}, {:.1} and {:.1} in the first three",
        w.frames,
        over.as_secs_f64(),
        ms(w.wall),
        w.tid,
        ms(w.cpu),
        ms(w.own[PACE]),
        ms(w.own[RUNTIME]),
        ms(w.own[GRAPHICS]),
        ms(w.wall.saturating_sub(w.cpu + named)),
        ms(others[PACE]),
        ms(others[RUNTIME]),
        ms(others[GRAPHICS]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sleep(ms: u64) {
        std::thread::sleep(Duration::from_millis(ms));
    }

    fn spin(ms: u64) {
        let start = Clocks::now();
        while start.until(Clocks::now()).1 < ms * 1_000_000 {}
    }

    #[test]
    fn each_part_of_a_frame_is_counted_where_it_was_spent() {
        // Not the process's, which other tests' stubs add to.
        static MINE: Sums = sums();
        let rt = cordial_guest::Runtime::new(cordial_guest::Options::default());
        let stub = |name: &'static str, work: fn()| {
            rt.register(
                name,
                timed_into(
                    &MINE,
                    name,
                    Box::new(move |_| {
                        work();
                        Ok(())
                    }),
                ),
            )
        };
        let call = |f: u64| {
            cordial_guest::guest_call(&rt, f, &[], &[]).unwrap();
        };
        let wait = stub("xrWaitFrame", || sleep(20));
        // Busy inside a timed call is running, not blocked.
        let submit = stub("vkQueueSubmit", || spin(10));
        let fence = stub("vkWaitForFences", || sleep(30));
        let end = stub("xrEndFrame", || {});

        call(end);
        *MINE.lock().unwrap() = Window::default();
        std::thread::scope(|s| {
            s.spawn(|| blocked(&MINE, GRAPHICS, 50_000_000));
        });
        call(wait);
        call(submit);
        call(fence);
        sleep(40);
        call(end);

        let w = std::mem::take(&mut *MINE.lock().unwrap());
        let ms = |ns: u64| ns / 1_000_000;
        assert_eq!((w.frames, w.tid), (1, crate::ffi_util::gettid()));
        // Lower bounds only: a busy machine makes every part longer.
        assert!(ms(w.cpu) >= 10, "{} ms running", ms(w.cpu));
        assert!(ms(w.own[PACE]) >= 19, "{:?}", w.own);
        assert!(ms(w.own[GRAPHICS]) >= 29, "{:?}", w.own);
        assert!(w.own[RUNTIME] < w.own[PACE], "{:?}", w.own);
        assert!(w.all[GRAPHICS] - w.own[GRAPHICS] == 50_000_000, "{:?} {:?}", w.own, w.all);
        let rest = w.wall - w.cpu - w.own.iter().sum::<u64>();
        assert!(ms(rest) >= 39, "{} ms unexplained", ms(rest));

        // A restarted session is not a frame.
        LAST.set(Some(Clocks { wall: 0, cpu: 0 }));
        call(end);
        assert_eq!(MINE.lock().unwrap().frames, 0);
    }

    #[test]
    fn the_line_is_per_frame() {
        let w = Window {
            frames: 2,
            tid: 7,
            wall: 32_000_000,
            cpu: 16_000_000,
            period: 33_300_000,
            own: [2_000_000, 0, 4_000_000],
            all: [2_000_000, 0, 10_000_000],
        };
        assert_eq!(
            line(&w, Duration::from_secs(10)),
            "frames: 2 in 10.0s, each 16.0 ms (display period 16.6 ms) on thread 7: 8.0 running, blocked 1.0 in xrWaitFrame, 0.0 in other \
             OpenXR calls, 2.0 on graphics, 5.0 on other threads or a processor; other threads blocked 0.0, 0.0 \
             and 3.0 in the first three"
        );
    }
}
