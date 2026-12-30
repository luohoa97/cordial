//! `ALooper_*`: the per-thread event loop the engine polls.
//!
//! `GameActivity`'s native side dispatches input, lifecycle and registered
//! descriptors from `ALooper_pollOnce`. It cannot be faked: a stub that returns
//! at once makes the engine's main loop spin, and one that never returns hangs
//! it. Android builds it on epoll and an eventfd, and so does this.

use std::cell::RefCell;
use std::ffi::{c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};

/// Calls to `pollOnce`, counted only under `CORDIAL_INSTR`.
pub static POLLS: AtomicU64 = AtomicU64::new(0);

/// [`POLLS`], or `None` when nothing was counting: a zero nobody measured must
/// not be printed as one.
pub fn polls_counted() -> Option<u64> {
    census::on().then(|| POLLS.load(Ordering::Relaxed))
}

/// Set when Cordial itself asked for a join (`--join-url`, the shell's Play
/// button), so the join watchdog has something to wait for. A join started
/// inside the app shell is invisible here.
pub static JOIN_REQUESTED: AtomicBool = AtomicBool::new(false);

/// Record that a join was asked for. Called once, before the pump starts.
pub fn note_join_requested() {
    JOIN_REQUESTED.store(true, Ordering::Relaxed);
}

/// How long a Cordial-initiated join may take before it is reported. A server
/// has to be allocated and the place downloaded, so it is generous: a watchdog
/// that cries early gets ignored. `CORDIAL_JOIN_TIMEOUT` overrides it, in
/// seconds.
fn join_timeout() -> std::time::Duration {
    static SECS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    std::time::Duration::from_secs(*SECS.get_or_init(|| {
        std::env::var("CORDIAL_JOIN_TIMEOUT").ok().and_then(|v| v.parse().ok()).filter(|v| *v > 0).unwrap_or(60)
    }))
}

/// The longest an "infinite" `pollOnce` actually sleeps. Honouring -1 literally
/// let a lost wakeup freeze a client for good in `epoll_wait(-1)`; the ceiling
/// turns that into one late frame. 50 ms matches `pump`'s own cadence.
const BLOCK_CEILING_MS: c_int = 50;

/// Infinite waits that hit `BLOCK_CEILING_MS`. Not a fault count: an idle looper
/// expires here every 50 ms, so compare it against a control.
pub static BLOCK_EXPIRED: AtomicU64 = AtomicU64::new(0);

/// Who is polling, with what timeout, and what `epoll_wait` hands back. A global
/// count cannot tell the engine's own zero-timeout loop from a descriptor of
/// ours that stays ready and is never drained.
///
/// Each slot has one writer, so counters are plain loads and stores: a locked
/// increment at ten million calls a second would measure the instrument.
mod census {
    use super::{AtomicU64, Ordering};

    /// Room for every thread seen polling; `OVERFLOW` counts calls that found
    /// no slot.
    const SLOTS: usize = 24;

    #[repr(align(64))]
    pub struct Slot {
        /// 0 means free. Claimed once, by CAS, by the thread it belongs to.
        pub tid: AtomicU64,
        pub calls: AtomicU64,
        /// Requested timeout, bucketed: negative (block), zero (do not wait),
        /// 1..=9 ms, 10 ms and over.
        pub t_block: AtomicU64,
        pub t_zero: AtomicU64,
        pub t_short: AtomicU64,
        pub t_long: AtomicU64,
        /// `epoll_wait` reported nothing ready.
        pub r_empty: AtomicU64,
        pub r_wake: AtomicU64,
        pub r_callback: AtomicU64,
        pub r_ident: AtomicU64,
        /// A ready descriptor that no registration claims. It is level triggered and
        /// nothing reads it, so this is what would prove a spin is ours.
        pub r_unclaimed: AtomicU64,
        pub last_unclaimed_fd: AtomicU64,
        /// Nanoseconds inside `epoll_wait`, sampled every 1024th call so the clock
        /// reads do not dominate.
        pub ns: AtomicU64,
        pub ns_samples: AtomicU64,
        /// What the last report saw, so the pump can print a rate.
        pub prev_calls: AtomicU64,
    }

    impl Slot {
        const fn new() -> Slot {
            const Z: AtomicU64 = AtomicU64::new(0);
            Slot {
                tid: Z,
                calls: Z,
                t_block: Z,
                t_zero: Z,
                t_short: Z,
                t_long: Z,
                r_empty: Z,
                r_wake: Z,
                r_callback: Z,
                r_ident: Z,
                r_unclaimed: Z,
                last_unclaimed_fd: Z,
                ns: Z,
                ns_samples: Z,
                prev_calls: Z,
            }
        }
    }

    #[allow(clippy::declare_interior_mutable_const)]
    const FREE: Slot = Slot::new();
    pub static SLOTS_TABLE: [Slot; SLOTS] = [FREE; SLOTS];
    pub static OVERFLOW: AtomicU64 = AtomicU64::new(0);

    /// One writer per counter, so a separate load and store is enough.
    #[inline(always)]
    pub fn bump(c: &AtomicU64) {
        c.store(c.load(Ordering::Relaxed).wrapping_add(1), Ordering::Relaxed);
    }

    thread_local! {
        /// `usize::MAX` until this thread has looked for a slot.
        static MINE: std::cell::Cell<usize> = const { std::cell::Cell::new(usize::MAX) };
    }

    /// This thread's slot, claiming one on first use. `None` once the table is
    /// full, which `OVERFLOW` then records.
    pub fn slot() -> Option<&'static Slot> {
        let idx = MINE.with(|m| {
            let cached = m.get();
            if cached != usize::MAX {
                return cached;
            }
            let tid = crate::ffi_util::gettid() as u64;
            for (i, s) in SLOTS_TABLE.iter().enumerate() {
                if s.tid.compare_exchange(0, tid, Ordering::AcqRel, Ordering::Relaxed).is_ok() {
                    m.set(i);
                    return i;
                }
            }
            m.set(SLOTS);
            SLOTS
        });
        SLOTS_TABLE.get(idx)
    }

    /// Whether to account at all. Read once; when off, `pollOnce` pays a
    /// relaxed load and nothing else.
    pub fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("CORDIAL_INSTR").is_some())
    }

    /// One line per polling thread, rates since the previous call.
    pub fn report(dt: f64) -> String {
        let mut out = String::new();
        for s in SLOTS_TABLE.iter() {
            let tid = s.tid.load(Ordering::Relaxed);
            let calls = s.calls.load(Ordering::Relaxed);
            if tid == 0 || calls == 0 {
                continue;
            }
            let prev = s.prev_calls.swap(calls, Ordering::Relaxed);
            let rate = (calls - prev) as f64 / dt;
            let samples = s.ns_samples.load(Ordering::Relaxed).max(1);
            let name = std::fs::read_to_string(format!("/proc/self/task/{tid}/comm")).unwrap_or_default();
            out.push_str(&format!(
                "poll tid={tid} ({}) {rate:.0}/s timeout[block={} zero={} 1-9={} 10+={}] \
                 ret[empty={} wake={} cb={} ident={} unclaimed={} lastfd={}] epoll_wait~{}ns\n",
                name.trim(),
                s.t_block.load(Ordering::Relaxed),
                s.t_zero.load(Ordering::Relaxed),
                s.t_short.load(Ordering::Relaxed),
                s.t_long.load(Ordering::Relaxed),
                s.r_empty.load(Ordering::Relaxed),
                s.r_wake.load(Ordering::Relaxed),
                s.r_callback.load(Ordering::Relaxed),
                s.r_ident.load(Ordering::Relaxed),
                s.r_unclaimed.load(Ordering::Relaxed),
                s.last_unclaimed_fd.load(Ordering::Relaxed) as i64,
                s.ns.load(Ordering::Relaxed) / samples,
            ));
        }
        let over = OVERFLOW.load(Ordering::Relaxed);
        if over != 0 {
            out.push_str(&format!("poll census table full; {over} calls unattributed\n"));
        }
        out
    }
}

// Return values from android/looper.h.
pub const POLL_WAKE: c_int = -1;
pub const POLL_CALLBACK: c_int = -2;
pub const POLL_TIMEOUT: c_int = -3;
pub const POLL_ERROR: c_int = -4;

/// Microseconds an idle zero-timeout poll sleeps before looking again. The
/// engine calls `ALooper_pollOnce(0)` in a tight loop that otherwise costs a
/// whole core (`docs/analysis/startup-and-idle-cost.md`). It must still look,
/// because this looper carries the Wayland connection and input descriptors.
/// 250 is a thirtieth of a 120 fps frame and caps the syscalls at 4000 a
/// second. `CORDIAL_POLL_COALESCE_US=0` turns it off, which is the control.
const ZERO_TIMEOUT_COALESCE_US_DEFAULT: u64 = 250;

/// Empty zero-timeout polls in a row before the loop counts as idle: high enough
/// never to slow a burst during a frame, low enough to catch a spin within a
/// fraction of a millisecond.
const IDLE_SPIN_THRESHOLD: u64 = 64;

/// No backoff until this many frames have been presented. The core it saves is
/// burned during play, while the startup freeze is a race during startup, so the
/// two need not touch. The backoff is probably not the freeze's cause, which
/// went on happening with this gate in place (`docs/analysis/log-startup.md`).
const BACKOFF_AFTER_PRESENTS: u64 = 120;

#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

unsafe extern "C" {
    fn nanosleep(req: *const Timespec, rem: *mut Timespec) -> c_int;
}

fn zero_timeout_coalesce_ns() -> u64 {
    static NS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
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

/// Zero-timeout polls that slept first.
pub static POLLS_COALESCED: AtomicU64 = AtomicU64::new(0);

// Event bits.
const EVENT_INPUT: c_int = 1 << 0;
const EVENT_OUTPUT: c_int = 1 << 1;
const EVENT_ERROR: c_int = 1 << 2;
const EVENT_HANGUP: c_int = 1 << 3;

const EPOLLIN: u32 = 0x001;
const EPOLLOUT: u32 = 0x004;
const EPOLLERR: u32 = 0x008;
const EPOLLHUP: u32 = 0x010;
const EPOLL_CTL_ADD: c_int = 1;
const EPOLL_CTL_DEL: c_int = 2;
const EPOLL_CTL_MOD: c_int = 3;

/// glibc packs `struct epoll_event` on x86_64 only. Packing it everywhere
/// compiles and links, but on aarch64 (16 bytes, `data` at offset 8) every
/// event then decodes from garbage while `epoll_wait` still reports success.
#[cfg_attr(target_arch = "x86_64", repr(C, packed))]
#[cfg_attr(not(target_arch = "x86_64"), repr(C))]
#[derive(Clone, Copy)]
struct EpollEvent {
    events: u32,
    data: u64,
}

unsafe extern "C" {
    fn epoll_create1(flags: c_int) -> c_int;
    fn epoll_ctl(epfd: c_int, op: c_int, fd: c_int, event: *mut EpollEvent) -> c_int;
    fn epoll_wait(epfd: c_int, events: *mut EpollEvent, maxevents: c_int, timeout: c_int) -> c_int;
    fn eventfd(initval: u32, flags: c_int) -> c_int;
    fn close(fd: c_int) -> c_int;
    fn read(fd: c_int, buf: *mut c_void, count: usize) -> isize;
    fn write(fd: c_int, buf: *const c_void, count: usize) -> isize;
}

/// A registered descriptor. `ident` is what `pollOnce` reports for it; a
/// registration with a callback uses `POLL_CALLBACK` instead and Android runs
/// the callback itself.
struct Registration {
    fd: c_int,
    ident: c_int,
    callback: Option<extern "C" fn(c_int, c_int, *mut c_void) -> c_int>,
    data: *mut c_void,
}

/// What to try when the engine stops presenting during startup, installed by
/// whoever holds the library handle. See [`RECOVERY_MAX_PRESENTS`].
pub static STARTUP_RECOVERY: OnceLock<Box<dyn Fn() -> Result<(), String> + Send + Sync>> = OnceLock::new();

/// `CORDIAL_STARTUP_RETRY=1` re-drives the app bridge when the engine stops
/// during startup. Off, and it must stay off: on a frozen client
/// `nativeAppBridgeStartLuaAppDM` never returns, so the pump thread hangs too,
/// which is worse than the freeze (`docs/analysis/log-startup.md`).
fn startup_retry_enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| matches!(std::env::var("CORDIAL_STARTUP_RETRY").as_deref(), Ok("1") | Ok("on")))
}

/// The most frames a client may have drawn and still count as stuck in startup.
/// A frozen one presents 0 to 5 and a started one passes 300 within seconds. The
/// margin matters because a minimised window also stops presenting, and
/// re-driving the app bridge under a healthy client would be far worse.
const RECOVERY_MAX_PRESENTS: u64 = 60;

/// Per-looper counters, separate from the looper so the control socket's thread
/// can read them: a backtrace shows `epoll_wait` both for a looper nobody will
/// wake and for one idle between events. No borrow of the looper's `RefCell`.
pub struct LooperStats {
    /// The thread this looper was created on. Loopers are per-thread, so this
    /// names the owner for good.
    pub tid: i64,
    /// Descriptors registered. Zero means only `ALooper_wake` can make the poll
    /// return.
    pub registered: AtomicUsize,
    /// `fd:ident:cb` per registration, so the census can name a spinning
    /// descriptor. Rendered on each add, which avoids a second lock order between
    /// the registry and the census.
    pub registered_detail: Mutex<String>,
    pub polls: AtomicU64,
    /// Polls that came back with something. Against `polls` this shows how idle
    /// the looper is; the time since the last one, whether it is stuck.
    pub events: AtomicU64,
    pub wakes: AtomicU64,
    /// Milliseconds since the process's looper clock started, at the last poll
    /// that returned something and at the last wake.
    pub last_event_ms: AtomicU64,
    pub last_wake_ms: AtomicU64,
}

/// Every looper made, for the control socket. Loopers are leaked, so the
/// references stay valid; only the statistics are shared.
pub static LOOPERS: Mutex<Vec<&'static LooperStats>> = Mutex::new(Vec::new());

/// Milliseconds since the first looper was created. Started lazily so a run
/// that never makes one pays nothing.
pub fn clock_ms() -> u64 {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    START.get_or_init(std::time::Instant::now).elapsed().as_millis() as u64
}

pub struct Looper {
    stats: &'static LooperStats,
    epoll: c_int,
    /// Written to by `ALooper_wake`, so a blocked `pollOnce` returns promptly.
    wake: c_int,
    registrations: RefCell<Vec<Registration>>,
    refs: AtomicUsize,
    /// Empty zero-timeout polls in a row, which drives the idle backoff (see
    /// [`ZERO_TIMEOUT_COALESCE_US_DEFAULT`]). Atomic because `ALooper_wake`
    /// resets it from other threads.
    empty_zero_streak: AtomicU64,
}

thread_local! {
    /// Per-thread, as `ALooper_forThread` requires. Leaked on first use: the
    /// engine holds the pointer for the thread's lifetime.
    static LOOPER: RefCell<Option<&'static Looper>> = const { RefCell::new(None) };
}

impl Looper {
    fn new() -> Option<&'static Looper> {
        // SAFETY: plain syscall wrappers with no pointer arguments.
        let (epoll, wake) = unsafe { (epoll_create1(0), eventfd(0, 0)) };
        if epoll < 0 || wake < 0 {
            for fd in [epoll, wake].into_iter().filter(|&fd| fd >= 0) {
                // SAFETY: opened just above and handed to nobody.
                unsafe { close(fd) };
            }
            return None;
        }
        // The owning thread, so a `loopers` reading joins onto a backtrace.
        let tid = i64::from(crate::ffi_util::gettid());
        let stats: &'static LooperStats = Box::leak(Box::new(LooperStats {
            tid,
            registered: AtomicUsize::new(0),
            registered_detail: Mutex::new(String::new()),
            polls: AtomicU64::new(0),
            events: AtomicU64::new(0),
            wakes: AtomicU64::new(0),
            last_event_ms: AtomicU64::new(clock_ms()),
            last_wake_ms: AtomicU64::new(0),
        }));
        LOOPERS.lock().unwrap_or_else(|e| e.into_inner()).push(stats);
        let looper = Box::leak(Box::new(Looper {
            stats,
            epoll,
            wake,
            registrations: RefCell::new(Vec::new()),
            refs: AtomicUsize::new(1),
            empty_zero_streak: AtomicU64::new(0),
        }));

        let mut ev = EpollEvent { events: EPOLLIN, data: looper.wake as u64 };
        // SAFETY: `epoll` and `wake` are open descriptors; `ev` is live.
        unsafe { epoll_ctl(looper.epoll, EPOLL_CTL_ADD, looper.wake, &mut ev) };
        Some(looper)
    }

    fn for_thread() -> Option<&'static Looper> {
        LOOPER.with(|l| *l.borrow())
    }

    fn prepare() -> Option<&'static Looper> {
        LOOPER.with(|slot| {
            let mut slot = slot.borrow_mut();
            if slot.is_none() {
                *slot = Looper::new();
            }
            *slot
        })
    }
}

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

/// Give the calling thread a looper, as Android's framework does on the UI
/// thread: AGDK's `initializeNativeCode` silently returns a zero handle when
/// `ALooper_forThread` is null. `forThread` does not create one on demand, which
/// would hide a real missing looper elsewhere.
pub fn prepare_for_current_thread() -> bool {
    Looper::prepare().is_some()
}

/// Set by the `SIGTERM`/`SIGINT` handler, and all it may touch. The pump notices
/// within one iteration and leaves the way a closed window does.
static SIGNALLED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

const SIGINT: c_int = 2;
const SIGTERM: c_int = 15;

unsafe extern "C" {
    fn signal(signum: c_int, handler: usize) -> usize;
    #[link_name = "_exit"]
    fn libc_exit(status: c_int) -> !;
}

/// Ask to shut down at the next iteration. A second signal does not wait:
/// teardown calls into the engine and may hang, and a second Ctrl-C should end
/// the process. `_exit` is async-signal-safe.
extern "C" fn on_terminating_signal(_sig: c_int) {
    if SIGNALLED.swap(true, Ordering::Relaxed) {
        // SAFETY: `_exit` is async-signal-safe, and the polite path was already
        // tried on the first signal.
        unsafe { libc_exit(1) };
    }
}

/// Make `SIGTERM` and `SIGINT` end the run as closing the window does, so a
/// killed session still runs the engine's shutdown: Roblox has storage open.
fn install_signal_handlers() {
    // SAFETY: a plain `extern "C" fn(c_int)` handler that touches one atomic
    // and, at worst, calls `_exit`.
    unsafe {
        signal(SIGTERM, on_terminating_signal as *const () as usize);
        signal(SIGINT, on_terminating_signal as *const () as usize);
    }
}

/// Why the run should end early, if anything asked. `--run` expiring is the
/// loop's own condition.
fn asked_to_stop() -> Option<&'static str> {
    if SIGNALLED.load(Ordering::Relaxed) {
        return Some("a terminating signal");
    }
    // `CORDIAL_NO_CLOSE_EXIT=1` is the control for closing the window. It does
    // not cover the signals above: a control that also disables `kill` is a
    // trap.
    if !no_close_exit() && super::window_closed() {
        return Some("the window closing");
    }
    // Not behind `no_close_exit` either, for the same reason.
    if QUIT_REQUESTED.load(std::sync::atomic::Ordering::Acquire) {
        return Some("something asking the pump to stop");
    }
    None
}

/// Ask the pump to stop, from anywhere, on any backend. Not behind
/// `CORDIAL_NO_CLOSE_EXIT`, and not `process::exit`, which would drop the
/// engine's cookie jar and storage mid-write.
pub fn request_quit() {
    QUIT_REQUESTED.store(true, std::sync::atomic::Ordering::Release);
}

static QUIT_REQUESTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn no_close_exit() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("CORDIAL_NO_CLOSE_EXIT").is_some())
}

/// Pump this thread's looper, as Android's UI thread does. AGDK registers its
/// command and input pipes on the looper of the thread that called
/// `initializeNativeCode`; without polling, "window ready" is never delivered
/// and the engine never draws.
///
/// With `game_activity_handle`, each iteration also drains host input without
/// blocking. `None` is for callers that never bring AGDK up
/// (`CORDIAL_SKIP_AGDK`).
pub fn pump(duration: std::time::Duration, game_activity_handle: Option<i64>) {
    install_signal_handlers();
    // `--run 0` means no deadline: until the window closes or a signal arrives.
    let deadline = (!duration.is_zero()).then(|| std::time::Instant::now() + duration);

    // Watch the display connection too, so input ends the wait at once instead
    // of waiting out up to 50 ms. The timeout stays so the loop notices
    // `deadline`; `pump_poll_timeout_ms` shortens it.
    let watching = game_activity_handle.is_some() && super::connection_fd().is_some_and(watch_input_fd);
    if watching {
        if let Some(l) = Looper::for_thread() {
            INPUT_PUMP_WAKE_FD.store(l.wake, Ordering::Release);
        }
    }
    // The X11 editor has its own connection, read by GTK, so watch that as well.
    if watching {
        if let Some(fd) = super::x11_text::connection_fd() {
            let _ = watch_input_fd(fd);
        }
    }
    // And GTK's main context, where every message from a web page's process
    // lands. Only on Wayland, where each turn below iterates it: watched and not
    // iterated, it would stay readable and spin. X11 has no web windows.
    if watching && super::backend_is_wayland() && !watch_glib_wakeups(&gtk4::glib::MainContext::default()) {
        tracing::debug!(target: "looper", "GLib's wakeup descriptor was not found; web pages will wait on the poll timeout");
    }

    // Measurement instrumentation, off unless `CORDIAL_INSTR` is set.
    let instr = std::env::var_os("CORDIAL_INSTR").is_some();
    let start = std::time::Instant::now();
    let mut tick = start;
    let (mut p0, mut q0, mut i0) = (0u64, 0u64, 0u64);
    let mut throttle = ThrottleWatch::default();
    let mut iters: u64 = 0;
    // `CORDIAL_SCRIPT=60:fullscreen,90:windowed,120:motion-off`: a timeline, run
    // only under `CORDIAL_INSTR`, of things a human would otherwise do by hand.
    // Nothing in it injects input at the compositor.
    let mut script: Vec<(f64, String)> = std::env::var("CORDIAL_SCRIPT")
        .unwrap_or_default()
        .split(',')
        .filter_map(|s| s.split_once(':'))
        .filter_map(|(t, a)| Some((t.trim().parse().ok()?, a.trim().to_string())))
        .collect();
    script.reverse();
    // Stall detection state; see the block that uses it, below.
    let mut stall_presents: u64 = 0;
    let mut stall_since = std::time::Instant::now();
    // The periodic health line's own bookkeeping. See where it prints.
    let mut heartbeat_at = std::time::Instant::now();
    let mut heartbeat_presents: u64 = 0;
    let mut recovery_tried = false;
    let join_watch = JOIN_REQUESTED.load(Ordering::Relaxed);
    // Hovers owed to the engine after each game loads; see `NewGameSeed` (#29).
    let mut game_seed = super::input::NewGameSeed::new();
    let join_started = std::time::Instant::now();
    let mut join_reported = false;
    // Last focus state sent to the engine. Starts `Some(true)` because
    // `cordial_game_activity_start` already sent
    // `onWindowFocusChangedNative(true)`.
    let mut focus_reported: Option<bool> = Some(true);
    // Latched by the `redraw` script action and sent below, where the AGDK
    // handle is.
    let mut redraw_requested = false;
    let mut focus_override: Option<bool> = None;
    // The same override for visibility.
    let mut visible_override: Option<bool> = None;
    // Re-read each tick, since the shell can change it while the client runs
    // (ADR-044). `CORDIAL_THROTTLE=off` is the control for what the gate saves.
    let mut policy = super::input::throttle_policy();
    let mut motion = false;
    // `touch-*` and `look-*` drive the two halves of `motion-on` separately, to
    // find which one the idle throttle watches.
    let mut motion_touch = false;
    let mut motion_look = false;
    let mut motion_ping = false;
    // Down-time of the key held by `key-on`/`keyrepeat-on`, so `-off` reports it.
    let mut key_down_ms: Option<i64> = None;
    // `keyrepeat-on` resends that key every tick.
    let mut keyrepeat = false;

    // Subscribe to the engine's `setClipboardText`. Here because the message bus
    // only exists once the app bridge has started; the GL probe also pumps and
    // has none.
    if game_activity_handle.is_some() {
        super::clipboard::arm();
    }

    let freeze_watch = super::freeze_watch::start(game_activity_handle.is_some());
    while deadline.is_none_or(|d| std::time::Instant::now() < d) {
        if let Some(why) = asked_to_stop() {
            tracing::info!(target: "looper", "ending the run: {why}");
            break;
        }
        iters += 1;
        super::freeze_watch::pump_tick();
        // Each JNI call below creates local references that nothing else frees,
        // so without this frame the process grows with every mouse move.
        let _locals = cordial_linker_sys::jni::local_frame();
        if instr {
            let t = start.elapsed().as_secs_f64();
            while script.last().is_some_and(|(at, _)| t >= *at) {
                let (_, action) = script.pop().expect("just peeked");
                tracing::info!(target: "instr", "t={t:5.1}s script: {action}");
                match action.as_str() {
                    "fullscreen" => super::backend_set_fullscreen(true),
                    "windowed" => super::backend_set_fullscreen(false),
                    // Asks GTK about Cordial's own window: clicking the real
                    // control would mean injecting into the developer's session.
                    "minimise" => super::wayland::instr_set_minimised(true),
                    "unminimise" => super::wayland::instr_set_minimised(false),
                    "visible-off" => visible_override = Some(false),
                    "visible-on" => visible_override = Some(true),
                    "visible-real" => visible_override = None,
                    // One `onSurfaceRedrawNeededNative`, which nothing else
                    // sends at cold start (mocktail's bring-up does,
                    // `src/legacy/legacy_runtime.cc`, Apache-2.0, read there and
                    // not copied). Aimed at the freeze where presents stop at 1.
                    // A script action because the timing matters: too early and
                    // there is no renderer, too late and it has wedged.
                    "redraw" => redraw_requested = true,
                    "focus-off" => focus_override = Some(false),
                    "focus-on" => focus_override = Some(true),
                    "focus-real" => focus_override = None,
                    "motion-on" => motion = true,
                    "motion-off" => motion = false,
                    "touch-on" => motion_touch = true,
                    "touch-off" => motion_touch = false,
                    "look-on" => motion_look = true,
                    "look-off" => motion_look = false,
                    // `pass_mouse_move` every tick at a fixed position, so deltas
                    // are zero: does the idle throttle need the camera to move,
                    // or only the call to keep landing?
                    "ping-on" => motion_ping = true,
                    "ping-off" => motion_ping = false,
                    // One down (or up) event, as Wayland delivers a held key
                    // today: does the throttle need a stream of input, or is a
                    // held key enough? evdev 17 / AKEYCODE 51 is W.
                    "key-on" => {
                        if let Some(handle) = game_activity_handle {
                            let ms = (t * 1000.0) as i64;
                            super::input::deliver_key(handle, true, 51, 17, 0, 0, 'w' as i32, ms, ms);
                            super::input::pass_key_event(true, 17, 0);
                            key_down_ms = Some(ms);
                        }
                    }
                    "key-off" => {
                        if let Some(handle) = game_activity_handle {
                            let ms = (t * 1000.0) as i64;
                            let down_ms = key_down_ms.take().unwrap_or(ms);
                            super::input::deliver_key(handle, false, 51, 17, 0, 0, 'w' as i32, ms, down_ms);
                            super::input::pass_key_event(false, 17, 0);
                        }
                    }
                    // A probe, not real key repeat: a down event every tick, to
                    // see whether any live key signal holds the throttle off or
                    // only pointer events do.
                    "keyrepeat-on" => {
                        key_down_ms = Some((t * 1000.0) as i64);
                        keyrepeat = true;
                    }
                    "keyrepeat-off" => {
                        keyrepeat = false;
                        if let (Some(handle), Some(down_ms)) = (game_activity_handle, key_down_ms.take()) {
                            let ms = (t * 1000.0) as i64;
                            super::input::deliver_key(handle, false, 51, 17, 0, 0, 'w' as i32, ms, down_ms);
                            super::input::pass_key_event(false, 17, 0);
                        }
                    }
                    // The close button without a button.
                    // `CORDIAL_NO_CLOSE_EXIT=1` should make it a no-op.
                    "close" => super::backend_close_window(),
                    // Hold only this thread, which is the freeze `freeze_watch`
                    // describes. SIGSTOP would stop the watcher too.
                    _ if action.starts_with("block:") => {
                        let secs = action["block:".len()..].parse().unwrap_or(0);
                        std::thread::sleep(std::time::Duration::from_secs(secs));
                    }
                    // A click and a keystroke through Cordial's own input path
                    // (see `input::script_click`). Coordinates are `640x382`: a
                    // comma separates timeline entries, so `click:640,382`
                    // silently clicks at (640, 0).
                    _ if action.starts_with("click:") => {
                        if let Some(handle) = game_activity_handle {
                            let mut it = action["click:".len()..].split(&[',', 'x'][..]);
                            let x: f32 = it.next().and_then(|v| v.trim().parse().ok()).unwrap_or(0.0);
                            let y: f32 = it.next().and_then(|v| v.trim().parse().ok()).unwrap_or(0.0);
                            super::input::script_click(handle, x, y, (t * 1000.0) as i64);
                        }
                    }
                    _ if action.starts_with("type:") => {
                        if let Some(handle) = game_activity_handle {
                            let text = &action["type:".len()..];
                            let n = super::input::script_type(handle, text, (t * 1000.0) as i64);
                            tracing::info!(target: "instr", "typed {n}/{} characters into a focused box", text.chars().count());
                        }
                    }
                    // `paste` and `copy:text`, the two halves of the clipboard
                    // bridge. See `super::clipboard`, and what `publish_probe`
                    // does not establish.
                    "paste" => {
                        if let Some(handle) = game_activity_handle {
                            match super::clipboard::paste_into_engine(handle) {
                                Ok(0) => tracing::info!(target: "instr", "paste: no box has focus"),
                                Ok(n) => tracing::info!(target: "instr", "pasted {n} characters into a focused box"),
                                Err(e) => tracing::info!(target: "instr", "paste failed: {e}"),
                            }
                        }
                    }
                    _ if action.starts_with("copy:") => {
                        match super::clipboard::publish_probe(&action["copy:".len()..]) {
                            Ok(()) => tracing::info!(target: "instr", "published a setClipboardText on the bus"),
                            Err(e) => tracing::info!(target: "instr", "publishing setClipboardText failed: {e}"),
                        }
                    }
                    other => tracing::info!(target: "instr", "unknown script action {other}"),
                }
            }
            if motion {
                // Wiggle the pointer through Cordial's own input path, never the
                // compositor (`docs/analysis/working-notes.md`).
                if let Some(handle) = game_activity_handle {
                    let (x, y) = (640.0 + 100.0 * (t as f32).sin(), 360.0 + 100.0 * (t as f32).cos());
                    let ms = (t * 1000.0) as i64;
                    super::input::deliver_mouse(handle, super::input::ACTION_HOVER_MOVE, x, y, 0, 0, ms, 0);
                    super::input::pass_mouse_move(x, y);
                }
            }
            if motion_touch {
                if let Some(handle) = game_activity_handle {
                    let (x, y) = (640.0 + 100.0 * (t as f32).sin(), 360.0 + 100.0 * (t as f32).cos());
                    let ms = (t * 1000.0) as i64;
                    super::input::deliver_mouse(handle, super::input::ACTION_HOVER_MOVE, x, y, 0, 0, ms, 0);
                }
            }
            if motion_look && game_activity_handle.is_some() {
                let (x, y) = (640.0 + 100.0 * (t as f32).sin(), 360.0 + 100.0 * (t as f32).cos());
                super::input::pass_mouse_move(x, y);
            }
            if motion_ping {
                // `pass_mouse_move`, not `_delta`, so Cordial's last position
                // stays what the engine was told.
                if game_activity_handle.is_some() {
                    super::input::pass_mouse_move(640.0, 360.0);
                }
            }
            if keyrepeat {
                // `repeat_count` rising at 33 ms steps: the shape of a repeat,
                // not a claim about the real cadence.
                if let (Some(handle), Some(down_ms)) = (game_activity_handle, key_down_ms) {
                    let ms = (t * 1000.0) as i64;
                    let repeat = ((ms - down_ms) / 33).max(0) as i32;
                    super::input::deliver_key(handle, true, 51, 17, 0, repeat, 'w' as i32, ms, down_ms);
                    super::input::pass_key_event(true, 17, 0);
                }
            }
        }
        // A present count every 30 s, always: freezes happen when nobody is
        // measuring, and `freeze_watch` only catches presents stopping dead.
        // About 1800 is 60/s with input, about 30 is the engine's healthy idle
        // throttle, 0 is stopped.
        if heartbeat_at.elapsed() >= std::time::Duration::from_secs(30) {
            // An XR engine never presents, so count its frames too.
            let now = super::glcount::QUEUE_PRESENT.load(Ordering::Relaxed) + xr_frames();
            let secs = heartbeat_at.elapsed().as_secs_f64();
            let drawn = now.saturating_sub(heartbeat_presents);
            tracing::info!(
                target: "health",
                "{}",
                health_line(
                    drawn,
                    secs,
                    now,
                    super::frame_pacing::summary().as_deref(),
                    super::frame_pacing::take_hitches().as_deref(),
                    memory_summary().as_deref(),
                )
            );
            heartbeat_at = std::time::Instant::now();
            heartbeat_presents = now;
        }

        // `freeze_watch` reports a quiet engine from its own thread; only the
        // retry has to run on this one.
        {
            let now = super::glcount::QUEUE_PRESENT.load(Ordering::Relaxed);
            if now != stall_presents {
                stall_presents = now;
                stall_since = std::time::Instant::now();
            }
            // Ask the app bridge to start the Lua app again: a client caught by
            // the startup freeze started it once where a healthy run starts it
            // twice (`docs/analysis/log-startup.md`). A recovery, not a cause,
            // gated so that a client which drew properly cannot reach it.
            // The debug flag is cached because this runs on every iteration.
            static RECOVERY_DEBUG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            if *RECOVERY_DEBUG.get_or_init(|| std::env::var_os("CORDIAL_RECOVERY_DEBUG").is_some())
                && stall_since.elapsed().as_millis() % 5000 < 40
            {
                tracing::info!(
                    target: "looper",
                    "presents={now} tried={recovery_tried} armed={} stalled={:.1}s",
                    STARTUP_RECOVERY.get().is_some(),
                    stall_since.elapsed().as_secs_f64()
                );
            }
            if startup_retry_enabled()
                && !recovery_tried
                && now <= RECOVERY_MAX_PRESENTS
                && stall_since.elapsed() >= std::time::Duration::from_secs(6)
            {
                recovery_tried = true;
                if let Some(retry) = STARTUP_RECOVERY.get() {
                    tracing::warn!(
                        target: "looper",
                        "the engine has drawn {now} frames and stopped; \
                         CORDIAL_STARTUP_RETRY is on, so asking the app bridge to start the Lua \
                         app again. Expect this to be the last line: the call does not return."
                    );
                    // The warning goes before the call: if this never returns,
                    // it is the only evidence.
                    match retry() {
                        Ok(()) => tracing::info!(target: "looper", "app bridge retried"),
                        Err(e) => tracing::warn!(target: "looper", "app bridge retry failed: {e}"),
                    }
                } else {
                    tracing::warn!(
                        target: "looper",
                        "the engine stopped during startup and no recovery is armed; \
                         nothing to retry."
                    );
                }
            }
        }
        // A join Cordial started and the engine never completed is otherwise
        // invisible: presents stay healthy while the screen never changes. It
        // reports "not yet complete", never "failed", which a timeout cannot
        // support.
        if join_watch
            && !join_reported
            && cordial_linker_sys::game_activity::games_loaded() == 0
            && join_started.elapsed() >= join_timeout()
        {
            join_reported = true;
            tracing::warn!(
                target: "looper",
                "a join was requested {:.0}s ago and the engine has not reported a \
                 loaded place. It may still be connecting -- this is a timeout, not a failure. \
                 If the window is showing the app shell rather than a place, the join did not \
                 take. Set CORDIAL_JOIN_TIMEOUT to change how long this waits.",
                join_started.elapsed().as_secs_f64(),
            );
        }
        if instr && tick.elapsed() >= std::time::Duration::from_secs(1) {
            let dt = tick.elapsed().as_secs_f64();
            tick = std::time::Instant::now();
            let p = super::glcount::QUEUE_PRESENT.load(Ordering::Relaxed);
            let q = POLLS.load(Ordering::Relaxed);
            tracing::info!(
                target: "instr",
                "t={:5.1}s presents/s={:6.1} looperpolls/s={:9.0} pumps/s={:6.0} {}",
                start.elapsed().as_secs_f64(),
                (p - p0) as f64 / dt,
                (q - q0) as f64 / dt,
                (iters - i0) as f64 / dt,
                super::backend_instr_geometry(),
            );
            tracing::info!(
                target: "instr",
                "t={:5.1}s focus={:?} visible={:?} toplevel={} policy={:?}",
                start.elapsed().as_secs_f64(),
                super::backend_focused(),
                super::backend_visible(),
                super::wayland::instr_toplevel_state(),
                policy,
            );
            if let Some(line) = throttle.observe(
                (p - p0) as f64 / dt,
                super::input::since_last_mouse_move(),
                super::backend_focused(),
                super::backend_visible(),
            ) {
                tracing::info!(target: "instr", "t={:5.1}s {line}", start.elapsed().as_secs_f64());
            }
            // Per-thread breakdown of the poll rate above; see `census`.
            for line in census::report(dt).lines() {
                tracing::info!(target: "instr", "{line}");
            }
            p0 = p;
            q0 = q;
            i0 = iters;
        }
        if let Some(handle) = game_activity_handle {
            super::pump_input_events(handle);
            // Applied on the pump thread, the only one that has ever called the
            // engine's input natives. Nothing is queued unless
            // `CORDIAL_DEV_CONTROL` is set or the VR keyboard is typing.
            crate::devctl::apply_queued(handle);
            // A new game's DataModel has seen no input, and the movement controls
            // it binds at spawn depend on some. `due` is a cheap counter
            // compare, true four times a second for a few seconds around each
            // join.
            match game_seed.due(
                cordial_linker_sys::game_activity::experience_starts()
                    .wrapping_add(cordial_linker_sys::game_activity::games_loaded()),
                std::time::Instant::now(),
            ) {
                super::input::SeedDue::No => {}
                due => {
                    super::input::seed_pointer_for_new_game(due == super::input::SeedDue::First);
                }
            }
            // Tell the engine when focus changes, or Roblox renders at full rate
            // behind whatever the user switched to. Transitions only, as on
            // Android; `None` means unknown and keeps the last report.
            // `focus-off`/`focus-on` override the report alone, to compare both
            // states in one run.
            if redraw_requested {
                redraw_requested = false;
                super::input::deliver_surface_redraw(handle);
                if instr {
                    tracing::info!(
                        target: "instr",
                        "t={:5.1}s onSurfaceRedrawNeededNative sent",
                        start.elapsed().as_secs_f64()
                    );
                }
            }

            let observed = match focus_override {
                Some(f) => Some(f),
                None => super::backend_focused(),
            };
            if let Some(now) = observed {
                if focus_reported != Some(now) {
                    if let Err(e) = cordial_linker_sys::game_activity::window_focus(handle, now) {
                        tracing::warn!(target: "looper", "onWindowFocusChangedNative({now}) failed: {e}");
                    }
                    if instr {
                        tracing::info!(
                            target: "instr",
                            "t={:5.1}s focus -> {now}",
                            start.elapsed().as_secs_f64()
                        );
                    }
                    focus_reported = Some(now);
                }
            }
            // The engine's idle throttle answers to `nativePassMouseMove`, not to
            // a held key, so a player walking without touching the mouse would be
            // throttled (`input::idle_keepalive`). Gated because the throttle is
            // wanted in the background, and `wl_keyboard.leave` sends no key-up,
            // so a held key stays in `KEYS_HELD`. What counts as background is
            // `input::ThrottleWhen`, by default "not visible".
            let visible = match visible_override {
                Some(v) => Some(v),
                None => super::backend_visible(),
            };
            super::freeze_watch::set_background(visible == Some(false) || observed == Some(false));
            policy = super::input::throttle_policy();
            if super::input::keepalive_wanted(policy, observed, visible) {
                super::input::idle_keepalive();
            }
            super::wayland::hold_screen(cordial_linker_sys::game_activity::in_experience(), observed, visible);
            // Gamepads, from the host's joydev nodes, on unless
            // `CORDIAL_GAMEPAD=0`. Outside the keepalive gate: backgrounding
            // should not drop a button press.
            super::gamepad::poll();
        } else {
            super::pump_window_only();
            // The control socket and the VR keyboard under `--app-bridge`, with
            // handle 0, which AGDK entry points refuse by name; the plain JNI
            // natives each verb also drives need none.
            crate::devctl::apply_queued(0);
        }
        let wayland = super::backend_is_wayland();
        let mut poll_timeout = pump_poll_timeout_ms(
            watching,
            watching && super::backend_has_pending_events(),
            wayland,
            if wayland { super::backend_focused() } else { None },
            wayland && super::input::recently_active(PUMP_ACTIVE_WINDOW),
        );
        if poll_timeout > 0 && watching {
            // Publish "about to sleep" and then look again, so events a render
            // thread queues in between are either seen here or wake us.
            INPUT_PUMP_WAITING.store(true, Ordering::Release);
            if super::backend_has_pending_events() {
                INPUT_PUMP_WAITING.store(false, Ordering::Release);
                poll_timeout = 0;
            }
        }
        if poll_timeout == 0 {
            // Real work, not the engine spinning, so it must not count toward the
            // idle backoff.
            if let Some(l) = Looper::for_thread() {
                l.empty_zero_streak.store(0, Ordering::Relaxed);
            }
        }
        looper_poll_once(poll_timeout, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        INPUT_PUMP_WAITING.store(false, Ordering::Release);
        // The engine's cookie jar is memory-only. Flushed from here, not from its
        // `Set-Cookie` callback, which would re-enter the engine on its HTTP
        // thread.
        crate::cookies::flush_if_dirty();

        // The engine's own log, polled here so it carries on in the background.
        crate::game_log::poll();

        // A deep link waiting for the app shell, on this thread because
        // `APP_READY` arrives on the engine's, and publishing from its callback
        // would re-enter it.
        crate::deeplink::tick();

        // A `Game.launch` from the app shell, likewise answered off the engine's
        // thread.
        crate::game_launch::tick();

        // Clipboard text from the engine: GDK may only be touched from the thread
        // that ran `gtk_init`, which is this one.
        super::clipboard::pump_pending();
    }

    drop(freeze_watch);

    // One teardown however the run ended, so the engine can flush its flag cache
    // and telemetry. Cookies first, while the jar can still be read, and
    // unconditionally: a restored, unchanged session never marks it dirty.
    INPUT_PUMP_WAITING.store(false, Ordering::Release);
    INPUT_PUMP_WAKE_FD.store(-1, Ordering::Release);
    crate::cookies::flush("teardown");
    // The game log is not polled again, so a game left at close ends here.
    crate::play_session::finish();
    if let Some(handle) = game_activity_handle {
        teardown(handle);
    }
}

/// `nativeAppBridgeV2LeaveGame`, once [`arm_leave_on_close`] has found it.
static LEAVE_ON_CLOSE: OnceLock<usize> = OnceLock::new();

/// Have [`teardown`] leave a game before it closes. Called once the app bridge
/// is up, and not in VR, which has no teardown. `CORDIAL_NO_LEAVE_ON_CLOSE=1`
/// is the control.
pub fn arm_leave_on_close(symbol: impl Fn(&str) -> Option<*mut c_void>) {
    if std::env::var_os("CORDIAL_NO_LEAVE_ON_CLOSE").is_some() {
        return;
    }
    match symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativeAppBridgeV2LeaveGame") {
        Some(native) => {
            let _ = LEAVE_ON_CLOSE.set(native as usize);
        }
        None => tracing::warn!(
            target: "looper",
            "nativeAppBridgeV2LeaveGame is not exported; settings changed in a game are lost on close"
        ),
    }
}

/// Roblox saves its in-game settings when a game is left and not at shutdown,
/// so leave first. The file is written by the time the call returns, so nothing
/// is waited for. The app is not restarted, as the process is closing.
fn leave_before_closing() {
    let Some(&native) = LEAVE_ON_CLOSE.get() else { return };
    let started = std::time::Instant::now();
    let left = leave_if_in_game(cordial_linker_sys::game_activity::in_experience(), || {
        // SAFETY: a `()V` static native of `NativeGLInterface`, resolved under
        // its own name against the loaded engine, which is never unloaded.
        unsafe { cordial_linker_sys::game_activity::appbridge_leave_game(native as *mut c_void) }
    });
    match left {
        Ok(false) => {}
        Ok(true) => {
            tracing::info!(target: "looper", "left the game before closing, in {} ms", started.elapsed().as_millis())
        }
        Err(e) => tracing::warn!(target: "looper", "leaving the game before closing failed: {e}"),
    }
}

/// Call `leave` only in a game, and say whether it was.
fn leave_if_in_game(in_game: bool, leave: impl FnOnce() -> Result<(), String>) -> Result<bool, String> {
    if in_game {
        leave()?;
    }
    Ok(in_game)
}

static INPUT_PUMP_WAKE_FD: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(-1);
static INPUT_PUMP_WAITING: AtomicBool = AtomicBool::new(false);

/// Wake [`pump`]'s `epoll_wait` from the render thread when Vulkan/EGL WSI
/// pulled Wayland events off the shared socket into `libwayland`'s userspace
/// queue while the input looper is sleeping.
pub fn wake_input_pump_if_pending() {
    if !INPUT_PUMP_WAITING.load(Ordering::Acquire) {
        return;
    }
    if !super::backend_has_pending_events() {
        return;
    }
    if INPUT_PUMP_WAITING.swap(false, Ordering::AcqRel) {
        let fd = INPUT_PUMP_WAKE_FD.load(Ordering::Acquire);
        if fd >= 0 {
            let one: u64 = 1;
            // SAFETY: `fd` is the active input looper's live eventfd while
            // `looper::pump` is running, and `one` is an 8-byte buffer.
            unsafe { write(fd, &one as *const u64 as *const c_void, 8) };
        }
    }
}

/// The main looper's sleep ceiling in [`pump`]. `wl_display` is shared with
/// Mesa's WSI on the render thread, whose reads move input into libwayland's
/// queue where `epoll_wait` cannot see it. So: 0 if events are already queued;
/// 8 ms on a focused Wayland window within [`PUMP_ACTIVE_WINDOW`] of input, for
/// reads [`wake_input_pump_if_pending`] misses (`eglSwapBuffers`), or when the
/// connection is not watched; otherwise 50 ms, since X11 reports no focus and
/// has no such queue.
fn pump_poll_timeout_ms(
    watching: bool,
    has_pending_display_events: bool,
    wayland: bool,
    focus: Option<bool>,
    recently_active: bool,
) -> c_int {
    if has_pending_display_events {
        return 0;
    }
    if !watching {
        return 8;
    }
    if wayland && focus == Some(true) && recently_active {
        8
    } else {
        50
    }
}

/// How long after the last mouse move or key the pump keeps its 8 ms ceiling.
const PUMP_ACTIVE_WINDOW: std::time::Duration = std::time::Duration::from_millis(250);

/// `teardown`'s by-name lifecycle calls, a constant so a test can check the
/// order. `onWindowFocusChangedNative` takes a `bool`, so it is called apart.
const TEARDOWN_LIFECYCLE_SEQUENCE: [&str; 4] =
    ["onPauseNative", "onSurfaceDestroyedNative", "onStopNative", "terminateNativeCode"];

/// Leave a game, then Android's shutdown order: focus lost, pause, surface
/// destroyed, stop, `terminateNativeCode`, back to back as
/// `cordial_game_activity_start` does bring-up. `terminateNativeCode` is not
/// exported: AGDK registers it dynamically, so it is looked up by name like the
/// others (`game_activity.cpp`).
fn teardown(handle: i64) {
    use cordial_linker_sys::game_activity;

    fn step(name: &str, result: Result<Option<()>, String>) {
        match result {
            Ok(Some(())) => super::trace(format_args!("{name}")),
            // A native that never resolved is logged even with tracing off: "the
            // engine did not flush" and "Cordial never asked" differ.
            Ok(None) => tracing::warn!(target: "looper", "{name}: not registered"),
            Err(e) => tracing::warn!(target: "looper", "{name} failed: {e}"),
        }
    }

    // The engine's own teardown can wait for ever (issue #52), so a separate
    // thread bounds it. Cutting it short loses nothing: cookies were just
    // written, and the kernel releases the profile lock. It exits with
    // `TEARDOWN_TIMEOUT_EXIT` so a cut-off client can be told from one that
    // shut down.
    let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    {
        let finished = finished.clone();
        let limit = teardown_limit();
        let watchdog = std::thread::Builder::new().name("teardown-watchdog".into()).spawn(move || {
            watch_teardown(&finished, limit, || {
                tracing::error!(
                    target: "looper",
                    "the engine's {TEARDOWN_TIMEOUT_MARKER} after {}s; \
                     exiting without it, with status {TEARDOWN_TIMEOUT_EXIT} (issue #52). \
                     Cookies were saved before it started.",
                    limit.as_secs()
                );
                unsafe extern "C" {
                    fn _exit(status: c_int) -> !;
                }
                // SAFETY: `_exit` runs no handlers and touches no memory;
                // the stuck thread holds nothing the kernel will not
                // reclaim.
                unsafe { _exit(TEARDOWN_TIMEOUT_EXIT) }
            });
        });
        // A failed spawn removes the bound, so it has to be loud: a client once
        // stayed frozen here with no watchdog thread
        // (`docs/analysis/nvidia-support.md`).
        if let Err(e) = watchdog {
            tracing::warn!(
                target: "looper",
                "teardown-watchdog could not start ({e}); the engine's shutdown \
                 sequence is unbounded in this process and a stuck one will need killing"
            );
        }
    }

    // Inside the watchdog, and before the engine is paused.
    leave_before_closing();

    step("onWindowFocusChangedNative(false)", game_activity::window_focus(handle, false));
    for name in TEARDOWN_LIFECYCLE_SEQUENCE {
        step(name, game_activity::lifecycle(handle, name));
    }
    finished.store(true, std::sync::atomic::Ordering::Release);

    // Grace period: some of the flag-cache and telemetry writes are probably
    // posted to other threads (INFERRED), so keep pumping briefly, but bounded.
    let grace = std::time::Instant::now() + std::time::Duration::from_millis(500);
    while std::time::Instant::now() < grace {
        looper_poll_once(50, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
    }
}

/// How long the engine's shutdown gets before [`teardown`]'s watchdog ends the
/// process. A healthy one takes well under a second.
/// `CORDIAL_TEARDOWN_TIMEOUT_S` changes it.
fn teardown_limit() -> std::time::Duration {
    let secs = std::env::var("CORDIAL_TEARDOWN_TIMEOUT_S")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&s| s > 0)
        .unwrap_or(10);
    std::time::Duration::from_secs(secs)
}

use cordial_host_core::{TEARDOWN_TIMEOUT_EXIT, TEARDOWN_TIMEOUT_MARKER};

/// Call `on_expiry` if `finished` has not been set within `limit`, and return
/// without calling it if it is set first. Split out of [`teardown`] so the
/// stand-down and the expiry can both be tested without a stuck engine.
fn watch_teardown(finished: &std::sync::atomic::AtomicBool, limit: std::time::Duration, on_expiry: impl FnOnce()) {
    let deadline = std::time::Instant::now() + limit;
    while std::time::Instant::now() < deadline {
        if finished.load(std::sync::atomic::Ordering::Acquire) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if finished.load(std::sync::atomic::Ordering::Acquire) {
        return;
    }
    on_expiry();
}

/// Copy the registrations into the stats another thread may read, after every
/// change to them.
fn publish_registrations(l: &Looper, regs: &[Registration]) {
    l.stats.registered.store(regs.len(), Ordering::Relaxed);
    *l.stats.registered_detail.lock().unwrap_or_else(|e| e.into_inner()) = regs
        .iter()
        .map(|r| format!("{}:{}:{}", r.fd, r.ident, if r.callback.is_some() { "cb" } else { "-" }))
        .collect::<Vec<_>>()
        .join(",");
}

/// Add a descriptor to the calling thread's looper so `pollOnce` returns as soon
/// as it is readable.
///
/// Returns false when there is no looper on this thread or the descriptor
/// cannot be registered, in which case the caller should fall back to polling
/// more often rather than assuming it will be woken.
fn watch_input_fd(fd: c_int) -> bool {
    let Some(l) = Looper::for_thread() else {
        return false;
    };
    let mut ev = EpollEvent { events: EPOLLIN, data: fd as u64 };
    // SAFETY: `l.epoll` is this looper's epoll descriptor and `ev` is live for
    // the call. Re-registering an already-watched fd fails harmlessly.
    let rc = unsafe { epoll_ctl(l.epoll, EPOLL_CTL_ADD, fd, &mut ev) };
    if rc != 0 {
        return false;
    }
    // Registered as well as watched, or the census counts every wake from it as
    // `unclaimed`, its signal for a descriptor nothing drains. GTK drains this
    // one.
    {
        let mut regs = l.registrations.borrow_mut();
        regs.push(Registration { fd, ident: IDENT_DISPLAY_CONNECTION, callback: None, data: std::ptr::null_mut() });
        publish_registrations(l, &regs);
    }
    true
}

/// End the wait when another thread queues work on `context`, which this thread
/// must own and iterate every turn: the descriptor stays readable until it does.
///
/// Without this such work waited for the poll to time out. A web page that asks
/// the UI process something, as reading `window.outerWidth` does, stood still
/// for 50 ms each time, and for 17 ms while frame callbacks were arriving.
fn watch_glib_wakeups(context: &gtk4::glib::MainContext) -> bool {
    use gtk4::glib::{ffi, translate::ToGlibPtr};
    // GLib does not say which descriptor is its own, so wake it and look.
    context.wakeup();
    let mut fds = [ffi::GPollFD { fd: -1, events: 0, revents: 0 }; 16];
    let mut timeout = 0;
    // SAFETY: the context is live and `fds` is an array of the length passed.
    // Not `g_main_context_prepare`, which has GDK reserve a Wayland read that
    // only a matching `check` gives back.
    let n = unsafe {
        ffi::g_main_context_query(
            context.to_glib_none().0,
            c_int::MAX,
            &mut timeout,
            fds.as_mut_ptr(),
            fds.len() as c_int,
        )
    };
    let n = (n.max(0) as usize).min(fds.len());
    // SAFETY: `GPollFD` is laid out as `pollfd` by GLib's contract, `n` is within
    // the array, and a zero timeout only looks.
    unsafe { libc::poll(fds.as_mut_ptr().cast(), n as libc::nfds_t, 0) };
    fds[..n]
        .iter()
        .filter(|p| p.revents as c_int & libc::POLLIN as c_int != 0)
        .find(|p| {
            std::fs::read_link(format!("/proc/self/fd/{}", p.fd)).is_ok_and(|l| l.ends_with("anon_inode:[eventfd]"))
        })
        .is_some_and(|p| watch_input_fd(p.fd))
}

/// The ident for the display connection. Nothing reads it: the pump ignores the
/// return, and Roblox's threads have their own loopers.
const IDENT_DISPLAY_CONNECTION: c_int = 0x436f_7264;

// ------------------------------------------------------------------- the API

extern "C" fn looper_prepare(_opts: c_int) -> *mut c_void {
    super::trace(format_args!("ALooper_prepare"));
    Looper::prepare().map_or(std::ptr::null_mut(), |l| l as *const Looper as *mut c_void)
}

extern "C" fn looper_for_thread() -> *mut c_void {
    super::trace(format_args!("ALooper_forThread"));
    Looper::for_thread().map_or(std::ptr::null_mut(), |l| l as *const Looper as *mut c_void)
}

fn as_looper(p: *mut c_void) -> Option<&'static Looper> {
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

extern "C" fn looper_add_fd(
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

extern "C" fn looper_remove_fd(looper: *mut c_void, fd: c_int) -> c_int {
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

extern "C" fn looper_wake(looper: *mut c_void) {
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
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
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

extern "C" fn looper_poll_once(
    timeout_millis: c_int,
    out_fd: *mut c_int,
    out_events: *mut c_int,
    out_data: *mut *mut c_void,
) -> c_int {
    let Some(l) = Looper::for_thread() else {
        super::trace(format_args!("ALooper_pollOnce on a thread with no looper"));
        return POLL_ERROR;
    };
    l.stats.polls.fetch_add(1, Ordering::Relaxed);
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
    // empty, sleep before looking. Any event or wake resets the streak.
    let backoff_ns = zero_timeout_coalesce_ns();
    if timeout_millis == 0
        && backoff_ns > 0
        && super::glcount::QUEUE_PRESENT.load(Ordering::Relaxed) >= BACKOFF_AFTER_PRESENTS
        && l.empty_zero_streak.load(Ordering::Relaxed) >= IDLE_SPIN_THRESHOLD
    {
        POLLS_COALESCED.fetch_add(1, Ordering::Relaxed);
        // SAFETY: a plain relative sleep on this thread; the struct is
        // fully initialised and the call cannot fail in a way that matters.
        let ts = Timespec { tv_sec: 0, tv_nsec: backoff_ns as i64 };
        unsafe { nanosleep(&ts, std::ptr::null_mut()) };
    }

    let mut events = [EpollEvent { events: 0, data: 0 }; 16];
    // Time one call in 1024: two clock reads cost about as much as the syscall.
    let timed = seat.is_some_and(|s| s.calls.load(Ordering::Relaxed) % 1024 == 0);
    let t0 = timed.then(std::time::Instant::now);
    // SAFETY: `events` is a live array of the length passed.
    let n = unsafe { epoll_wait(l.epoll, events.as_mut_ptr(), events.len() as c_int, effective_timeout) };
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
            l.empty_zero_streak.fetch_add(1, Ordering::Relaxed);
        } else {
            l.empty_zero_streak.store(0, Ordering::Relaxed);
        }
    }
    if n > 0 {
        l.stats.events.fetch_add(1, Ordering::Relaxed);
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

/// Frames given to an OpenXR runtime, which are not presents.
fn xr_frames() -> u64 {
    #[cfg(all(feature = "vr", target_arch = "x86_64"))]
    return crate::guest_xr::END_FRAMES.load(Ordering::Relaxed);
    #[cfg(not(all(feature = "vr", target_arch = "x86_64")))]
    0
}

/// The periodic health line. It carries the frame-interval distribution because a
/// mean cannot show stutter: 34/s reads the same for even pacing and for uneven
/// pairs. The suffix is left out, not zeroed, until there are enough frames. The
/// distribution covers the last 1024 frames; `hitches` covers all since the
/// previous line.
fn health_line(
    drawn: u64,
    secs: f64,
    total: u64,
    pacing: Option<&str>,
    hitches: Option<&str>,
    memory: Option<&str>,
) -> String {
    format!(
        "[cordial] health: {drawn} presents in {secs:.0}s ({:.1}/s), {total} total{}{}{}{}",
        drawn as f64 / secs,
        if drawn == 0 { " -- nothing was drawn" } else { "" },
        pacing.map(|p| format!("; {p}")).unwrap_or_default(),
        hitches.map(|h| format!("; {h}")).unwrap_or_default(),
        memory.map(|m| format!("; {m}")).unwrap_or_default(),
    )
}

/// This process's resident memory and what the machine has left. The kernel's
/// out-of-memory killer sends SIGKILL, which no crash handler sees, so the last
/// of these is the only hint a log can carry.
fn memory_summary() -> Option<String> {
    let mib = |path: &str, key| proc_mib(&std::fs::read_to_string(path).ok()?, key);
    let rss = mib("/proc/self/status", "VmRSS:")?;
    let avail = mib("/proc/meminfo", "MemAvailable:")?;
    Some(format!("mem rss={rss}MiB avail={avail}MiB"))
}

/// One `Key:  123 kB` field, the shape `/proc/self/status` and `/proc/meminfo`
/// share. Both are already in kB, so the page size does not come into it.
fn proc_mib(text: &str, key: &str) -> Option<u64> {
    let value = text.lines().find_map(|l| l.strip_prefix(key))?;
    Some(value.trim().strip_suffix(" kB")?.parse::<u64>().ok()? / 1024)
}

/// Says when the engine's idle throttle engages and releases (#240). Scored on
/// the present rate, not a timer since the last mouse move: the collapse takes
/// about 13 s in an idle launch but about 1 s after steady moves stop
/// ([`super::input::idle_keepalive`]). That the throttle caused the drop is
/// `INFERRED`, so the line carries the rate and the gap.
#[derive(Default)]
struct ThrottleWatch {
    engaged: bool,
    /// Consecutive samples at the throttled rate, and their summed rate.
    slow: u32,
    slow_rate: f64,
    /// The gap since the last mouse move when the first of them was taken.
    gap: Option<std::time::Duration>,
}

impl ThrottleWatch {
    /// The throttle holds 1.0/s, which a one-second sample reads as 0, 1 or 2.
    const THROTTLED_RATE: f64 = 3.0;
    /// One slow second is a loading hitch; three in a row is a state.
    const SAMPLES: u32 = 3;

    /// Feed one sample; a line comes back only when the state changed.
    fn observe(
        &mut self,
        rate: f64,
        since_move: Option<std::time::Duration>,
        focused: Option<bool>,
        visible: Option<bool>,
    ) -> Option<String> {
        let window = format!("focused={focused:?} visible={visible:?}");
        if rate > Self::THROTTLED_RATE {
            self.slow = 0;
            self.slow_rate = 0.0;
            return std::mem::take(&mut self.engaged)
                .then(|| format!("throttle: released, {rate:.1} presents/s ({window})"));
        }
        if self.engaged {
            return None;
        }
        // Slow while moves are arriving is a slow client, not an idle one.
        if since_move.is_some_and(|d| d < std::time::Duration::from_secs(1)) {
            self.slow = 0;
            self.slow_rate = 0.0;
            return None;
        }
        // No presents at all is a stall, which the pump reports separately, or
        // one sample falling between two throttled presents.
        if rate == 0.0 {
            return None;
        }
        if self.slow == 0 {
            self.gap = since_move;
        }
        self.slow += 1;
        self.slow_rate += rate;
        if self.slow < Self::SAMPLES {
            return None;
        }
        self.engaged = true;
        let gap = match self.gap {
            Some(d) => format!("after {:.1}s without a mouse move", d.as_secs_f64()),
            None => "with no mouse move sent yet".to_string(),
        };
        Some(format!("throttle: engaged {gap}, {:.1} presents/s ({window})", self.slow_rate / f64::from(self.slow)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_line_carries_the_frame_interval_distribution() {
        let pacing = "frames n=1024 p50=13.3ms p95=14.1ms p99=29.8ms max=51.2ms median_fps=75";
        let hitches = "hitches over50ms=3 over100ms=1 worst=212.0ms idle_gaps=0";
        let mem = "mem rss=2140MiB avail=9120MiB";
        let line = health_line(1061, 31.0, 1061, Some(pacing), Some(hitches), Some(mem));
        assert_eq!(
            line,
            format!("[cordial] health: 1061 presents in 31s (34.2/s), 1061 total; {pacing}; {hitches}; {mem}")
        );
        // Before 32 frames there is nothing to add, and the line stays as existing
        // readers know it.
        assert_eq!(
            health_line(0, 30.0, 0, None, None, None),
            "[cordial] health: 0 presents in 30s (0.0/s), 0 total -- nothing was drawn"
        );
    }

    #[test]
    fn a_proc_field_is_read_in_mib_or_not_at_all() {
        let status = "Name:\tMain\nVmHWM:\t 3000000 kB\nVmRSS:\t 2191360 kB\nThreads:\t90\n";
        assert_eq!(proc_mib(status, "VmRSS:"), Some(2140));
        assert_eq!(proc_mib("MemFree:  10 kB\nMemAvailable:    9338880 kB\n", "MemAvailable:"), Some(9120));
        // Absent or misshapen is no figure, never a zero.
        assert_eq!(proc_mib(status, "MemAvailable:"), None);
        assert_eq!(proc_mib("VmRSS:\tlots kB\n", "VmRSS:"), None);
        assert!(memory_summary().is_some_and(|m| !m.contains("=0MiB")));
    }

    #[test]
    fn the_throttle_watch_speaks_once_per_transition() {
        let gap = |s: f64| Some(std::time::Duration::from_secs_f64(s));
        let on = Some(true);
        let mut w = ThrottleWatch::default();
        // #240's own case: a focused, visible window nobody is touching.
        assert_eq!(w.observe(60.0, gap(12.0), on, on), None);
        assert_eq!(w.observe(1.0, gap(13.0), on, on), None);
        assert_eq!(w.observe(1.0, gap(14.0), on, on), None);
        assert_eq!(
            w.observe(1.0, gap(15.0), on, on).as_deref(),
            Some(
                "throttle: engaged after 13.0s without a mouse move, 1.0 presents/s \
                 (focused=Some(true) visible=Some(true))"
            )
        );
        for s in 16..60 {
            assert_eq!(w.observe(1.0, gap(f64::from(s)), on, on), None, "a line per tick");
        }
        assert_eq!(
            w.observe(58.0, gap(0.1), on, on).as_deref(),
            Some("throttle: released, 58.0 presents/s (focused=Some(true) visible=Some(true))")
        );
        assert_eq!(w.observe(60.0, gap(0.1), on, on), None);
    }

    #[test]
    fn the_throttle_watch_ignores_hitches_stalls_and_slow_clients() {
        let gap = Some(std::time::Duration::from_secs(20));
        let moving = Some(std::time::Duration::from_millis(10));
        let mut w = ThrottleWatch::default();
        // A two-second hitch.
        for rate in [1.0, 1.0, 60.0, 1.0, 1.0, 60.0] {
            assert_eq!(w.observe(rate, gap, None, None), None);
        }
        // Presents stopped altogether.
        for _ in 0..10 {
            assert_eq!(w.observe(0.0, gap, None, None), None);
        }
        assert_eq!(w.observe(1.0, gap, None, None), None);
        assert_eq!(w.observe(60.0, gap, None, None), None);
        // Drawing at one a second with the mouse moving.
        for _ in 0..10 {
            assert_eq!(w.observe(1.0, moving, None, None), None);
        }
    }

    #[test]
    fn epoll_event_matches_glibcs_own_layout_for_this_architecture() {
        // Wrong packing compiles and links but decodes garbage; see `EpollEvent`.
        #[cfg(target_arch = "x86_64")]
        assert_eq!(std::mem::size_of::<EpollEvent>(), 12);
        #[cfg(not(target_arch = "x86_64"))]
        assert_eq!(std::mem::size_of::<EpollEvent>(), 16);
    }

    #[test]
    fn an_infinite_poll_returns_instead_of_blocking_forever() {
        // Guards a frozen window, so the point is that the call comes back at
        // all: nothing is registered and nobody wakes it. Without
        // `BLOCK_CEILING_MS` this hangs the suite.
        let looper = looper_prepare(0);
        assert!(!looper.is_null());

        let before = BLOCK_EXPIRED.load(Ordering::Relaxed);
        let start = std::time::Instant::now();
        let r = looper_poll_once(-1, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        let waited = start.elapsed();

        assert_eq!(r, POLL_TIMEOUT, "an expired infinite wait reports a timeout, not a fabricated wake");
        // Generous: the point is "bounded", not "50 ms", and CI is loaded.
        assert!(
            waited < std::time::Duration::from_secs(5),
            "an infinite poll blocked for {waited:?}, so the ceiling is not being applied"
        );
        assert_eq!(
            BLOCK_EXPIRED.load(Ordering::Relaxed),
            before + 1,
            "an expired infinite wait must be countable, or the lost-wakeup rate cannot be measured"
        );
    }

    #[test]
    fn a_woken_infinite_poll_still_reports_a_wake_rather_than_the_ceiling() {
        // Catches a clamp applied too eagerly: a real wake must still be
        // `POLL_WAKE`, or a poll that stopped listening would pass the test above.
        let looper = looper_prepare(0);
        assert!(!looper.is_null());

        looper_wake(looper);
        let start = std::time::Instant::now();
        let r = looper_poll_once(-1, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());

        assert_eq!(r, POLL_WAKE, "a wake written before the poll must not be swallowed");
        assert!(
            start.elapsed() < std::time::Duration::from_millis(BLOCK_CEILING_MS as u64),
            "the wake was already pending, so this must not have waited out the ceiling"
        );
    }

    #[test]
    fn teardown_lifecycle_sequence_matches_androids_shutdown_order() {
        // Guards the order itself, which every step still running would not.
        assert_eq!(
            TEARDOWN_LIFECYCLE_SEQUENCE,
            ["onPauseNative", "onSurfaceDestroyedNative", "onStopNative", "terminateNativeCode"]
        );
    }

    #[test]
    fn closing_leaves_only_a_game() {
        assert_eq!(leave_if_in_game(false, || panic!("nothing to leave")), Ok(false));
        assert_eq!(leave_if_in_game(true, || Ok(())), Ok(true));
        assert_eq!(leave_if_in_game(true, || Err("no".into())), Err("no".to_string()));
    }

    #[test]
    fn teardown_returns_within_its_grace_period_with_no_native_handle() {
        // No libroblox.so or JavaVM here, so every native call fails at once and
        // only the grace loop runs, which must be bounded.
        let looper = looper_prepare(0);
        assert!(!looper.is_null());
        let start = std::time::Instant::now();
        teardown(0);
        assert!(
            start.elapsed() < std::time::Duration::from_secs(2),
            "teardown took too long; its grace period must be bounded"
        );
    }

    /// The watchdog must fire when the sequence never returns and not when it
    /// does, or every clean shutdown becomes status 124.
    #[test]
    fn the_teardown_watchdog_fires_only_when_the_sequence_does_not_return() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let stuck = AtomicBool::new(false);
        let mut fired = false;
        watch_teardown(&stuck, std::time::Duration::from_millis(50), || fired = true);
        assert!(fired, "a sequence that never finishes must be cut off");

        let done = AtomicBool::new(true);
        let mut fired = false;
        watch_teardown(&done, std::time::Duration::from_millis(500), || fired = true);
        assert!(!fired, "a sequence that returned must not be cut off");

        // Finishing part-way through the wait stands the watchdog down.
        let finishing = std::sync::Arc::new(AtomicBool::new(false));
        let setter = finishing.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            setter.store(true, Ordering::Release);
        });
        let mut fired = false;
        watch_teardown(&finishing, std::time::Duration::from_secs(5), || fired = true);
        t.join().unwrap();
        assert!(!fired);
    }

    #[test]
    fn poll_times_out_rather_than_spinning() {
        let looper = looper_prepare(0);
        assert!(!looper.is_null());
        let start = std::time::Instant::now();
        assert_eq!(
            looper_poll_once(50, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()),
            POLL_TIMEOUT
        );
        // A stub returning immediately would turn the engine's main loop into a
        // busy spin, which is the failure this implementation exists to avoid.
        assert!(start.elapsed().as_millis() >= 40, "pollOnce returned without waiting");
    }

    #[test]
    fn wake_interrupts_a_blocked_poll() {
        let looper = looper_prepare(0);
        looper_wake(looper);
        assert_eq!(looper_poll_once(1000, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()), POLL_WAKE);
    }

    #[test]
    fn a_readable_fd_is_reported_with_its_ident() {
        let looper = looper_prepare(0);
        // SAFETY: creating and writing to our own eventfd.
        let fd = unsafe { eventfd(1, 0) };
        assert!(fd >= 0);

        assert_eq!(looper_add_fd(looper, fd, 42, EVENT_INPUT, None, std::ptr::null_mut()), 1);

        let (mut out_fd, mut out_events) = (0, 0);
        let mut out_data = std::ptr::null_mut();
        let rc = looper_poll_once(500, &mut out_fd, &mut out_events, &mut out_data);
        assert_eq!(rc, 42, "pollOnce must report the ident the fd was registered with");
        assert_eq!(out_fd, fd);
        assert_ne!(out_events & EVENT_INPUT, 0);

        let detail = || as_looper(looper).unwrap().stats.registered_detail.lock().unwrap().clone();
        assert!(detail().contains(&format!("{fd}:42:-")), "{}", detail());
        assert_eq!(looper_remove_fd(looper, fd), 1);
        assert!(!detail().contains(&format!("{fd}:42:-")), "a removed fd is still listed: {}", detail());

        // Adding one again replaces it.
        for ident in [43, 44] {
            assert_eq!(looper_add_fd(looper, fd, ident, EVENT_INPUT, None, std::ptr::null_mut()), 1);
        }
        assert_eq!(looper_poll_once(500, &mut out_fd, &mut out_events, &mut out_data), 44);
        assert!(!detail().contains(&format!("{fd}:43:-")), "{}", detail());
        assert_eq!(looper_remove_fd(looper, fd), 1);
        // SAFETY: closing the descriptor this test opened.
        unsafe { close(fd) };
    }

    /// Its own context, because GTK may own the default one in another test.
    #[test]
    fn work_queued_for_gtk_ends_the_wait_and_iterating_clears_it() {
        let context = gtk4::glib::MainContext::new();
        let _owned = context.acquire().unwrap();
        looper_prepare(0);
        assert!(watch_glib_wakeups(&context));
        while context.iteration(false) {}

        let from_another_thread = context.clone();
        let sender = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(20));
            from_another_thread.invoke(|| {});
        });
        let start = std::time::Instant::now();
        looper_poll_once(5000, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut());
        assert!(start.elapsed().as_millis() < 1000, "the wait ran out: {:?}", start.elapsed());
        sender.join().unwrap();

        while context.iteration(false) {}
        // Left readable, this would make the pump spin.
        assert_eq!(looper_poll_once(0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()), POLL_TIMEOUT);
    }

    #[test]
    fn pump_poll_timeout_skips_sleep_when_display_events_are_queued() {
        assert_eq!(pump_poll_timeout_ms(true, true, true, Some(true), true), 0);
        assert_eq!(pump_poll_timeout_ms(true, true, true, Some(false), false), 0);
        assert_eq!(pump_poll_timeout_ms(true, true, false, None, false), 0);
    }

    #[test]
    fn pump_poll_timeout_is_short_only_for_a_focused_wayland_client_in_use() {
        assert_eq!(pump_poll_timeout_ms(true, false, true, Some(true), true), 8);
        // Idle, unfocused, or focus unknown on Wayland: the old cadence.
        assert_eq!(pump_poll_timeout_ms(true, false, true, Some(true), false), 50);
        assert_eq!(pump_poll_timeout_ms(true, false, true, Some(false), true), 50);
        assert_eq!(pump_poll_timeout_ms(true, false, true, None, true), 50);
        // X11 never reports focus and never gains from the short ceiling.
        assert_eq!(pump_poll_timeout_ms(true, false, false, None, true), 50);
        assert_eq!(pump_poll_timeout_ms(true, false, false, Some(true), true), 50);
        // Not watching the display connection at all.
        assert_eq!(pump_poll_timeout_ms(false, false, true, Some(true), true), 8);
    }
}
