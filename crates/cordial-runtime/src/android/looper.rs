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

mod api;
mod census;
mod health;
mod script;
mod startup;
mod teardown;

use api::looper_poll_once;
pub use api::overrides;
use health::Heartbeat;
use script::Script;
pub use startup::{note_join_requested, STARTUP_RECOVERY};
use startup::{JoinWatch, StallWatch};
pub use teardown::arm_leave_on_close;
use teardown::teardown;

/// Calls to `pollOnce`, counted only under `CORDIAL_INSTR`.
pub static POLLS: AtomicU64 = AtomicU64::new(0);

/// [`POLLS`], or `None` when nothing was counting: a zero nobody measured must
/// not be printed as one.
pub fn polls_counted() -> Option<u64> {
    census::on().then(|| POLLS.load(Ordering::Relaxed))
}

/// Infinite waits that hit `BLOCK_CEILING_MS`. Not a fault count: an idle looper
/// expires here every 50 ms, so compare it against a control.
pub static BLOCK_EXPIRED: AtomicU64 = AtomicU64::new(0);

// Return values from android/looper.h.
pub const POLL_WAKE: c_int = -1;
pub const POLL_CALLBACK: c_int = -2;
pub const POLL_TIMEOUT: c_int = -3;
pub const POLL_ERROR: c_int = -4;

#[repr(C)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

unsafe extern "C" {
    fn nanosleep(req: *const Timespec, rem: *mut Timespec) -> c_int;
}

/// Zero-timeout polls that slept first.
pub static POLLS_COALESCED: AtomicU64 = AtomicU64::new(0);

const EPOLLIN: u32 = 0x001;
const EPOLL_CTL_ADD: c_int = 1;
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

/// Watch every descriptor that input can arrive on, so a turn of the pump ends as
/// soon as there is some. Returns whether the display connection is watched.
fn watch_input_sources(for_input: bool) -> bool {
    // Watch the display connection too, so input ends the wait at once instead
    // of waiting out up to 50 ms. The timeout stays so the pump notices its
    // deadline; `pump_poll_timeout_ms` shortens it.
    let watching = for_input && super::connection_fd().is_some_and(watch_input_fd);
    if watching && let Some(l) = Looper::for_thread() {
        INPUT_PUMP_WAKE_FD.store(l.wake, Ordering::Release);
    }
    // The X11 editor has its own connection, read by GTK, so watch that as well.
    if watching && let Some(fd) = super::x11_text::connection_fd() {
        let _ = watch_input_fd(fd);
    }
    // And GTK's main context, where every message from a web page's process
    // lands. Only on Wayland, where each turn of the pump iterates it: watched and not
    // iterated, it would stay readable and spin. X11 has no web windows.
    if watching && super::backend_is_wayland() && !watch_glib_wakeups(&gtk4::glib::MainContext::default()) {
        tracing::debug!(target: "looper", "GLib's wakeup descriptor was not found; web pages will wait on the poll timeout");
    }
    watching
}

/// How long the next poll may sleep. Leaves [`INPUT_PUMP_WAITING`] set when it
/// may.
fn next_poll_timeout(watching: bool) -> c_int {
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
    poll_timeout
}

/// A new game's DataModel has seen no input, and the movement controls it binds at
/// spawn depend on some. `due` is a cheap counter compare, true four times a second
/// for a few seconds around each join.
fn seed_new_game(game_seed: &mut super::input::NewGameSeed) {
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
}

/// Tell the engine when focus changes, or Roblox renders at full rate behind
/// whatever the user switched to. Transitions only, as on Android; `None` means
/// unknown and keeps the last report. The script's `focus-off`/`focus-on` override
/// the report alone, to compare both states in one run.
fn report_focus(handle: i64, observed: Option<bool>, reported: &mut Option<bool>, script: &Script) {
    if let Some(now) = observed
        && *reported != Some(now)
    {
        if let Err(e) = cordial_linker_sys::game_activity::window_focus(handle, now) {
            tracing::warn!(target: "looper", "onWindowFocusChangedNative({now}) failed: {e}");
        }
        if script.on {
            tracing::info!(target: "instr", "t={:5.1}s focus -> {now}", script.seconds());
        }
        *reported = Some(now);
    }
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

    let watching = watch_input_sources(game_activity_handle.is_some());

    let mut script = Script::from_env();
    let mut heartbeat = Heartbeat::new();
    let mut stall = StallWatch::new();
    let mut join = JoinWatch::new();
    // Hovers owed to the engine after each game loads; see `NewGameSeed` (#29).
    let mut game_seed = super::input::NewGameSeed::new();
    // Last focus state sent to the engine. Starts `Some(true)` because
    // `cordial_game_activity_start` already sent
    // `onWindowFocusChangedNative(true)`.
    let mut focus_reported: Option<bool> = Some(true);
    // Re-read each tick, since the shell can change it while the client runs
    // (ADR-044). `CORDIAL_THROTTLE=off` is the control for what the gate saves.
    let mut policy = super::input::throttle_policy();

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
        script.iters += 1;
        super::freeze_watch::pump_tick();
        // Each JNI call below creates local references that nothing else frees,
        // so without this frame the process grows with every mouse move.
        let _locals = cordial_linker_sys::jni::local_frame();
        if script.on {
            script.run(game_activity_handle);
        }
        heartbeat.tick();
        stall.check();
        join.check();
        if script.on {
            script.report(policy);
        }
        if let Some(handle) = game_activity_handle {
            super::pump_input_events(handle);
            // Applied on the pump thread, the only one that has ever called the
            // engine's input natives. Nothing is queued unless
            // `CORDIAL_DEV_CONTROL` is set or the VR keyboard is typing.
            crate::devctl::apply_queued(handle);
            seed_new_game(&mut game_seed);
            if script.redraw_requested {
                script.redraw_requested = false;
                super::input::deliver_surface_redraw(handle);
                tracing::info!(target: "instr", "t={:5.1}s onSurfaceRedrawNeededNative sent", script.seconds());
            }
            let observed = script.focus_override.or_else(super::backend_focused);
            report_focus(handle, observed, &mut focus_reported, &script);
            // The engine's idle throttle answers to `nativePassMouseMove`, not to
            // a held key, so a player walking without touching the mouse would be
            // throttled (`input::idle_keepalive`). Gated because the throttle is
            // wanted in the background, and `wl_keyboard.leave` sends no key-up,
            // so a held key stays in `KEYS_HELD`. What counts as background is
            // `input::ThrottleWhen`, by default "not visible".
            let visible = script.visible_override.or_else(super::backend_visible);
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
        let poll_timeout = next_poll_timeout(watching);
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

#[cfg(test)]
mod tests;
