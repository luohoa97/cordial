//! The pointer lock: hiding the cursor, grabbing the pointer and letting go.

use std::ffi::{c_char, c_long};
use std::sync::OnceLock;

use super::xlib::{XColor, XEventBuf, Xlib};
use super::{Display, HostWindow, Window};
use crate::android::input::{self, BUTTON_SECONDARY, BUTTON_TERTIARY};

/// `PointerMotionMask`, from X.h.
const POINTER_MOTION_MASK: c_long = 0x40;

/// X11 pointer capture state.
///
/// This backend has no relative-pointer protocol, so it uses XGrabPointer and
/// XWarpPointer and derives dx/dy from MotionNotify events around a fixed
/// centre.
pub(super) struct PointerLockState {
    pub(super) locked: bool,
    pub(super) ignore_next_warp: bool,
    /// Where the last locked `MotionNotify` put the pointer. Deltas are taken
    /// from this and not from the centre: see
    /// [`PointerLockState::locked_motion`].
    pub(super) last: (i32, i32),
    pub(super) centre: (i32, i32),
    saved_root: Option<(i32, i32)>,
}

/// What one locked `MotionNotify` turned out to be. See
/// [`PointerLockState::locked_motion`].
#[derive(Debug, PartialEq, Eq)]
pub(super) enum LockStep {
    /// The recentring warp landing back on the centre: not motion.
    Echo,
    /// The camera is owed this much.
    Real(i32, i32),
}

impl PointerLockState {
    /// Decide what one locked `MotionNotify` means, and what the camera is owed.
    ///
    /// **Deltas are from the previous event's position, not the centre.** The
    /// recentring warp is only a request, and events already queued carry the
    /// pre-warp path, so measuring them from the centre counts movement again in
    /// each one (the camera snap in #41). The warp's echo, landing on the
    /// centre, is the one event that is not motion. Motion from before the lock
    /// is purged from the queue by `lock_pointer`.
    pub(super) fn locked_motion(&mut self, pos: (i32, i32)) -> LockStep {
        if pos == self.centre && self.ignore_next_warp {
            self.ignore_next_warp = false;
            self.last = self.centre;
            return LockStep::Echo;
        }
        let last = std::mem::replace(&mut self.last, pos);
        LockStep::Real(pos.0 - last.0, pos.1 - last.1)
    }

    pub(super) fn new() -> Self {
        Self { locked: false, ignore_next_warp: false, last: (0, 0), centre: (0, 0), saved_root: None }
    }
}

/// # Safety
/// `display` is open and `w` is a window on it.
pub(super) unsafe fn hide_host_cursor(xlib: &Xlib, display: Display, w: Window) {
    // SAFETY: `display` and `w` as this function requires; the bitmap and
    // colour are locals Xlib only reads during the call.
    unsafe {
        // Hide the host pointer over this window, since Roblox draws its own.
        // `XDefineCursor` is scoped to this window: never use a session-wide
        // route (`XFixesHideCursor`, a grab) here. `CORDIAL_SHOW_CURSOR=1` puts
        // it back.
        if std::env::var_os("CORDIAL_SHOW_CURSOR").is_none() {
            // A 1x1 all-zero bitmap used as both source and mask: no pixels are
            // drawn and none are opaque, which is the portable "no cursor".
            let blank: [c_char; 1] = [0];
            let pixmap = (xlib.create_bitmap_from_data)(display, w, blank.as_ptr(), 1, 1);
            if pixmap != 0 {
                let mut black = XColor { pixel: 0, red: 0, green: 0, blue: 0, flags: 0, pad: 0 };
                let cursor = (xlib.create_pixmap_cursor)(display, pixmap, pixmap, &mut black, &mut black, 0, 0);
                if cursor != 0 {
                    (xlib.define_cursor)(display, w, cursor);
                    tracing::debug!(target: "window", "host cursor hidden over the client window");
                } else {
                    tracing::warn!(target: "window", "could not create a blank cursor; host pointer stays visible");
                }
                // The cursor holds its own reference to the pixmap contents, so
                // the pixmap is freed now rather than leaked for the process.
                (xlib.free_pixmap)(display, pixmap);
            }
        }
    }
}

/// Whether the pointer lock should be held, given one pump's inputs, taken as
/// values so it can be tested without an X server.
///
/// Escape is not an input: it reaches the engine as any key does, Roblox opens
/// its menu, drops its request, and the lock follows.
pub(super) fn pointer_lock_decision(engine_wants: bool, buttons: i32, no_drag_lock: bool, force: bool) -> bool {
    const CAMERA_BUTTONS: i32 = BUTTON_SECONDARY | BUTTON_TERTIARY;
    let dragging = !no_drag_lock && (buttons & CAMERA_BUTTONS) != 0;
    engine_wants || dragging || force
}

impl HostWindow {
    /// Take or release the pointer to match what the engine and mouse ask for.
    /// Called at both ends of `pump_input_events`, so a release mid-drain
    /// ungrabs before the next frame.
    ///
    /// It duplicates Wayland's `sync_pointer_lock`, against ADR-024, because this
    /// backend computes deltas differently (warp and filter). ADR-028 plans to
    /// use `XI_RawMotion` and share the logic, keeping the warp path for servers
    /// that refuse `XIQueryVersion`, so `pointer_lock_decision` and
    /// `PointerLockState::locked_motion` are not where that work goes.
    pub(super) fn sync_pointer_lock(&self) {
        let engine_wants = input::engine_wants_pointer_lock() == Some(true);

        let buttons = self.input.lock().unwrap_or_else(|e| e.into_inner()).buttons;

        // Read once: this runs twice per input pump, and `var_os` scans the
        // whole environment under its lock each time. `wayland/pointer_lock.rs`
        // caches the same three.
        static SWITCHES: OnceLock<(bool, bool, bool)> = std::sync::OnceLock::new();
        let &(no_drag_lock, force, no_pointer_lock) = SWITCHES.get_or_init(|| {
            let on = |name| std::env::var_os(name).is_some();
            (on("CORDIAL_NO_DRAG_LOCK"), on("CORDIAL_FORCE_POINTER_LOCK"), on("CORDIAL_NO_POINTER_LOCK"))
        });

        if no_pointer_lock {
            self.release_pointer_lock();
            return;
        }

        let want = pointer_lock_decision(engine_wants, buttons, no_drag_lock, force);
        let held = self.pointer_lock.lock().unwrap_or_else(|e| e.into_inner()).locked;

        if want && !held {
            self.lock_pointer();
        } else if !want && held {
            self.release_pointer_lock();
        }
    }

    fn lock_pointer(&self) {
        let (width, height, _) = self.geometry();

        if width <= 0 || height <= 0 {
            return;
        }

        let centre = (width / 2, height / 2);
        // SAFETY: the display lives for the process.
        let root = unsafe { (self.xlib.default_root_window)(self.display) };

        let mut root_return = 0;
        let mut child_return = 0;
        let mut root_x = 0;
        let mut root_y = 0;
        let mut win_x = 0;
        let mut win_y = 0;
        let mut mask = 0;

        // SAFETY: as above, and every out-pointer is a live local.
        let queried = unsafe {
            (self.xlib.query_pointer)(
                self.display,
                root,
                &mut root_return,
                &mut child_return,
                &mut root_x,
                &mut root_y,
                &mut win_x,
                &mut win_y,
                &mut mask,
            )
        };

        let saved_root = if queried != 0 { Some((root_x, root_y)) } else { None };

        // X11 CurrentTime is 0.
        // owner_events = True
        // pointer_mode = GrabModeAsync
        // keyboard_mode = GrabModeAsync
        // SAFETY: the display and window live for the process.
        let result = unsafe {
            (self.xlib.grab_pointer)(self.display, self.window, 1, 0x4 | 0x8 | 0x40, 1, 1, self.window, 0, 0)
        };

        if result != 0 {
            // Logged whatever `trace_mouse()` says: a refused grab is a real
            // failure of the lock the user asked for.
            tracing::warn!(target: "window", "X11 pointer lock was refused (XGrabPointer={result})");
            return;
        }

        {
            let mut state = self.pointer_lock.lock().unwrap_or_else(|e| e.into_inner());

            state.locked = true;
            state.ignore_next_warp = true;
            state.last = centre;
            state.centre = centre;
            state.saved_root = saved_root;
        }

        // SAFETY: as above, and `scratch` is larger than an `XEvent`.
        unsafe {
            (self.xlib.warp_pointer)(self.display, 0, self.window, 0, 0, 0, 0, centre.0, centre.1);
            (self.xlib.flush)(self.display);
            // Discard all motion queued before the warp took effect: it cannot
            // be told from real movement by position (#41). `XSync` puts it all
            // in our queue; discarding a fixed number leaked longer backlogs.
            (self.xlib.sync)(self.display, 0);
            let mut scratch = XEventBuf::new();
            let mut purged = 0u32;
            while (self.xlib.check_mask_event)(self.display, POINTER_MOTION_MASK, scratch.as_mut_ptr()) != 0 {
                purged += 1;
            }
            // The echo, if there was one, went with them.
            let mut state = self.pointer_lock.lock().unwrap_or_else(|e| e.into_inner());
            state.ignore_next_warp = false;
            if input::trace_mouse() {
                tracing::trace!(target: "input::mouse", "X11 pointer lock: discarded {purged} motion event(s) queued before the grab");
            }
        }

        input::MOUSE_MOTION.reset();

        if input::trace_mouse() {
            tracing::trace!(target: "input::mouse",
                "X11 pointer lock acquired at ({}, {})",
                centre.0,
                centre.1
            );
        }
    }

    pub(super) fn release_pointer_lock(&self) {
        let (was_locked, saved_root) = {
            let mut state = self.pointer_lock.lock().unwrap_or_else(|e| e.into_inner());

            let was_locked = state.locked;
            let saved_root = state.saved_root.take();

            state.locked = false;
            state.ignore_next_warp = false;
            state.centre = (0, 0);

            (was_locked, saved_root)
        };

        if !was_locked {
            return;
        }

        // SAFETY: the display and window live for the process.
        unsafe {
            // X11 CurrentTime is 0.
            (self.xlib.ungrab_pointer)(self.display, 0);

            if let Some((x, y)) = saved_root {
                let root = (self.xlib.default_root_window)(self.display);

                (self.xlib.warp_pointer)(self.display, root, root, 0, 0, 0, 0, x, y);
            }

            (self.xlib.flush)(self.display);
        }

        input::MOUSE_MOTION.reset();
        // See the matching call in `lock_pointer` for why this is here too.

        if input::trace_mouse() {
            tracing::trace!(target: "input::mouse", "X11 pointer lock released");
        }
    }
}
