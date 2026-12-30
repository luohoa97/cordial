//! Reading the display connection, and what the pump does on each tick.

use std::ffi::{c_int, c_void, CStr};
use std::sync::atomic::{AtomicBool, Ordering};

use super::drag_hold::CAMERA_BUTTONS;
use super::lock_state::LOCK;
use super::placement::{take_pending_title_bar, INSTR_QUEUE_COMMITS, INSTR_SET_POSITIONS};
use super::protocol::WlInterface;
use super::{current, WaylandWindow};

// -------------------------------------------------------------------- pump
//
// Like `x11`'s pump it must never block: it runs inside `looper::pump`'s
// timeout loop on the engine's message pump thread.

#[repr(C)]
struct PollFd {
    fd: c_int,
    events: i16,
    revents: i16,
}
const POLLIN: i16 = 0x001;

// `*mut c_void` as in `x11`, or two `poll` externs trip
// `clashing_extern_declarations`.
unsafe extern "C" {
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
/// timeline. `gtk_window_close` emits the same `close-request` as the close
/// button.
pub fn instr_close_window() {
    use gtk4::prelude::GtkWindowExt;
    if let Some(w) = current() {
        tracing::info!(target: "instr", "closing the window");
        w.host.0.window().close();
    }
}

/// Drive fullscreen without a click, from the scripted timeline.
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

    /// Run GTK and the display with no GameActivity, for `--app-bridge`, or the
    /// window never runs at all.
    ///
    /// The text editor runs here too, since focus, geometry and text are plain
    /// JNI. Without it a focused box is untypeable, because `pass_key_event`
    /// withholds character keys for the editor. Only pointer lock stays off (see
    /// [`Self::pump_window`]).
    fn pump_without_engine(&self) {
        self.pump_window(false);
    }

    /// `engine`: a GameActivity is driving. Gates only pointer lock, since
    /// capturing into an `--app-bridge` headset mirror is untested.
    fn pump_window(&self, engine: bool) {
        // GTK has no thread of its own: its main loop is iterated here, on the
        // `gtk_init` thread, so header bar clicks and resizes wait at most one
        // `looper::pump` turn.
        // A live title-bar change, applied here because this is the GTK thread.
        if let Some(choice) = take_pending_title_bar() {
            self.host.0.set_title_bar(choice);
            tracing::info!(target: "wayland", "title bar: now {choice:?}");
        }
        let pump_started = std::time::Instant::now();
        self.host.0.pump();
        let gtk_ms = pump_started.elapsed().as_millis() as u64;
        // Recorded on every exit, or an early return leaves old numbers.
        //
        // The close button destroys the toplevel inside the `pump` above, and
        // the geometry sync would then marshal onto a freed proxy (SIGSEGV).
        let _phases = PumpPhases { started: pump_started, gtk_ms };
        if self.host.0.wl_surface().is_none() {
            return;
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
        // Polled, because the engine's locked-centre request is a getter with no
        // notification. `sync_pointer_lock_inner` reuses an answer under 16 ms
        // old.
        self.sync_pointer_lock();
        self.read_display();
        if !LOCK.active() && (LOCK.requested() || self.pointer_buttons.load(Ordering::Relaxed) & CAMERA_BUTTONS != 0) {
            let (x, y) = self.pointer_position();
            super::input::MOUSE_MOTION.flush_stale(x, y, 8);
        }
        self.reconcile_pointer_buttons();
    }

    fn read_display(&self) {
        // The thread-safe idiom for a shared `wl_display`: Mesa reads and writes
        // it from the render thread and GDK from its `GSource`. `prepare_read`
        // reserves the next read; if taken, dispatch what is queued. Do not
        // leave the reading to GTK instead.
        //
        // SAFETY: `self.display` is live for the process's lifetime.
        if unsafe { (self.wl.prepare_read)(self.display) } != 0 {
            // SAFETY: as above.
            unsafe { (self.wl.dispatch_pending)(self.display) };
            return;
        }
        // SAFETY: as above.
        unsafe { (self.wl.flush)(self.display) };

        let mut pfd = PollFd { fd: self.conn_fd, events: POLLIN, revents: 0 };
        // SAFETY: `pfd` is a live value for the call; a 0ms timeout makes
        // this a pure non-blocking check, exactly as in `x11`.
        let ready = unsafe { poll(&mut pfd as *mut PollFd as *mut c_void, 1, 0) };
        if ready > 0 {
            // SAFETY: `prepare_read` above succeeded, so this is the read it
            // reserved.
            unsafe { (self.wl.read_events)(self.display) };
        } else {
            // SAFETY: as above — cancels the reservation instead of using it.
            unsafe { (self.wl.cancel_read)(self.display) };
        }
        // SAFETY: as above, and the read reservation has been used or cancelled.
        unsafe { (self.wl.dispatch_pending)(self.display) };
        self.report_display_error();
    }

    /// Say what killed the connection, once: GDK's own line gives only an errno
    /// (71 is `EPROTO`) and then `_exit(1)`s:
    ///
    /// ```text
    /// Gdk-Message: Error 71 (Protocol error) dispatching to Wayland display.
    /// ```
    ///
    /// The working description comes from
    /// [`cordial_window::host_window`]'s GDK log handler. This is a second net:
    /// whoever reads the error dispatches it and GDK usually wins, so **the
    /// absence of this line means nothing**. Not a panic, as there is nothing to
    /// salvage.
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
        // SAFETY: as above, and both out-pointers are live locals.
        let code = unsafe { (self.wl.get_protocol_error)(self.display, &mut interface, &mut id) };
        // With `EPROTO` the compositor sent `wl_display.error` and these are
        // filled. Otherwise libwayland gave up, probably on an opcode past a
        // table in `protocol`.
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

/// Whether the default queue holds events another reader (Mesa on the render
/// thread) already took off the socket. `epoll_wait` cannot see those, and they
/// would wait out the idle timeout.
pub fn has_pending_events() -> bool {
    let Some(w) = current() else {
        return false;
    };
    // SAFETY: `w.display` is live for the process's lifetime, and
    // `prepare_read` / `cancel_read` are thread-safe by libwayland contract.
    if unsafe { (w.wl.prepare_read)(w.display) } == 0 {
        // SAFETY: cancels the reservation `prepare_read` just made.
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
