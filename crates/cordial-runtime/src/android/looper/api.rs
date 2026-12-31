//! The `ALooper_*` functions the engine calls.

use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use super::{
    census, clock_ms, epoll_ctl, epoll_wait, publish_registrations, read, write, EpollEvent, Looper, Registration,
    BLOCK_EXPIRED, EPOLLIN, EPOLL_CTL_ADD, POLLS, POLLS_COALESCED, POLL_CALLBACK, POLL_ERROR, POLL_TIMEOUT, POLL_WAKE,
};
use crate::android::{frame_pacing, glcount, trace};

#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

unsafe extern "C" {
    fn nanosleep(req: *const Timespec, rem: *mut Timespec) -> c_int;
}

/// The longest an "infinite" `pollOnce` actually sleeps. Honouring -1 literally
/// let a lost wakeup freeze a client for good in `epoll_wait(-1)`; the ceiling
/// turns that into one late frame. 50 ms matches `pump`'s own cadence.
pub(super) const BLOCK_CEILING_MS: c_int = 50;

/// Microseconds an idle zero-timeout poll sleeps before looking again. The
/// engine calls `ALooper_pollOnce(0)` in a tight loop that otherwise costs a
/// whole core (`docs/analysis/startup-and-idle-cost.md`). It must still look,
/// because this looper carries the Wayland connection and input descriptors.
/// 250 is a thirtieth of a 120 fps frame and caps the syscalls at 4000 a
/// second. `CORDIAL_POLL_COALESCE_US=0` turns it off, which is the control.
pub(super) const ZERO_TIMEOUT_COALESCE_US_DEFAULT: u64 = 250;

/// The same while the engine has slowed itself to a frame a second
/// ([`frame_pacing::engine_idle`]), when nothing is waiting for the next look and
/// 4000 wake-ups a second only keep a laptop's processor out of deep sleep. It is
/// also the most this adds to the first frame after input.
pub(super) const IDLE_COALESCE_NS: u64 = 4_000_000;

/// How long an idle zero-timeout poll waits. A `configured` 0 is off, idle or not.
pub(super) fn backoff_wait_ns(configured: u64, engine_idle: bool) -> u64 {
    if engine_idle && configured > 0 {
        configured.max(IDLE_COALESCE_NS)
    } else {
        configured
    }
}

/// Empty zero-timeout polls in a row before the loop counts as idle: high enough
/// never to slow a burst during a frame, low enough to catch a spin within a
/// fraction of a millisecond.
pub(super) const IDLE_SPIN_THRESHOLD: u64 = 64;

/// No backoff until this many frames have been presented. The core it saves is
/// burned during play, while the startup freeze is a race during startup, so the
/// two need not touch. The backoff is probably not the freeze's cause, which
/// happens with this gate in place too (`docs/analysis/log-startup.md`).
pub(super) const BACKOFF_AFTER_PRESENTS: u64 = 120;

fn zero_timeout_coalesce_ns() -> u64 {
    static NS: OnceLock<u64> = std::sync::OnceLock::new();
    *NS.get_or_init(|| {
        std::env::var("CORDIAL_POLL_COALESCE_US")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(ZERO_TIMEOUT_COALESCE_US_DEFAULT)
            // `nanosleep` refuses a `tv_nsec` of a second or more, and does not sleep.
            .min(999_999)
            * 1_000
    })
}

// Event bits.
pub(super) const EVENT_INPUT: c_int = 1 << 0;

const EVENT_OUTPUT: c_int = 1 << 1;

const EVENT_ERROR: c_int = 1 << 2;

const EVENT_HANGUP: c_int = 1 << 3;

const EPOLLOUT: u32 = 0x004;

const EPOLLERR: u32 = 0x008;

const EPOLLHUP: u32 = 0x010;

const EPOLL_CTL_DEL: c_int = 2;

const EPOLL_CTL_MOD: c_int = 3;

fn epoll_to_looper_events(events: u32) -> c_int {
    let mut out = 0;
    if events & EPOLLIN != 0 {
        out |= EVENT_INPUT;
    }
    if events & EPOLLOUT != 0 {
        out |= EVENT_OUTPUT;
    }
    if events & EPOLLERR != 0 {
        out |= EVENT_ERROR;
    }
    if events & EPOLLHUP != 0 {
        out |= EVENT_HANGUP;
    }
    out
}

pub(super) extern "C" fn looper_prepare(_opts: c_int) -> *mut c_void {
    trace(format_args!("ALooper_prepare"));
    Looper::prepare().map_or(std::ptr::null_mut(), |l| l as *const Looper as *mut c_void)
}

extern "C" fn looper_for_thread() -> *mut c_void {
    trace(format_args!("ALooper_forThread"));
    Looper::for_thread().map_or(std::ptr::null_mut(), |l| l as *const Looper as *mut c_void)
}

pub(super) fn as_looper(p: *mut c_void) -> Option<&'static Looper> {
    // SAFETY: every pointer handed out came from a leaked Box that is never
    // freed, so a non-null one is always live.
    (!p.is_null()).then(|| unsafe { &*(p as *const Looper) })
}

extern "C" fn looper_acquire(looper: *mut c_void) {
    if let Some(l) = as_looper(looper) {
        l.refs.fetch_add(1, Ordering::Relaxed);
    }
}

extern "C" fn looper_release(looper: *mut c_void) {
    // Tracked but never acted on: the looper is leaked, because the thread may
    // still poll it.
    if let Some(l) = as_looper(looper) {
        l.refs.fetch_sub(1, Ordering::Relaxed);
    }
}

pub(super) extern "C" fn looper_add_fd(
    looper: *mut c_void,
    fd: c_int,
    ident: c_int,
    events: c_int,
    callback: Option<extern "C" fn(c_int, c_int, *mut c_void) -> c_int>,
    data: *mut c_void,
) -> c_int {
    // Always logged: once per registration, and "which descriptors does the
    // engine expect to hear from" is what a report of a starved or spinning loop
    // needs.
    tracing::debug!(
        target: "looper",
        "ALooper_addFd(fd={fd}, ident={ident}, events={events}, callback={})",
        if callback.is_some() { "yes" } else { "no" },
    );
    let Some(l) = as_looper(looper) else {
        return -1;
    };
    // A new descriptor resets the backoff.
    l.empty_zero_streak.store(0, Ordering::Relaxed);

    let mut epoll_events = 0;
    if events & EVENT_INPUT != 0 {
        epoll_events |= EPOLLIN;
    }
    if events & EVENT_OUTPUT != 0 {
        epoll_events |= EPOLLOUT;
    }

    let mut ev = EpollEvent { events: epoll_events, data: fd as u64 };
    // One that is there already is replaced, as on Android.
    // SAFETY: `l.epoll` is open, `fd` is the caller's, `ev` is live.
    if unsafe {
        epoll_ctl(l.epoll, EPOLL_CTL_MOD, fd, &mut ev) < 0 && epoll_ctl(l.epoll, EPOLL_CTL_ADD, fd, &mut ev) < 0
    } {
        return -1;
    }

    {
        let mut regs = l.registrations.borrow_mut();
        regs.retain(|r| r.fd != fd);
        regs.push(Registration {
            fd,
            // With a callback Android reports POLL_CALLBACK rather than the ident.
            ident: if callback.is_some() { POLL_CALLBACK } else { ident },
            callback,
            data,
        });
        publish_registrations(l, &regs);
    }
    1
}

pub(super) extern "C" fn looper_remove_fd(looper: *mut c_void, fd: c_int) -> c_int {
    let Some(l) = as_looper(looper) else {
        return -1;
    };
    // SAFETY: EPOLL_CTL_DEL ignores the event argument.
    unsafe { epoll_ctl(l.epoll, EPOLL_CTL_DEL, fd, std::ptr::null_mut()) };
    let mut regs = l.registrations.borrow_mut();
    let before = regs.len();
    regs.retain(|r| r.fd != fd);
    publish_registrations(l, &regs);
    if regs.len() < before {
        1
    } else {
        0
    }
}

pub(super) extern "C" fn looper_wake(looper: *mut c_void) {
    let Some(l) = as_looper(looper) else {
        return;
    };
    // Reset the backoff streak before the write, so the poll this wakes never
    // sleeps first.
    l.empty_zero_streak.store(0, Ordering::Relaxed);
    l.stats.wakes.fetch_add(1, Ordering::Relaxed);
    l.stats.last_wake_ms.store(clock_ms(), Ordering::Relaxed);
    let one: u64 = 1;
    // SAFETY: writing the eight bytes an eventfd requires to our own descriptor.
    unsafe { write(l.wake, &one as *const u64 as *const c_void, 8) };
}

/// `CORDIAL_LOOPER_BLOCK=1` restores the literal Android contract, a negative
/// timeout blocking for ever. It is the control for [`BLOCK_CEILING_MS`].
fn block_forever() -> bool {
    static ON: OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        let on = matches!(std::env::var("CORDIAL_LOOPER_BLOCK").as_deref(), Ok("1") | Ok("on"));
        if on {
            tracing::warn!(
                target: "looper",
                "CORDIAL_LOOPER_BLOCK=1: an infinite ALooper_pollOnce will sleep with no \
                 ceiling, as it did before 2026-08-23. If a wakeup is lost the window freezes for \
                 good rather than for one frame. This is the control, not a setting to run with."
            );
        }
        on
    })
}

/// Wait on `epfd` for up to `timeout_ns` via Linux 5.11+'s `epoll_pwait2`,
/// falling back to `nanosleep` + `epoll_wait(0)` on any error other than
/// `EINTR` (for example `ENOSYS` on older kernels or `EPERM` under seccomp).
/// Unlike `nanosleep`, `epoll_pwait2` wakes immediately on `ALooper_wake` or
/// any ready descriptor and collapses two syscalls into one.
pub(super) fn epoll_wait_backoff(epfd: c_int, events: &mut [EpollEvent], timeout_ns: u64) -> c_int {
    static UNSUPPORTED: AtomicBool = AtomicBool::new(false);

    let ts = Timespec { tv_sec: (timeout_ns / 1_000_000_000) as i64, tv_nsec: (timeout_ns % 1_000_000_000) as i64 };
    if !UNSUPPORTED.load(Ordering::Relaxed) {
        // SAFETY: `epfd` is an open epoll fd, `events` is a live buffer of
        // `events.len()` elements, `ts` is initialized, and a null sigmask with
        // kernel `sigset_t` size 8 is valid for `epoll_pwait2`.
        let rc = unsafe {
            libc::syscall(
                libc::SYS_epoll_pwait2,
                epfd as libc::c_long,
                events.as_mut_ptr(),
                events.len() as libc::c_long,
                &ts as *const Timespec,
                std::ptr::null::<c_void>(),
                8usize,
            )
        };
        if rc >= 0 {
            return rc as c_int;
        }
        if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
            return -1;
        }
        // Any other failure (ENOSYS on < 5.11, EPERM under seccomp, etc.)
        // falls back cleanly to nanosleep + epoll_wait(0).
        UNSUPPORTED.store(true, Ordering::Relaxed);
    }
    // SAFETY: fallback when `epoll_pwait2` is unavailable; `ts` and `events` are live.
    unsafe {
        nanosleep(&ts, std::ptr::null_mut());
        epoll_wait(epfd, events.as_mut_ptr(), events.len() as c_int, 0)
    }
}

pub(super) extern "C" fn looper_poll_once(
    timeout_millis: c_int,
    out_fd: *mut c_int,
    out_events: *mut c_int,
    out_data: *mut *mut c_void,
) -> c_int {
    let Some(l) = Looper::for_thread() else {
        trace(format_args!("ALooper_pollOnce on a thread with no looper"));
        return POLL_ERROR;
    };
    // Loopers are thread-local so there is a single writer; avoid LOCK XADD on every poll.
    l.stats.polls.store(l.stats.polls.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
    let instrumentation = census::on();
    if instrumentation {
        POLLS.fetch_add(1, Ordering::Relaxed);
    }
    let seat = instrumentation.then(census::slot).flatten();
    if let Some(s) = seat {
        census::bump(&s.calls);
        census::bump(match timeout_millis {
            t if t < 0 => &s.t_block,
            0 => &s.t_zero,
            1..=9 => &s.t_short,
            _ => &s.t_long,
        });
    } else if instrumentation {
        census::bump(&census::OVERFLOW);
    }

    // See `BLOCK_CEILING_MS`. The census above classifies the requested timeout,
    // not this one.
    let requested_block = timeout_millis < 0;
    let effective_timeout = if requested_block && !block_forever() { BLOCK_CEILING_MS } else { timeout_millis };

    // The idle backoff, only for the zero timeout the engine spins on. Making
    // each call cheaper does not help, since the loop free-runs
    // (`docs/analysis/startup-and-idle-cost.md`): once enough polls in a row are
    // empty, wait up to `backoff_ns` in `epoll_pwait2` so a wake or ready fd
    // returns immediately instead of sleeping through the full window.
    let backoff_ns = backoff_wait_ns(zero_timeout_coalesce_ns(), frame_pacing::engine_idle());
    let use_backoff = timeout_millis == 0
        && backoff_ns > 0
        && glcount::QUEUE_PRESENT.load(Ordering::Relaxed) >= BACKOFF_AFTER_PRESENTS
        && l.empty_zero_streak.load(Ordering::Relaxed) >= IDLE_SPIN_THRESHOLD;
    if use_backoff {
        POLLS_COALESCED.fetch_add(1, Ordering::Relaxed);
    }

    let mut events = [EpollEvent { events: 0, data: 0 }; 16];
    // Time one call in 1024: two clock reads cost about as much as the syscall.
    // Skip samples during idle backoff so `epoll_wait~ns` does not count sleep time.
    let timed = !use_backoff && seat.is_some_and(|s| s.calls.load(Ordering::Relaxed) % 1024 == 0);
    let t0 = timed.then(std::time::Instant::now);
    let n = if use_backoff {
        epoll_wait_backoff(l.epoll, &mut events, backoff_ns)
    } else {
        // SAFETY: `events` is a live array of the length passed.
        unsafe { epoll_wait(l.epoll, events.as_mut_ptr(), events.len() as c_int, effective_timeout) }
    };
    if let (Some(s), Some(t0)) = (seat, t0) {
        s.ns.store(s.ns.load(Ordering::Relaxed) + t0.elapsed().as_nanos() as u64, Ordering::Relaxed);
        census::bump(&s.ns_samples);
    }
    if n < 0 {
        // Android answers an interrupted wait as a wake, not an error. It
        // matters since `freeze_watch` signals this thread to read its stack.
        if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
            return POLL_WAKE;
        }
        return POLL_ERROR;
    }
    // Count empty zero-timeout polls for the backoff; anything ready resets it.
    if timeout_millis == 0 {
        if n == 0 {
            if l.empty_zero_streak.load(Ordering::Relaxed) < IDLE_SPIN_THRESHOLD {
                l.empty_zero_streak.fetch_add(1, Ordering::Relaxed);
            }
        } else {
            l.empty_zero_streak.store(0, Ordering::Relaxed);
        }
    }
    if n > 0 {
        l.stats.events.store(l.stats.events.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
        l.stats.last_event_ms.store(clock_ms(), Ordering::Relaxed);
    }
    if n == 0 {
        if let Some(s) = seat {
            census::bump(&s.r_empty);
        }
        if requested_block {
            BLOCK_EXPIRED.fetch_add(1, Ordering::Relaxed);
        }
        // `POLL_TIMEOUT` even for a -1 timeout: `POLL_WAKE` would claim a wake
        // nobody performed and send the caller looking for work.
        return POLL_TIMEOUT;
    }

    for ev in events.iter().take(n as usize) {
        let fd = ev.data as c_int;

        if fd == l.wake {
            let mut sink = 0u64;
            // SAFETY: draining the eight bytes written by looper_wake.
            unsafe { read(l.wake, &mut sink as *mut u64 as *mut c_void, 8) };
            if let Some(s) = seat {
                census::bump(&s.r_wake);
            }
            return POLL_WAKE;
        }

        let (ident, callback, data) = {
            let regs = l.registrations.borrow();
            match regs.iter().find(|r| r.fd == fd) {
                Some(r) => (r.ident, r.callback, r.data),
                None => {
                    if let Some(s) = seat {
                        census::bump(&s.r_unclaimed);
                        s.last_unclaimed_fd.store(fd as u64, Ordering::Relaxed);
                    }
                    continue;
                }
            }
        };
        let looper_events = epoll_to_looper_events(ev.events);

        if let Some(cb) = callback {
            // The registration is not borrowed across this call: a callback may
            // add or remove descriptors.
            if cb(fd, looper_events, data) == 0 {
                looper_remove_fd(l as *const Looper as *mut c_void, fd);
            }
            if let Some(s) = seat {
                census::bump(&s.r_callback);
            }
            return POLL_CALLBACK;
        }

        if !out_fd.is_null() {
            // SAFETY: caller-provided out-parameters, checked for null.
            unsafe { *out_fd = fd };
        }
        if !out_events.is_null() {
            // SAFETY: as above.
            unsafe { *out_events = looper_events };
        }
        if !out_data.is_null() {
            // SAFETY: as above.
            unsafe { *out_data = data };
        }
        if let Some(s) = seat {
            census::bump(&s.r_ident);
        }
        return ident;
    }

    POLL_TIMEOUT
}

pub fn overrides() -> Vec<(&'static str, *mut c_void)> {
    macro_rules! f {
        ($name:literal, $fn:expr) => {
            ($name, $fn as *const () as *mut c_void)
        };
    }
    vec![
        f!("ALooper_prepare", looper_prepare),
        f!("ALooper_forThread", looper_for_thread),
        f!("ALooper_acquire", looper_acquire),
        f!("ALooper_release", looper_release),
        f!("ALooper_addFd", looper_add_fd),
        f!("ALooper_removeFd", looper_remove_fd),
        f!("ALooper_pollOnce", looper_poll_once),
        f!("ALooper_wake", looper_wake),
    ]
}
