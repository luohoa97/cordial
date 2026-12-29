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

/// Keeps Cordial's commits of the engine's surface out of the middle of a
/// present. The driver stages a frame over several requests and then commits, so
/// a main-thread commit between them sends half a frame, which with explicit sync
/// is a fatal protocol error (toggling fullscreen on Mutter). The main thread
/// never waits: a running present sends the owed commit when it finishes.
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
    /// A resize GTK has already settled with the compositor: resize the EGL
    /// window and tell the engine. Mirrors `window.rs::dispatch_configure`.
    fn apply_resize(&self, width: i32, height: i32) {
        // Instrumentation for issue #7 (`CORDIAL_INSTR=1`): tells "never called
        // at this size" from "returned early".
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
        // Or `AConfiguration` keeps answering the launch size through every
        // resize. Before the EGL resize, as `load.rs` orders it.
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
        // Ask for a repaint now: `set_position` latches at once but the engine's
        // buffer changes size only when it next renders (up to a second at the
        // idle pump interval), so a stale buffer hangs outside the window.
        // `INFERRED` that this shortens the gap; the control,
        // `CORDIAL_NO_REDRAW_NUDGE=1`, has not been run, so delete it if it does
        // not.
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

    /// Show the engine's surface at the content area's size. After a shrink the
    /// engine presents old-size buffers until it recreates its swapchain, and
    /// nothing clips a subsurface to its parent.
    ///
    /// FIXME (ACCURACY): the stale frame is scaled, not cropped, since its size
    /// is unknown here.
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
        tracing::trace!(target: "wayland", "canvas shown at {w}x{h}");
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

    /// Show the canvas over the content area, less the row GTK needs uncovered at
    /// the moment (ADR-056). The engine is not told of the row: it would be resized
    /// for every text box.
    fn fit_canvas(&self, (x, y, w, h): (i32, i32, i32, i32)) {
        let shown = h - self.host.0.uncovered_rows(self.wants_below());
        // Every time the geometry moves: GTK recomputes the parent's regions on
        // a resize, and the canvas would silently stop taking clicks.
        self.host.0.set_canvas_cutout(x, y, w, shown);
        self.clamp_canvas_to_frame(w, shown);
        CANVAS_COMMITS.settle(|| self.commit_canvas());
    }

    /// Whether an editor or a dialog needs the canvas out of the way.
    fn wants_below(&self) -> bool {
        self.text_overlay_visible.load(Ordering::SeqCst) || self.open_web_view_dialogs.load(Ordering::SeqCst) > 0
    }

    /// Keep the canvas over the window's content area, from the content widget's
    /// allocation. Called every pump and a no-op unless something moved:
    /// `set_position` costs a parent repaint and `apply_resize` a surface-changed
    /// callback.
    pub(super) fn sync_canvas_geometry(&self) {
        let Some((x, y, w, h)) = self.host.0.content_rect() else {
            // Warned once: a 0x0 configure would leave the canvas at its old
            // size, which looks like a fullscreen bug.
            if !NO_CONTENT_RECT.swap(true, Ordering::Relaxed) {
                tracing::warn!(target: "wayland", "no content rectangle to place the canvas by");
            }
            return;
        };
        self.fit_canvas((x, y, w, h));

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
        // **The first placement must happen even when nothing moved.** A
        // subsurface never `set_position`ed and committed does not display, so a
        // run whose geometry matched the initial bookkeeping stayed white. The
        // launcher hides this by resizing during bring-up.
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
            // ...and commit the parent here too (#7). `queue_draw` need not
            // produce any `wl_surface.commit` when GTK's content is unchanged,
            // leaving `set_position` pending until something such as a focus
            // change damages the header bar. Safe here because this is the
            // `gtk_init` thread just after `host.pump()`, so GTK is between
            // frames.
            //
            // SAFETY: `self.parent_surface` is GTK's toplevel `wl_surface`,
            // live for the process's lifetime, and `commit` takes no arguments.
            unsafe {
                (self.wl.marshal_flags)(self.parent_surface, WL_SURFACE_COMMIT, std::ptr::null(), 1, 0);
            }
        }
        // `apply_resize` sends `onSurfaceRedrawNeededNative` once per accepted
        // resize. Sending it every pump did not help
        // (`docs/analysis/log-window-graphics.md` §1e).
        self.apply_resize(w, h);
    }

    /// A web-view dialog opened; get the engine's canvas from over it (see the
    /// `wayland` module doc). Reference-counted, since two can be open at once.
    pub fn webview_dialog_opened(&self) {
        self.open_web_view_dialogs.fetch_add(1, Ordering::SeqCst);
        self.reconcile_stacking();
        // **Claim the whole window for GTK while the dialog is up.** The canvas
        // rectangle is normally punched out of the input region
        // (`refresh_input_region`), and the dialog's buttons sit over it.
        // Unconditional, as the setter is a no-op when unchanged.
        self.host.0.set_dialog_up(true);
        // What was said about the last window is not about this one.
        self.host.0.set_notice(None);
        // Drop a `relative_motion` sample already waiting in `MOUSE_MOTION`, or
        // it is applied to the first report after the dialog closes.
        // `relative_pointer_motion` stops further accumulation.
        super::input::MOUSE_MOTION.forget_pending();
    }

    /// A dialog closed. Only the last close raises the canvas again.
    pub fn webview_dialog_closed(&self) {
        self.open_web_view_dialogs.fetch_sub(1, Ordering::SeqCst);
        self.reconcile_stacking();
        // Only on the last close. With two dialogs up, closing one must leave
        // the window claimed for the other -- the same edge the restack above
        // uses, and for the same reason.
        if self.open_web_view_dialogs.load(Ordering::SeqCst) == 0 {
            self.host.0.set_dialog_up(false);
        }
        // A pointer-meaning boundary like enter, leave and lock changes.
        super::input::MOUSE_MOTION.forget_pending();
    }

    /// See [`cordial_window::host_window::HostWindow::set_notice`].
    pub fn notice(&self, text: &str) {
        self.host.0.set_notice(Some(text));
    }
}

impl WaylandWindow {
    /// Bring the canvas's stacking in line with what wants it out of the way, one
    /// step per edge and pump tick.
    ///
    /// **The canvas is lowered only once the compositor holds a GTK frame that can
    /// be seen through** (#53). Lowering first, or staying transparent, leaves a
    /// stale opaque buffer over the game if GTK stops presenting, a grey screen
    /// on KWin. Waiting fails towards the game staying visible. The decision is
    /// [`cordial_host_core::stacking_gate::Gate`].
    pub(super) fn reconcile_stacking(&self) {
        use cordial_host_core::stacking_gate::Step;
        let want_below = self.wants_below();
        let mut gate = self.stacking_gate.lock().unwrap_or_else(|e| e.into_inner());
        let committed = gate.is_arming() && self.host.0.present_probe_committed(self.presentation_reported);
        let step = gate.poll(want_below, std::time::Instant::now(), committed);
        // Released before anything below runs. `set_engine_stacking` calls
        // back into GTK, which can run a callback that reaches this function.
        drop(gate);
        // Before GTK is asked for a frame, which a covered window would not get.
        if let (Step::Arm | Step::Lower, Some(content)) = (step, self.host.0.content_rect()) {
            self.fit_canvas(content);
        }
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

    /// Reorder the engine's subsurface relative to `parent_surface`, the only
    /// valid sibling for `place_above`/`place_below`.
    ///
    /// **Not to be called directly to lower.** [`Self::reconcile_stacking`]
    /// decides when that is safe; `prepared` says it has made the window
    /// transparent and seen GTK commit a frame that way.
    ///
    /// The reorder waits for the *parent's* commit, so this commits
    /// `parent_surface` itself (#7).
    fn set_engine_stacking(&self, above: bool, prepared: bool) {
        // A lowered engine shows only if the window stops painting its own
        // background (punching the opaque region is not enough).
        //
        // **Order matters.** Going down, the transparent background must be on
        // screen before the restack, or the engine vanishes for a frame. Going
        // up, restack first and then stop being transparent.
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
            // **Send the opaque region ourselves, in the same commit as the
            // restack**: GDK may recompute and commit its own after ours, which
            // left the game black. Not an empty region, which let the compositor
            // blend the header bar with what is behind the window until the next
            // geometry change. An empty list (no canvas yet) claims nothing.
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

    // **Never give the canvas an empty input region.** It does not hand clicks to
    // the parent, it makes them fall through to the window behind. Lowering the
    // canvas in `set_engine_stacking` is what routes a dialog's clicks to GTK.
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

/// Whether the canvas subsurface has ever been placed and committed; see
/// `sync_canvas_geometry`. A static like `NO_CONTENT_RECT`, there being one
/// window per process.
static EVER_PLACED: AtomicBool = AtomicBool::new(false);

// Instrumentation, printed under `CORDIAL_INSTR=1`.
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
