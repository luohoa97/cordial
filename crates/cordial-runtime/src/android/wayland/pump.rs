//! Reading the display connection, and what the pump does on each tick.

use std::ffi::{c_int, c_void, CStr};
use std::sync::atomic::{AtomicBool, Ordering};

use super::drag_hold::CAMERA_BUTTONS;
use super::lock_state::LOCK;
use super::placement::{take_pending_note, take_pending_title_bar, INSTR_QUEUE_COMMITS, INSTR_SET_POSITIONS};
use super::protocol::WlInterface;
use super::{current, WaylandWindow};

// -------------------------------------------------------------------- pump
//
// Mirrors `window.rs`'s X11 pump: must never block, since it runs inside
// `looper::pump`'s bounded timeout loop on the thread that also owns the
// engine's message pump.

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}
const POLLIN: i16 = 0x001;

// Same `*mut c_void` signature reasoning as `window.rs`'s own `poll` extern:
// two `extern "C" fn poll` declarations with different signatures anywhere in
// the crate trip `clashing_extern_declarations`, since both ultimately bind
// the one process-wide C symbol bionic's emulated libc also declares.
extern "C" {
    fn poll(fds: *mut c_void, nfds: u64, timeout_ms: c_int) -> c_int;
}

pub fn instr_geometry() -> String {
    let Some(w) = current() else { return "no-wayland-window".into() };
    format!(
        "rect={:?} placed={:?} setpos={} qcommit={}",
        w.host.0.content_rect(),
        *w.placed_at.lock().unwrap_or_else(|e| e.into_inner()),
        INSTR_SET_POSITIONS.load(Ordering::Relaxed),
        INSTR_QUEUE_COMMITS.load(Ordering::Relaxed),
    )
}

/// Close the window from inside the process, for `looper::pump`'s scripted
/// timeline — the only way to test the close-to-exit path without a human
/// clicking, and without going anywhere near the developer's session.
///
/// `gtk_window_close` is a faithful stand-in for the close button rather than a
/// shortcut past it: the compositor's `xdg_toplevel.close` reaches GTK as a
/// `GDK_DELETE` event, GTK turns that into the window's `close-request` signal,
/// and `gtk_window_close` emits *that same signal*. Both end in the default
/// handler destroying the window, which is what `window_closed` observes. What
/// it does not cover is the compositor's half — that the close event arrives at
/// GTK at all — which is GTK's own well-travelled code and not something
/// Cordial could break.
pub fn instr_close_window() {
    use gtk4::prelude::GtkWindowExt;
    if let Some(w) = current() {
        tracing::info!(target: "instr", "closing the window");
        w.host.0.window().close();
    }
}

/// Drive fullscreen without a click, from `looper::pump`'s scripted timeline.
/// `gtk_window_fullscreen` is a request to the compositor made by this client
/// about its own window, so it exercises the same configure path a dragged
/// edge does without going anywhere near the developer's session.
pub fn instr_set_fullscreen(on: bool) {
    if let Some(w) = current() {
        w.host.0.set_fullscreen(on);
    }
}

impl WaylandWindow {
    fn pump(&self, handle: i64) {
        self.active_handle.store(handle, Ordering::Relaxed);
        if super::input::keyboard_report_enabled() {
            let (gw, gh, _) = self.geometry();
            super::input::report_keyboard_state((gw, gh));
        }
        self.pump_window(true);
    }

    /// Run GTK and the display connection with no GameActivity to deliver to.
    ///
    /// `--app-bridge` starts the engine without one, and GTK's main loop was
    /// only ever iterated from [`Self::pump`], which needs a handle, so under
    /// it the window never ran at all: no header-bar clicks, no move or resize,
    /// and the canvas left at its first guessed rectangle, overlapping the
    /// title bar.
    ///
    /// **The text editor runs here too, because nothing it needs is
    /// GameActivity's.** This used to skip the IME and text-overlay syncs on
    /// the belief that they asked GameActivity natives. They do not: focus is
    /// `NativeGLJavaInterface.showKeyboard`, geometry is `nativeGetTextBoxInfo`
    /// and the typed text goes back through `syncTextboxTextAndCursorPosition2`,
    /// all plain JNI. Skipping them is what made a focused box untypeable under
    /// `--app-bridge`: `pass_key_event` withholds character keys from a focused
    /// box because the editor is meant to own them, and the editor was never
    /// placed, so every letter went nowhere. Only pointer lock stays off, as a
    /// decision about the headset rather than a dependency -- see
    /// [`Self::pump_window`].
    fn pump_without_engine(&self) {
        self.pump_window(false);
    }

    /// `engine` is whether a GameActivity is driving this pump. It gates only
    /// pointer lock: under `--app-bridge` the window shows a mirror of the
    /// left eye, and capturing the desktop pointer into it on the engine's say
    /// is untested against a headset session, so it is left as it was.
    fn pump_window(&self, engine: bool) {
        // GTK's main loop does not get a thread of its own. It is iterated
        // here, on the thread that ran `gtk_init`, from inside the engine's
        // own message pump — which is what makes the header bar's buttons,
        // hover states and the compositor's resize handshake work at all,
        // since nothing else in this process ever runs a `GMainLoop`.
        //
        // The cost is that GTK's responsiveness is bounded by how often
        // `looper::pump` comes round: every 50ms when idle, every 8ms while
        // focused and recently used, or immediately on any traffic on the
        // display connection. The display connection is exactly where a click
        // on the header bar arrives, so only the idle case waits.
        // A live title-bar change, applied here because this is the GTK thread.
        if let Some(choice) = take_pending_title_bar() {
            self.host.0.set_title_bar(choice);
            tracing::info!(target: "wayland", "title bar: now {choice:?}");
        }
        let pump_started = std::time::Instant::now();
        self.host.0.pump();
        let gtk_ms = pump_started.elapsed().as_millis() as u64;
        // The close button destroys the toplevel inside the `pump` just above,
        // and the surface proxies below go with it. `looper::pump` only learns
        // of the close from `window_closed` on its next turn, so without this
        // the geometry sync marshalled onto a freed proxy first: SIGSEGV in
        // `wl_argument_from_va_list` under `sync_canvas_geometry`, caught with
        // gdb on a window closed in a nested sway. The launcher reported that
        // as a crash every time somebody closed the game.
        // Recorded on every exit below, or a pump that returned early would
        // leave the previous one's numbers standing.
        let _phases = PumpPhases { started: pump_started, gtk_ms };
        if self.host.0.wl_surface().is_none() {
            return;
        }
        if let Some(text) = take_pending_note() {
            self.host.0.show_note(&text);
        }
        *self.focused_seen.lock().unwrap_or_else(|e| e.into_inner()) = self.host.0.focused();
        self.sync_canvas_geometry();
        self.sync_ime_focus();
        self.sync_text_overlay();
        // Every tick, not only on the edges: a lowering waits for GTK to commit
        // a frame and is decided here, and one that timed out is retried here.
        self.reconcile_stacking();
        if !engine {
            self.read_display();
            self.reconcile_pointer_buttons();
            return;
        }
        // Polled rather than driven by an event, because the engine's own
        // request for a locked centre is a *getter* — `nativeGetMainWindow
        // IsMouseLockedCenter` — with nothing that calls out when it changes.
        // Once per pump is roughly 20 times a second when idle, and as often as
        // input arrives while the player is using the mouse, which is a JNI
        // call and an atomic load against a decision a person makes a few times
        // a minute. `sync_pointer_lock_inner` reuses an answer under 16 ms old.
        self.sync_pointer_lock();
        self.read_display();
        if !LOCK.active() && (LOCK.requested() || self.pointer_buttons.load(Ordering::Relaxed) & CAMERA_BUTTONS != 0) {
            let (x, y) = self.pointer_position();
            super::input::MOUSE_MOTION.flush_stale(x, y, 8);
        }
        self.reconcile_pointer_buttons();
    }

    fn read_display(&self) {
        // The documented thread-safe idiom for a `wl_display` connection that
        // more than one thread touches — and more than one does: Mesa's own
        // Wayland EGL winsys reads and writes this exact connection from
        // whichever thread calls `eglSwapBuffers`/creates buffers, since
        // `egl_get_display` (in `native_window`) hands it *this* display rather than
        // letting it open a second, unrelated one. `prepare_read` reserves
        // the right to be the next reader; if something else already holds
        // that reservation, back off to dispatching whatever is already
        // queued rather than contending for the socket.
        //
        // GDK is now a third party to the same connection — it owns it — and
        // uses this same idiom from its own `GSource`. That is why this stays
        // exactly as it was rather than being replaced by "let GTK do the
        // reading": the reservation is what makes two readers safe, and
        // `self.host.0.pump()` above having just run means the usual outcome
        // here is a `prepare_read` that succeeds with nothing left to read.
        //
        // SAFETY: `self.display` is live for the process's lifetime.
        if unsafe { (self.wl.prepare_read)(self.display) } != 0 {
            unsafe { (self.wl.dispatch_pending)(self.display) };
            return;
        }
        unsafe { (self.wl.flush)(self.display) };

        let mut pfd = PollFd { fd: self.conn_fd, events: POLLIN, revents: 0 };
        // SAFETY: `pfd` is a live value for the call; a 0ms timeout makes
        // this a pure non-blocking check, exactly as in `window.rs`.
        let ready = unsafe { poll(&mut pfd as *mut PollFd as *mut c_void, 1, 0) };
        if ready > 0 {
            // SAFETY: `prepare_read` above succeeded, so this is the read it
            // reserved.
            unsafe { (self.wl.read_events)(self.display) };
        } else {
            // SAFETY: as above — cancels the reservation instead of using it.
            unsafe { (self.wl.cancel_read)(self.display) };
        }
        unsafe { (self.wl.dispatch_pending)(self.display) };
        self.report_display_error();
    }

    /// Say what killed the connection, once, in Cordial's own words.
    ///
    /// A session was lost to nothing but this, on a signed-in home page:
    ///
    /// ```text
    /// Gdk-Message: 14:10:43.968: Error 71 (Protocol error) dispatching to Wayland display.
    /// ```
    ///
    /// GDK prints that from `_gdk_wayland_display_queue_events` and then calls
    /// `_exit(1)`, so it is the last line there is. It names an errno and
    /// nothing else — not the interface, not the object, not the reason —
    /// and 71 is `EPROTO`, which means the *compositor* rejected something
    /// this client sent.
    ///
    /// The description of *what* it rejected is recovered elsewhere, by
    /// [`cordial_window::host_window`]'s GDK-domain log handler; read that
    /// function's comment first, because it is the one that actually works.
    /// This is the second net, and a poor one: whichever side pulls the error
    /// off the socket dispatches it, and when GDK does, it exits before this
    /// ever runs. Measured with a deliberate bad `bind`, GDK won 3 times out of
    /// 3 — so **the absence of this line means nothing**. What it adds when it
    /// does win is the interface and protocol error code in Cordial's own
    /// voice, and coverage of the non-`EPROTO` case, where libwayland itself
    /// gave up on an event and GDK's line would report a meaningless errno.
    ///
    /// Deliberately not a panic. The display is already unusable and every
    /// later request is discarded, so there is nothing to salvage; the point is
    /// only that the next person gets the object and the code.
    fn report_display_error(&self) {
        // SAFETY: `self.display` is live for the process's lifetime, and both
        // calls are pure reads of state libwayland already recorded.
        let err = unsafe { (self.wl.get_error)(self.display) };
        if err == 0 {
            return;
        }
        if DISPLAY_ERROR_REPORTED.swap(true, Ordering::Relaxed) {
            return;
        }
        let mut interface: *const WlInterface = std::ptr::null();
        let mut id: u32 = 0;
        let code = unsafe { (self.wl.get_protocol_error)(self.display, &mut interface, &mut id) };
        // 71 is EPROTO: the compositor sent `wl_display.error`, and then
        // `interface`/`id`/`code` are populated. Any other errno means
        // libwayland itself gave up — a malformed or unknown event, most
        // likely an opcode past the end of one of the hand-written tables at
        // the `protocol` module — and they are not.
        let name = if interface.is_null() {
            "(none)".to_string()
        } else {
            // SAFETY: a `wl_interface` libwayland owns; `name` is a static C
            // string in whichever table declared it.
            unsafe { CStr::from_ptr((*interface).name) }.to_string_lossy().into_owned()
        };
        tracing::error!(
            target: "wayland",
            "the display connection is dead (errno {err}); \
             compositor error on {name}#{id}, code {code}. \
             The compositor's own description of it is on stderr just above this line."
        );
    }
}

/// Hands the pump's timings to `input::note_pump_phases` when the pump ends, by
/// whatever return it takes.
struct PumpPhases {
    started: std::time::Instant,
    gtk_ms: u64,
}

impl Drop for PumpPhases {
    fn drop(&mut self) {
        super::input::note_pump_phases(self.gtk_ms, self.started.elapsed().as_millis() as u64);
    }
}

/// So that a dead connection is described once rather than on every pump tick
/// for however many ticks happen before the process goes.
static DISPLAY_ERROR_REPORTED: AtomicBool = AtomicBool::new(false);

/// Whether `libwayland`'s default event queue already holds undispatched events
/// read off the socket by another consumer on the shared `wl_display` (such as
/// Mesa Vulkan/EGL WSI on the render thread).
///
/// `epoll_wait` only observes unread bytes in the kernel socket, so events
/// already pulled into userspace via `wl_display_read_events` would otherwise
/// wait until the looper's idle poll timeout expires.
pub fn has_pending_events() -> bool {
    let Some(w) = current() else {
        return false;
    };
    // SAFETY: `w.display` is live for the process's lifetime, and
    // `prepare_read` / `cancel_read` are thread-safe by libwayland contract.
    if unsafe { (w.wl.prepare_read)(w.display) } == 0 {
        unsafe { (w.wl.cancel_read)(w.display) };
        false
    } else {
        true
    }
}

pub fn pump_input_events(handle: i64) {
    super::input::note_pump_tick();
    if let Some(w) = current() {
        w.pump(handle);
    }
}

/// [`WaylandWindow::pump_without_engine`], for a run with no GameActivity.
pub fn pump_window_only() {
    if let Some(w) = current() {
        w.pump_without_engine();
    }
}
