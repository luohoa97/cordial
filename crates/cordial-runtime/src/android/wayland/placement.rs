//! Sizing, placing and stacking the canvas subsurface, and the title bar choice.

use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU8, Ordering};
use std::sync::{Mutex, TryLockError};

use super::pointer::{canvas_scale, to_pixels};
use super::protocol::{
    VIEWPORT_SET_DESTINATION, WL_COMPOSITOR_CREATE_REGION, WL_MARSHAL_FLAG_DESTROY, WL_REGION_ADD, WL_REGION_DESTROY,
    WL_SUBSURFACE_PLACE_ABOVE, WL_SUBSURFACE_PLACE_BELOW, WL_SUBSURFACE_SET_POSITION, WL_SURFACE_COMMIT,
    WL_SURFACE_SET_OPAQUE_REGION,
};
use super::{instr_on, WaylandWindow};

/// The control for the redraw nudge in [`WaylandWindow::apply_resize`], so the
/// change can be shown to move the number in the same session rather than
/// across two builds.
fn redraw_nudge_disabled() -> bool {
    static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *OFF.get_or_init(|| std::env::var_os("CORDIAL_NO_REDRAW_NUDGE").is_some())
}

/// Keeps Cordial's own commits of the engine's surface out of the middle of a
/// present.
///
/// The driver stages a frame with several requests (explicit sync points,
/// buffer, damage) and then commits. A commit from the main thread between two
/// of them sends half a frame, and with explicit sync that is a protocol error
/// which ends the client: "Release or Acquire point set but no buffer
/// attached", seen while toggling fullscreen on Mutter.
///
/// The main thread never waits. If a present is running, the thread making it
/// sends the commit when the driver is done.
struct CanvasCommits {
    presenting: Mutex<()>,
    owed: AtomicBool,
}

static CANVAS_COMMITS: CanvasCommits = CanvasCommits::new();

impl CanvasCommits {
    const fn new() -> Self {
        CanvasCommits { presenting: Mutex::new(()), owed: AtomicBool::new(false) }
    }

    fn owe(&self) {
        self.owed.store(true, Ordering::SeqCst);
    }

    /// Send the owed commit, unless a present is running. The presenting thread
    /// calls this again when it is done, and the main thread on its next pump.
    fn settle(&self, commit: impl FnOnce()) {
        if !self.owed.load(Ordering::SeqCst) {
            return;
        }
        let _free = match self.presenting.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return,
        };
        if self.owed.swap(false, Ordering::SeqCst) {
            commit();
        }
    }

    fn present<R>(&self, present: impl FnOnce() -> R, commit: impl FnOnce()) -> R {
        let rc = {
            let _busy = self.presenting.lock().unwrap_or_else(|e| e.into_inner());
            present()
        };
        self.settle(commit);
        rc
    }
}

/// Run a driver call that commits the engine's surface: a Vulkan present or an
/// EGL swap. Every such call goes through here; see [`CanvasCommits`].
pub(crate) fn present_canvas<R>(present: impl FnOnce() -> R) -> R {
    CANVAS_COMMITS.present(present, || {
        if let Some(w) = super::current() {
            w.commit_canvas();
        }
    })
}

impl WaylandWindow {
    /// A resize GTK has already settled.
    ///
    /// The configure/ack handshake ADR-011 chose Wayland *for* still happens;
    /// it just happens in GTK now, which is the point of handing it the
    /// toplevel. By the time the content widget's allocation changes, the
    /// compositor and GTK have agreed on the new size, so this is the
    /// downstream half only: resize the EGL window if one exists, and tell the
    /// engine. Mirrors `window.rs::dispatch_configure`.
    fn apply_resize(&self, width: i32, height: i32) {
        // TEMPORARY INSTRUMENTATION -- not for commit. `CORDIAL_INSTR=1`.
        //
        // The early return below is the thing issue #7 needs measured, and
        // until now it was silent: the existing `instr: surface_resized` lines
        // sit *after* it, so "apply_resize was never called with the fullscreen
        // size" and "it was called and returned without doing anything" looked
        // identical in a log. Those want opposite fixes.
        if instr_on() {
            tracing::info!(target: "instr", "apply_resize(entry) requested {width}x{height} logical");
        }
        if width <= 0 || height <= 0 {
            if instr_on() {
                tracing::info!(target: "instr", "apply_resize(reject) non-positive {width}x{height}");
            }
            return;
        }
        // GTK hands over logical units; from here down it is physical pixels.
        let scale = canvas_scale(&self.host.0, self.viewport);
        let (pixel_width, pixel_height) = (to_pixels(width, scale), to_pixels(height, scale));
        self.scale.store(scale.to_bits(), Ordering::Relaxed);
        let format = {
            let mut g = self.buffers.lock().unwrap_or_else(|e| e.into_inner());
            if g.width == pixel_width && g.height == pixel_height {
                if instr_on() {
                    tracing::info!(
                        target: "instr",
                        "apply_resize(early-return) already {}x{}; geometry() stays stale",
                        g.width, g.height
                    );
                }
                return;
            }
            if instr_on() {
                tracing::info!(
                    target: "instr",
                    "apply_resize(accept) {}x{} -> {pixel_width}x{pixel_height} (scale {scale})",
                    g.width, g.height
                );
            }
            g.width = pixel_width;
            g.height = pixel_height;
            g.format
        };
        // `config::set_screen` is otherwise only called once, right after the
        // window first opens (`load.rs`), so `AConfiguration` kept answering
        // the launch size through every later resize -- fullscreen included --
        // while the render surface below tracked the real one. Same gap as
        // `window.rs::dispatch_configure`'s X11 path, closed the same way;
        // see that function's doc comment for what this does and does not
        // fix. Deliberately before the EGL resize, matching `load.rs`'s own
        // ordering of "tell the engine what the screen is" before "hand it
        // the surface".
        super::set_screen_px(pixel_width, pixel_height);
        let egl_win = *self.egl_window.lock().unwrap_or_else(|e| e.into_inner());
        if let (Some(egl), false) = (&self.egl, egl_win.is_null()) {
            // SAFETY: `egl_win` was created by `wl_egl_window_create` and is
            // still live (never destroyed for the process's lifetime, same
            // as everything else in this single-window runtime).
            unsafe { (egl.resize)(egl_win, pixel_width, pixel_height, 0, 0) };
        }
        let handle = self.active_handle.load(Ordering::Relaxed);
        if instr_on() {
            tracing::info!(target: "instr", "surface_resized -> {pixel_width}x{pixel_height}");
        }
        if handle != 0 {
            if let Err(e) =
                cordial_linker_sys::game_activity::surface_resized(handle, format, pixel_width, pixel_height)
            {
                super::trace(format_args!("wayland: surface resize failed: {e}"));
            }
        }
        if instr_on() {
            tracing::info!(target: "instr", "surface_resized {pixel_width}x{pixel_height} returned");
        }
        // Nudge the engine to repaint *now*, because a resized surface it has
        // not drawn into yet is visible, not merely stale.
        //
        // `set_position` latches on the parent commit above and takes effect
        // immediately; the engine's buffer only changes size when the engine
        // next renders. Between the two the compositor shows a buffer of the
        // old size at the new position, and nothing clips a subsurface to its
        // parent. Reported symptom, restoring from fullscreen: "it restores
        // position first, which means it takes up that space on the second
        // monitor, then redraw kicks in and puts the size back in its place."
        // The lag is the measured part. On this run the engine
        // re-queried surface caps 3 log lines after an accepted resize but did
        // not recreate the swapchain for another 5 pumps, and on one transition
        // not for 20 — roughly 250ms to a second at the idle pump interval.
        //
        // This is `onSurfaceRedrawNeededNative`, which `sync_canvas_geometry`
        // records as having been tried and not helped. That attempt called it
        // every pump, and judged it on `vkQueuePresentKHR` counts over an idle
        // 240-second run — the one measurement this project has established is
        // an idle throttle rather than a frame rate, so it could not have shown
        // a difference either way. Here it fires only on a resize the engine
        // has just been told about, and the measurement is the pump distance
        // from accept to swapchain recreate, with `CORDIAL_NO_REDRAW_NUDGE=1`
        // as the control.
        //
        // **INFERRED.** That the nudge shortens the gap is reasoning, not a
        // result: the control has not been run yet, so this may turn out to be
        // as inert as the last attempt and should be deleted if it is. What is
        // measured is the gap itself, quoted above. The parent commit in
        // `sync_canvas_geometry` is the part that is confirmed.
        if handle != 0 && !redraw_nudge_disabled() {
            match cordial_linker_sys::game_activity::surface_redraw_needed(handle) {
                Ok(Some(())) => {}
                // The engine does not always have a native to call here; that
                // is not an error, it just means the nudge is unavailable.
                Ok(None) => {}
                Err(e) => super::trace(format_args!("wayland: redraw nudge failed: {e}")),
            }
            if instr_on() {
                tracing::info!(target: "instr", "redraw_needed sent after {width}x{height}");
            }
        }
    }

    /// Show the engine's surface at the content area's size.
    ///
    /// After a shrink the engine keeps presenting a buffer of the old size
    /// until it recreates its swapchain, 0.25 to 1 s later, and nothing clips a
    /// subsurface to its parent: the stale buffer hung past the window's edge,
    /// partly black. Measured on a 700 to 581 px drag, overshoot averaging
    /// 15 px and peaking at 42.
    ///
    /// FIXME (ACCURACY): until the engine catches up the stale frame is scaled
    /// to the new size rather than cropped, since the buffer's own size is not
    /// known here. A few pixels of distortion for a few frames.
    fn clamp_canvas_to_frame(&self, w: i32, h: i32) {
        if self.viewport.is_null() || w <= 0 || h <= 0 {
            return;
        }
        {
            let mut last = self.viewport_dest.lock().unwrap_or_else(|e| e.into_inner());
            if *last == (w, h) {
                return;
            }
            *last = (w, h);
        }
        // SAFETY: `viewport` is a live proxy for the process's lifetime and
        // `set_destination` is "ii".
        unsafe { (self.wl.marshal_flags)(self.viewport, VIEWPORT_SET_DESTINATION, std::ptr::null(), 1, 0, w, h) };
        CANVAS_COMMITS.owe();
    }

    /// Commit what [`Self::clamp_canvas_to_frame`] left pending. The engine's
    /// subsurface is desynchronised, so it applies at once.
    fn commit_canvas(&self) {
        // SAFETY: `surface` and `display` are live for the process's lifetime
        // and `commit` takes nothing.
        unsafe {
            (self.wl.marshal_flags)(self.surface, WL_SURFACE_COMMIT, std::ptr::null(), 1, 0);
            (self.wl.flush)(self.display);
        }
    }

    /// Keep the canvas over the window's content area.
    ///
    /// GTK owns the layout, so this reads the content widget's allocation
    /// rather than tracking a configure sequence of its own — the header bar's
    /// height, the window's CSD inset and every resize all arrive through the
    /// same one number pair. Called every pump; both halves are no-ops unless
    /// something actually moved, because `set_position` costs a parent repaint
    /// and `apply_resize` costs the engine a surface-changed callback.
    pub(super) fn sync_canvas_geometry(&self) {
        let Some((x, y, w, h)) = self.host.0.content_rect() else {
            // Say so, once per run of them. `content_rect` returns `None` for a
            // zero or negative allocation, and a compositor sending a 0x0
            // configure — "you choose your own size", which is legal — would
            // land here and leave the canvas at whatever it was, which is
            // exactly the reported fullscreen symptom: content painted at the
            // pre-fullscreen size in a fullscreen slot. Eight scripted
            // transitions across two runs never produced one, so if a hand-made
            // fullscreen does, this line is the difference and it is worth more
            // than another round of theorising about which call was missed.
            if !NO_CONTENT_RECT.swap(true, Ordering::Relaxed) {
                tracing::warn!(target: "wayland", "no content rectangle to place the canvas by");
            }
            return;
        };
        // Punch the canvas out of the parent's opaque and input regions, every
        // time the geometry moves. GTK recomputes both on a resize, so setting
        // them once at startup would be quietly undone by the first one -- and
        // the symptom of that is a canvas that stops taking clicks with nothing
        // on screen to say why.
        self.host.0.set_canvas_cutout(x, y, w, h);
        self.clamp_canvas_to_frame(w, h);
        CANVAS_COMMITS.settle(|| self.commit_canvas());

        // The other half of the same signal: a rectangle that came back after
        // there was none, and the size it came back with.
        if NO_CONTENT_RECT.swap(false, Ordering::Relaxed) {
            tracing::debug!(target: "wayland", "content rectangle is back, {w}x{h} at ({x}, {y})");
        }
        let moved = {
            let mut placed = self.placed_at.lock().unwrap_or_else(|e| e.into_inner());
            let moved = *placed != (x, y);
            *placed = (x, y);
            moved
        };
        // **The first placement has to happen even when nothing moved**, and
        // leaving that out rendered a white window for a whole session.
        //
        // `moved` compares against `placed_at`, which is this side's
        // bookkeeping of where the subsurface sits. The compositor has been
        // told nothing at that point: a `wl_subsurface` that has never been
        // `set_position`ed and never committed does not display, whatever this
        // struct believes about it. So a run whose geometry happens to match
        // the initial bookkeeping value on the very first sync skips the only
        // call that would have put the canvas on screen, and skips it for ever
        // -- every later sync also sees no movement.
        //
        // Observed 2026-08-22 on a hand-run `cordial-run`: the engine drew
        // 20,868 frames, the swapchain was created twice, and the stall
        // detector reported `rect=Some((25, 71, 1280, 721)) placed=(25, 71)
        // setpos=0 qcommit=0` -- our bookkeeping agreeing with itself while
        // Wayland had never heard of it.
        //
        // The shell path only ever worked by accident. It fits the window to a
        // monitor during bring-up, so the geometry changes, `moved` goes true
        // and the placement lands as a side effect of the resize. That is why
        // this survived: the launcher everybody uses papers over it, and only a
        // direct run whose geometry never changes shows it.
        let first = !EVER_PLACED.swap(true, Ordering::Relaxed);
        if moved || first {
            INSTR_SET_POSITIONS.fetch_add(1, Ordering::Relaxed);
            INSTR_QUEUE_COMMITS.fetch_add(1, Ordering::Relaxed);
            if instr_on() {
                tracing::info!(target: "instr", "set_position({x}, {y}) size={w}x{h}");
            }
            // SAFETY: `self.subsurface` is a live proxy for the process's
            // lifetime and `set_position`'s signature is "ii".
            unsafe {
                (self.wl.marshal_flags)(self.subsurface, WL_SUBSURFACE_SET_POSITION, std::ptr::null(), 1, 0, x, y);
            }
            // Latched on the parent's commit, not ours — see `HostWindow::
            // queue_commit`.
            self.host.0.queue_commit();
            // ...and then commit the parent here as well, because *asking* GTK
            // to repaint is not the same as GTK repainting. `queue_draw` marks
            // the widget dirty; GTK4 still renders through GSK, and a frame
            // whose render node is unchanged produces no damage, no attach and
            // no `wl_surface.commit`. On a fullscreen transition nothing in
            // GTK's own content changes — the header bar draws identically —
            // so the request can be honoured with no commit at all, and the
            // `set_position` above stays pending indefinitely.
            //
            // That is issue #7. Everything Cordial records looks right, because
            // all of it is bookkeeping on this side: `content_rect` returns the
            // new rectangle, `placed_at` updates, `set_position` is marshalled,
            // `apply_resize` accepts and the swapchain follows. The one step
            // that is not ours — the parent commit that makes the position take
            // effect — is the one that does not happen. The reporter's
            // "alt-tabbing fixes it" is the proof: focus changes the header
            // bar's backdrop styling, which *is* real damage, so GTK commits
            // and the compositor applies a position that had been sitting
            // pending since the transition.
            //
            // Safe from here specifically because this runs on the thread that
            // ran `gtk_init`, immediately after `host.pump()` returned, so GTK
            // is between frames rather than part-way through staging one. A
            // commit with nothing attached applies pending subsurface state and
            // changes nothing else.
            //
            // SAFETY: `self.parent_surface` is GTK's toplevel `wl_surface`,
            // live for the process's lifetime, and `commit` takes no arguments.
            unsafe {
                (self.wl.marshal_flags)(self.parent_surface, WL_SURFACE_COMMIT, std::ptr::null(), 1, 0);
            }
        }
        // `onSurfaceRedrawNeededNative` was tried here, on both halves of this
        // function, and **did not help** — see docs/analysis/log-window-graphics.md §1e. The reasoning
        // was that `window.rs` drives that native from the final X11 `Expose`
        // and this backend drives it from nowhere, so an idle engine has nothing
        // telling it the canvas moved. The measurement says the engine already
        // repaints on `surface_resized` by itself: over the idle fullscreen
        // cycle of two otherwise identical 240-second runs, presents totalled
        // ~75 without the call and ~74 with it. Left out rather than kept as a
        // plausible-sounding no-op.
        //
        // **It is called again now, and this paragraph must not be read as
        // saying otherwise.** `apply_resize`, two lines down, sends it once per
        // accepted resize rather than once per pump, and the comment there says
        // what is different about that and admits the control has not been run.
        // The sentence above is about the attempt that was withdrawn; someone
        // reading it as "nothing drives this native" would be wrong.
        self.apply_resize(w, h);
    }

    /// A web-view dialog just opened; make sure the engine's canvas is not
    /// compositing over it.
    ///
    /// See the `wayland` module doc's "A web-view dialog is invisible by default"
    /// section for the mechanism. Reference-counted rather than a flag: two
    /// dialogs can be open at once (the protocol has no rule against it), and
    /// the second one opening while the first is already up must not re-issue
    /// `place_below` -- doing so costs nothing functionally (the subsurface is
    /// already below), but it is not idempotent to *observe*, and a call site
    /// that fires on every open rather than only the 0-to-1 edge is a call
    /// site that will eventually be trusted to mean "just lowered it", which
    /// would be false the second time.
    pub fn webview_dialog_opened(&self) {
        self.open_web_view_dialogs.fetch_add(1, Ordering::SeqCst);
        self.reconcile_stacking();
        // **Claim the whole window for GTK while the dialog is up.**
        //
        // The parent's input region normally has the canvas rectangle punched
        // out of it, which is what lets a click over the game reach the engine
        // at all -- `host_window::refresh_input_region` has the measurement.
        // An `AdwDialog` draws inside that same toplevel and is centred over
        // the canvas, so without this its buttons sit in the engine's
        // rectangle and every click on them misses GTK entirely. That is the
        // reported "I cant click on the webview's items".
        //
        // Unconditional rather than gated on the 0-to-1 edge, and cheap: the
        // setter returns immediately when the flag has not changed.
        self.host.0.set_dialog_up(true);
        // A `relative_motion` sample can already be sitting in
        // `MOUSE_MOTION`, waiting for the `wl_pointer.motion` that
        // drains it, at the exact moment this runs -- this is invoked from a
        // GTK-thread closure answering the engine's own `openWindow`
        // (`load.rs`), asynchronous to whatever the pointer was doing.
        // `relative_pointer_motion`'s own `dialog_in_front` check stops
        // anything *more* from accumulating once the dialog is up, but does
        // nothing about a sample that got there first -- left alone, it
        // survives the whole dialog and is handed to the first real report
        // after `webview_dialog_closed`, applying movement from before the
        // dialog opened to a cursor position from after it. Called
        // unconditionally rather than gated on the 0-to-1 edge like the
        // stacking call above: a second dialog opening while the first is
        // still up finds nothing to forget, since the same early-return has
        // been stopping accumulation since the first one opened, so gating
        // this would add a condition with no observable effect.
        super::input::MOUSE_MOTION.forget_pending();
    }

    /// The mirror of [`Self::webview_dialog_opened`]: call once a dialog has
    /// closed. Only the last-close (1-to-0) edge raises the canvas back —
    /// with two dialogs open, closing one must leave the engine hidden behind
    /// whichever is still up.
    pub fn webview_dialog_closed(&self) {
        self.open_web_view_dialogs.fetch_sub(1, Ordering::SeqCst);
        self.reconcile_stacking();
        // Only on the last close. With two dialogs up, closing one must leave
        // the window claimed for the other -- the same edge the restack above
        // uses, and for the same reason.
        if self.open_web_view_dialogs.load(Ordering::SeqCst) == 0 {
            self.host.0.set_dialog_up(false);
        }
        // Nothing should have accumulated while a dialog was in front — see
        // `webview_dialog_opened` — but a last dialog closing is the same
        // kind of pointer-meaning boundary `pointer_enter`, `pointer_leave`
        // and the lock transitions already treat as one, and forgetting here
        // too costs nothing rather than trusting that invariant forever.
        super::input::MOUSE_MOTION.forget_pending();
    }
}

impl WaylandWindow {
    /// Bring the canvas's stacking in line with what wants it out of the way,
    /// one step at a time.
    ///
    /// **The canvas is lowered only once the compositor holds a GTK frame that
    /// can be seen through, and this is what waits for it -- issue #53.** The
    /// restack used to be issued straight after a 40 ms wait that logged its
    /// own failure and carried on. On a KWin session that produced a grey
    /// screen for as long as the box was focused: GTK never attached a buffer
    /// to the window surface in that time, so the compositor went on showing
    /// the last one, which was opaque, with the canvas now beneath it.
    ///
    /// Called on every edge (an editor or dialog appearing or leaving) and on
    /// every pump tick, because arming, waiting and retrying are spread over
    /// ticks rather than blocking one. The decision itself is
    /// [`cordial_host_core::stacking_gate::Gate`], which has the tests; this is
    /// the part that touches GTK and the wire.
    ///
    /// **Why not lower first and repair afterwards, or keep the window
    /// permanently transparent:** either leaves the compositor showing a stale
    /// opaque buffer if GTK stops presenting, and the second is the invisible
    /// window 5a295e3 had to fix. Waiting is the only ordering that fails to
    /// *the game staying visible*, with an editor that does not appear, which
    /// is a smaller fault than a screen that is grey until the box blurs.
    pub(super) fn reconcile_stacking(&self) {
        use cordial_host_core::stacking_gate::Step;
        let want_below =
            self.text_overlay_visible.load(Ordering::SeqCst) || self.open_web_view_dialogs.load(Ordering::SeqCst) > 0;
        let mut gate = self.stacking_gate.lock().unwrap_or_else(|e| e.into_inner());
        let committed = gate.is_arming() && self.host.0.present_probe_committed(self.presentation_reported);
        let step = gate.poll(want_below, std::time::Instant::now(), committed);
        // Released before anything below runs. `set_engine_stacking` calls
        // back into GTK, which can run a callback that reaches this function.
        drop(gate);
        match step {
            Step::Idle => {}
            Step::Arm => {
                self.host.0.arm_present_probe();
                if super::input::trace_text() {
                    tracing::trace!(target: "input::text", "wayland: canvas lowering armed, waiting for a GTK frame");
                }
            }
            Step::Lower => {
                // Legacy mode arrives here without having armed anything, and
                // keeps the old order: transparent, repaint, then restack.
                let prepared = self.host.0.is_probe_armed();
                if prepared {
                    tracing::debug!(
                        target: "wayland",
                        "GTK committed a frame ({}); lowering the canvas",
                        self.host.0.present_probe_report()
                    );
                    self.host.0.disarm_present_probe(false);
                }
                self.set_engine_stacking(false, prepared);
            }
            Step::GiveUp { attempt } => {
                let report = self.host.0.present_probe_report();
                self.host.0.disarm_present_probe(true);
                // The first, then every tenth: a GTK that is not presenting is
                // retried once a second for as long as the box has focus, and a
                // line each time would bury everything else in the log.
                if attempt == 1 || attempt % 10 == 0 {
                    tracing::warn!(
                        target: "wayland",
                        "GTK committed no frame within {} ms of being asked (attempt {attempt}; {report}); the canvas stays above the window so the game stays visible, and the editor cannot be seen until GTK presents. GSK_RENDERER=cairo takes GTK off the GL path if that is the cause",
                        cordial_host_core::stacking_gate::CONFIRM_TIMEOUT.as_millis(),
                    );
                }
            }
            Step::Cancel => self.host.0.disarm_present_probe(true),
            Step::Raise => self.set_engine_stacking(true, false),
        }
    }

    /// Reorder the engine's subsurface relative to `parent_surface` — the
    /// only other member of this window's subsurface stack, and so the only
    /// valid reference for `place_above`/`place_below` to name (see the
    /// opcode constants' own comment).
    ///
    /// `above = true` restores the default the subsurface was created with —
    /// engine compositing over GTK's content, correct for the ordinary case
    /// of no dialog open. `above = false` is the fix: GTK's content,
    /// including anything an `AdwDialog` drew into it, shows through instead.
    ///
    /// **Not to be called directly to lower.** [`Self::reconcile_stacking`]
    /// decides when that is safe; `prepared` says it has already made the
    /// window transparent and seen GTK commit a frame that way.
    ///
    /// Follows `sync_canvas_geometry`'s own fix for the same double-buffering
    /// hazard `set_position` has: the reorder is pending on the *subsurface*
    /// but does not take effect until the *parent's* next commit, and asking
    /// GTK to redraw (`queue_commit`) is not the same as GTK having redrawn
    /// (see that function's "issue #7" comment) — so this commits
    /// `parent_surface` directly as well, the same belt-and-braces the
    /// geometry sync already needed.
    fn set_engine_stacking(&self, above: bool, prepared: bool) {
        // The window has to stop painting its own background over the canvas
        // for a lowered engine to be visible at all -- punching the opaque
        // region is not enough, because GTK's pixels are still there. Measured:
        // region punched, background opaque, engine lowered, canvas completely
        // black. Paired here so the two can never disagree, and so the window
        // is only ever see-through while something is painting underneath it.
        // **Order matters, and getting it wrong costs a visible frame.**
        //
        // Going *down*, the background must already be transparent when the
        // restack lands: a CSS class change is honoured on GTK's next frame while
        // the restack and the parent commit below go out immediately, so
        // doing them in the written order hands the compositor "the canvas is
        // underneath now" together with a parent buffer that is still opaque.
        // The engine vanishes for exactly one frame and comes back when GTK
        // next paints -- reported as "once you press it, roblox disappears for
        // a frame then reappears". `reconcile_stacking` has established that
        // by the time `prepared` is true, and by more than a bounded wait.
        //
        // Going *up* the same reasoning runs backwards: restack first, and the
        // canvas is opaque and covering before the background stops being
        // transparent, so there is no frame where the desktop shows through.
        if !above && !prepared {
            // `CORDIAL_STACKING_GATE=off`: the ordering as it was before #53,
            // kept as the control for a before-and-after on one binary.
            self.host.0.set_canvas_see_through(true);
            self.host.0.repaint_now();
        }
        let opcode = if above { WL_SUBSURFACE_PLACE_ABOVE } else { WL_SUBSURFACE_PLACE_BELOW };
        // SAFETY: `self.subsurface` is a live proxy for the process's
        // lifetime; `self.parent_surface` is the only valid sibling reference
        // for a window with exactly one subsurface, and is itself a live
        // proxy for the process's lifetime. `place_above`/`place_below`'s
        // signature is "o" — one existing object argument, no new proxy
        // created, hence the null interface.
        unsafe {
            (self.wl.marshal_flags)(self.subsurface, opcode, std::ptr::null(), 1, 0, self.parent_surface);
        }
        self.host.0.queue_commit();
        if !above {
            // **Say what is actually opaque ourselves, in the same commit as
            // the restack -- not "nothing", the whole surface minus the
            // canvas.**
            //
            // Cordial already asks GDK for the canvas-shaped punch-out through
            // `HostWindow::refresh_opaque_region`, and the game still went
            // black in an experience with every other explanation eliminated
            // -- GTK painting (every descendant forced transparent), the CSS
            // class (instrumented identical), a stale region (fixed), frame
            // starvation (200ms of pumping). What none of those could rule out
            // is GDK recomputing its own region and committing it after ours,
            // because that happens inside GTK where this code cannot see.
            //
            // This used to send a blanket empty region here to remove the
            // question, which does remove it -- at the cost of telling the
            // compositor the header bar and every other pixel of the parent
            // are *also* possibly transparent, for as long as nothing
            // afterwards corrects it. GTK keeps painting the header bar
            // solidly regardless (`headerbar` is deliberately left out of the
            // `cordial-canvas-below` CSS class), so the visible result was a
            // header bar the compositor was free to blend with whatever is
            // behind the window -- reported as the title bar turning
            // translucent the instant a text box took focus, and it stayed
            // that way because nothing re-triggers a geometry sync while the
            // box remains focused and the window sits still.
            //
            // `HostWindow::opaque_region_rects` computes the exact same
            // corner-safe, canvas-subtracted shape `refresh_opaque_region`
            // asks GDK for, as plain rectangles, precisely so this raw send
            // does not have to choose between "trust GDK's timing" and "claim
            // nothing everywhere". An empty list (no canvas rectangle yet, no
            // window size) still means "claim nothing", the same fallback
            // `refresh_opaque_region` itself uses.
            //
            // SAFETY: `parent_surface` and `compositor` are GTK's own proxies,
            // live for the process's lifetime. `create_region`'s signature is
            // "n" -- one new-id, returned as the proxy. `add`'s is "iiii" --
            // four `int32`s, the rectangle. `set_opaque_region`'s is "?o" --
            // one nullable object. `destroy` takes no arguments and, combined
            // with `WL_MARSHAL_FLAG_DESTROY`, also frees the local proxy.
            let rects = self.host.0.opaque_region_rects();
            let region = if rects.is_empty() {
                std::ptr::null_mut()
            } else {
                // SAFETY: `compositor` is GTK's own bound proxy, live for the
                // process's lifetime. `create_region`'s signature is "n" -- one
                // new-id and no other argument -- so the returned pointer is
                // the new region proxy.
                let region = unsafe {
                    (self.wl.marshal_flags)(
                        self.compositor,
                        WL_COMPOSITOR_CREATE_REGION,
                        self.wl.region_interface,
                        1,
                        0,
                        std::ptr::null_mut::<c_void>(),
                    )
                };
                if !region.is_null() {
                    for (x, y, w, h) in rects {
                        // SAFETY: `region` was just created above and is not
                        // shared with anything else yet. `add`'s signature is
                        // "iiii" -- four `int32`s, the rectangle.
                        unsafe {
                            (self.wl.marshal_flags)(region, WL_REGION_ADD, std::ptr::null(), 1, 0, x, y, w, h);
                        }
                    }
                }
                region
            };
            // SAFETY: `parent_surface` is GTK's toplevel `wl_surface`, live for
            // the process's lifetime. `set_opaque_region`'s signature is "?o" --
            // one nullable object, and `region` is either that new proxy or
            // null, both valid spellings of the argument.
            unsafe {
                (self.wl.marshal_flags)(
                    self.parent_surface,
                    WL_SURFACE_SET_OPAQUE_REGION,
                    std::ptr::null(),
                    1,
                    0,
                    region,
                );
            }
            if !region.is_null() {
                // SAFETY: `region` is a live proxy this function alone created
                // and is about to stop using. `destroy` takes no arguments,
                // and `WL_MARSHAL_FLAG_DESTROY` frees the local proxy in the
                // same call as sending the request, so it is not touched again.
                unsafe {
                    (self.wl.marshal_flags)(
                        region,
                        WL_REGION_DESTROY,
                        std::ptr::null(),
                        1,
                        WL_MARSHAL_FLAG_DESTROY,
                        std::ptr::null_mut::<c_void>(),
                    );
                }
            }
        }
        // SAFETY: `self.parent_surface` is GTK's toplevel `wl_surface`, live
        // for the process's lifetime, and `commit` takes no arguments.
        unsafe {
            (self.wl.marshal_flags)(self.parent_surface, WL_SURFACE_COMMIT, std::ptr::null(), 1, 0);
        }
        // The other half of the ordering above: the canvas is back on top and
        // covering, so the background can stop being see-through without a
        // frame of desktop showing through behind it.
        if above {
            self.host.0.set_canvas_see_through(false);
        }
        tracing::debug!(
            target: "wayland",
            "engine subsurface placed {} the host window (web-view dialogs open: {})",
            if above { "above" } else { "below" },
            self.open_web_view_dialogs.load(Ordering::SeqCst),
        );
    }

    // **An empty input region on the canvas was tried here, and reverted.**
    //
    // 07564e2 gave the engine's subsurface an empty `wl_surface.set_input_region`
    // while a web-view dialog was up, on the theory that the canvas was eating
    // pointer events aimed at the dialog. What that produced was worse than
    // what it was meant to fix: a click anywhere over the canvas fell through
    // Cordial's window entirely and raised whatever was behind it -- reported
    // as "as soon as we press anything it selects the window behind and focuses
    // it ... my terminal gets focused".
    //
    // That is what an empty input region means. It does not say "give this to
    // the parent", it says "this surface is not present for input", and when
    // nothing else of the window claims that point the compositor gives the
    // click to the next window down. Lowering the canvas below the parent in
    // `set_engine_stacking` is already what routes a dialog's clicks to GTK.
    //
    // **The premise was never measured either.** "The canvas eats the clicks"
    // was inferred from a report and from reading this module. The likelier
    // reading now is that the original "I cant click on the webview's items"
    // was the invisible cursor -- fixed separately in the same commit -- making
    // it impossible to see what was being pointed at.
    //
    // Before reaching for this again, answer the question that was skipped:
    // does a click over a dialog reach GTK at all with the canvas merely
    // lowered? That is one `CORDIAL_LOG=input::mouse=trace` session.
    //
    // Nothing here is the text editor's path. `update_text_overlay` uses
    // `set_engine_stacking` and never touched this, so none of the above
    // reaches typing.
}

/// The title-bar choice a live change has asked for, or [`TITLE_BAR_UNSET`] when
/// none has and the launch environment still stands.
static TITLE_BAR: AtomicU8 = AtomicU8::new(TITLE_BAR_UNSET);
const TITLE_BAR_UNSET: u8 = u8::MAX;

/// Set by [`set_title_bar`] and cleared by the pump, which is the only thread
/// GTK objects may be touched from. The live socket's thread cannot call
/// `HostWindow::set_title_bar` itself, so it leaves the request here.
static TITLE_BAR_PENDING: AtomicBool = AtomicBool::new(false);

/// Ask for a different title bar on the game window (ADR-044). Takes effect on
/// the pump's next turn, which is at most a few tens of milliseconds away; a
/// request made before the window exists is applied when it first pumps.
pub fn set_title_bar(choice: cordial_host_core::title_bar::TitleBar) {
    TITLE_BAR.store(choice.index() as u8, Ordering::Relaxed);
    TITLE_BAR_PENDING.store(true, Ordering::Relaxed);
}

/// The title bar in force, for the live `get` reply: the last one asked for, or
/// the launch environment's if none has been.
pub fn current_title_bar() -> cordial_host_core::title_bar::TitleBar {
    match TITLE_BAR.load(Ordering::Relaxed) {
        TITLE_BAR_UNSET => cordial_host_core::title_bar::TitleBar::from_env(),
        v => cordial_host_core::title_bar::TitleBar::from_index(u32::from(v)),
    }
}

/// The change the pump has yet to apply, taken so it is applied once.
pub(crate) fn take_pending_title_bar() -> Option<cordial_host_core::title_bar::TitleBar> {
    TITLE_BAR_PENDING.swap(false, Ordering::Relaxed).then(current_title_bar)
}

/// Whether the last `sync_canvas_geometry` had no content rectangle to work
/// with — see the message it prints for why that state has its own line.
static NO_CONTENT_RECT: AtomicBool = AtomicBool::new(false);

/// Whether the canvas subsurface has ever actually been placed and committed.
///
/// A static rather than a field for the same reason `NO_CONTENT_RECT` above is
/// one: `WINDOW` is a `OnceLock`, so there is exactly one of these per process
/// and a second copy on the struct would be a second thing to keep in step.
/// See `sync_canvas_geometry`'s use of it for the white window this exists to
/// prevent.
static EVER_PLACED: AtomicBool = AtomicBool::new(false);

// TEMPORARY INSTRUMENTATION -- not for commit. See the session notes.
pub(super) static INSTR_SET_POSITIONS: AtomicI64 = AtomicI64::new(0);
pub(super) static INSTR_QUEUE_COMMITS: AtomicI64 = AtomicI64::new(0);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_commit_asked_for_during_a_present_waits_for_its_end() {
        let commits = CanvasCommits::new();
        let log = Mutex::new(Vec::new());
        let say = |what| log.lock().unwrap().push(what);
        commits.present(
            || {
                say("sync points");
                std::thread::scope(|s| {
                    s.spawn(|| {
                        commits.owe();
                        commits.settle(|| say("main thread"));
                    });
                });
                say("buffer");
            },
            || say("ours"),
        );
        commits.settle(|| say("again"));
        assert_eq!(*log.lock().unwrap(), ["sync points", "buffer", "ours"]);

        commits.owe();
        commits.settle(|| say("idle"));
        assert_eq!(log.lock().unwrap().last(), Some(&"idle"));
    }
}
