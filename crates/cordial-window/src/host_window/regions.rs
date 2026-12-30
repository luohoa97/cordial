//! Which parts of the window take input and which are opaque.

use super::{HostWindow, Rect};
use gdk4_wayland::prelude::*;
use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::prelude::*;
use std::time::{Duration, Instant};

/// Geometry and surface key cached by [`HostWindow::set_canvas_cutout`] so
/// identical per-tick syncs do not rebuild the opaque region. The input region
/// is deliberately not covered by it; see that function.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct CutoutKey {
    canvas: Rect,
    surface: (i32, i32),
    window: (i32, i32),
    transform: (u64, u64),
}

/// GTK lays out and paints a new size inside `pump`, so a region rewritten after
/// that waits a frame, and a shrinking window claims the old size and shows black
/// beside the header (#266). This runs after GTK's own allocation handler. Only
/// for a shrink: while growing the late claim is the safe one, and Mutter under
/// load has shown a newer size before its buffer.
pub(super) fn claim_shrinks_at_once(
    window: &gtk::Window,
    toolbar: &adw::ToolbarView,
    canvas_rect: &std::rc::Rc<std::cell::Cell<Option<Rect>>>,
    opaque_unsized: &std::rc::Rc<std::cell::Cell<bool>>,
) {
    let (toolbar, canvas_rect, opaque_unsized) = (toolbar.clone(), canvas_rect.clone(), opaque_unsized.clone());
    window.connect_realize(move |window| {
        let Some(surface) = window.surface() else { return };
        let (window, toolbar) = (window.downgrade(), toolbar.downgrade());
        let (canvas_rect, opaque_unsized) = (canvas_rect.clone(), opaque_unsized.clone());
        let last = std::cell::Cell::new((0, 0));
        surface.connect_layout(move |surface, width, height| {
            let (w, h) = last.replace((width, height));
            if width >= w && height >= h {
                return;
            }
            let (Some(window), Some(toolbar)) = (window.upgrade(), toolbar.upgrade()) else { return };
            let region = HostWindow::opaque_region(&window, &toolbar, canvas_rect.get(), &opaque_unsized);
            HostWindow::write_opaque_region(surface, region);
        });
    });
}

/// The rectangle an opaque region should cover, or `None` without a usable size.
/// It is the window's, not the GTK surface's, which includes the decoration
/// shadow: an opaque shadow drags a stale halo and loses the rounded corners.
pub(super) fn opaque_bounds(
    window_w: i32,
    window_h: i32,
    _surface_w: i32,
    _surface_h: i32,
    dx: f64,
    dy: f64,
) -> Option<Rect> {
    if window_w <= 0 || window_h <= 0 {
        return None;
    }
    Some((dx.round() as i32, dy.round() as i32, window_w, window_h))
}

/// The overlap of two `(x, y, w, h)` rectangles, zero-sized when disjoint.
pub(super) fn intersect_rects(a: Rect, b: Rect) -> Rect {
    let x = a.0.max(b.0);
    let y = a.1.max(b.1);
    let right = (a.0 + a.2).min(b.0 + b.2);
    let bottom = (a.1 + a.3).min(b.1 + b.3);
    (x, y, (right - x).max(0), (bottom - y).max(0))
}

/// How long the window's size must stay put before its regions are rewritten
/// a final time.
const RESIZE_SETTLE: Duration = Duration::from_millis(300);

/// The window's corner radius (libadwaita's `$window_radius`; GTK cannot read it
/// back). Too large only costs some blending; too small leaves black corners, so
/// raise it if a theme rounds harder.
const WINDOW_CORNER_RADIUS: i32 = 12;

/// The opaque region's rectangles with the rounded corners left out: GTK draws
/// nothing there, so claiming them opaque paints them black. Two overlapping bands
/// cover all but the corner squares. A window too small to inset claims nothing.
pub(super) fn corner_safe_rects(x: i32, y: i32, w: i32, h: i32, radius: i32) -> Vec<Rect> {
    if radius <= 0 {
        return vec![(x, y, w, h)];
    }
    if w <= radius * 2 || h <= radius * 2 {
        return Vec::new();
    }
    vec![(x + radius, y, w - radius * 2, h), (x, y + radius, w, h - radius * 2)]
}

impl HostWindow {
    pub fn set_canvas_in_input_region(&self, on: bool) {
        if self.canvas_in_input_region.replace(on) == on {
            return;
        }
        self.refresh_input_region();
    }

    /// Make the window see-through so a lowered engine subsurface is visible, or
    /// opaque again when it is raised back.
    ///
    /// Paired with `set_engine_stacking`: GTK paints the window background across
    /// the canvas area, so declaring the region non-opaque is not enough.
    ///
    /// Deliberately not the default state (a transparent toplevel is invisible once
    /// the engine stops painting).
    pub fn set_canvas_see_through(&self, on: bool) {
        if on {
            // **Every layer, not just the window.** `AdwToolbarView` paints its own
            // `@window_bg_color` over the canvas, so with only the toplevel
            // transparent a lowered engine stays hidden.
            self.window.add_css_class("cordial-canvas-below");
        } else {
            self.window.remove_css_class("cordial-canvas-below");
        }
        self.canvas_see_through.set(on);
        // Both regions, now, rather than waiting for a geometry sync that may
        // never come -- see `refresh_opaque_region`.
        self.refresh_opaque_region();
        self.refresh_input_region();
    }

    /// Rebuild and apply the input region.
    ///
    /// **The only place it is written**: a second writer for the editor's hole was
    /// overwritten every pump tick. No hole under the editor swallows its clicks, and
    /// a hole with no editor drops the game's. The opaque region differs, since the
    /// editor is drawn transparent over the canvas.
    pub(super) fn refresh_input_region(&self) {
        let Some(surface) = self.window.surface() else { return };
        let Some(canvas) = self.canvas_rect.get().or_else(|| self.content_rect()) else { return };
        let region = input_region(
            (surface.width(), surface.height()),
            canvas,
            self.editor_rect.get(),
            claims_whole_window(self.dialog_up.get(), self.canvas_in_input_region.get(), self.canvas_see_through.get()),
        );
        surface.set_input_region(Some(&region));
    }

    /// Record where the engine's canvas is and rewrite both regions. It is cut from
    /// the opaque region so a lowered engine shows, and from the input region so it
    /// can be clicked there. Call on every allocation change, because GTK recomputes
    /// its own regions on resize.
    pub fn set_canvas_cutout(&self, x: i32, y: i32, w: i32, h: i32) {
        if w <= 0 || h <= 0 {
            return;
        }
        self.canvas_rect.set(Some((x, y, w, h)));
        let key = self.window.surface().and_then(|surface| {
            let (sw, sh) = (surface.width(), surface.height());
            let (ww, wh) = (self.window.width(), self.window.height());
            let (dx, dy) = self.window.surface_transform();
            (sw > 0 && sh > 0 && ww > 0 && wh > 0).then(|| CutoutKey {
                canvas: (x, y, w, h),
                surface: (sw, sh),
                window: (ww, wh),
                transform: (dx.to_bits(), dy.to_bits()),
            })
        });
        let previous = self.last_cutout.replace(key);
        let unchanged = key.is_some() && previous == key;
        if !unchanged {
            self.refresh_opaque_region();
        }
        // Refreshed even on a cached key: GTK replaces the input region whenever
        // it lays the window out, at an unchanged size too. GDK drops an
        // identical one.
        self.refresh_input_region();
    }

    /// Tell the compositor which part of the parent surface it may skip.
    ///
    /// **Call on stacking changes as well as geometry**: lowering the canvas moves
    /// nothing, so a stale, fully opaque region hides the engine (ADR-029).
    fn refresh_opaque_region(&self) {
        let Some(surface) = self.window.surface() else { return };
        Self::write_opaque_region(&surface, self.compute_opaque_region());
    }

    fn write_opaque_region(surface: &gtk::gdk::Surface, region: Option<Option<gtk::cairo::Region>>) {
        match region {
            // Nothing computable yet (no surface size, no canvas rectangle) --
            // leave whatever was set before rather than guessing.
            None => {}
            // Explicitly nothing opaque -- an unsized window, or one too small
            // to inset by the corner radius. See `compute_opaque_region`.
            Some(None) => {
                #[allow(deprecated)]
                surface.set_opaque_region(None);
            }
            Some(Some(region)) => {
                // Deprecated since GDK 4.16, whose own computed region is the
                // whole surface: it cannot see through to a subsurface.
                #[allow(deprecated)]
                surface.set_opaque_region(Some(&region));
            }
        }
    }

    /// The opaque region, computed but not sent, so [`Self::opaque_region_rects`] can
    /// hand the same shape to `set_engine_stacking` for the commit that lowers the
    /// canvas. `None`: leave the region alone. `Some(None)`: nothing is opaque.
    /// Otherwise the window, corner-safe, minus the canvas.
    fn compute_opaque_region(&self) -> Option<Option<gtk::cairo::Region>> {
        Self::opaque_region(&self.window, &self.toolbar, self.canvas_rect.get(), &self.opaque_unsized)
    }

    /// [`Self::compute_opaque_region`] without a `self`, for the surface's layout
    /// signal.
    fn opaque_region(
        window: &gtk::Window,
        toolbar: &adw::ToolbarView,
        canvas_rect: Option<Rect>,
        opaque_unsized: &std::cell::Cell<bool>,
    ) -> Option<Option<gtk::cairo::Region>> {
        let surface = window.surface()?;
        let (sw, sh) = (surface.width(), surface.height());
        if sw <= 0 || sh <= 0 {
            return None;
        }

        // Subtract only the canvas rectangle, lowered or not. Dropping the whole
        // surface from the region turns the title bar translucent when a text box
        // takes focus.
        let (x, y, w, h) = canvas_rect?;

        // The window, not the surface, which carries the translucent decoration
        // shadow: claimed opaque, it drags a stale halo around.
        let (dx, dy) = window.surface_transform();
        let (ww, wh) = (window.width(), window.height());
        let Some((ox, oy, ow, oh)) = opaque_bounds(ww, wh, sw, sh, dx, dy) else {
            // **No usable size means claim nothing, not the whole surface**, which
            // includes the shadow. `width` reads zero while unmapped, so a
            // minimise gets here.
            if !opaque_unsized.replace(true) {
                tracing::debug!(
                    target: "window",
                    "no window size to build an opaque region from (window {ww}x{wh}, surface {sw}x{sh}); claiming nothing until it has one"
                );
            }
            return Some(None);
        };
        if opaque_unsized.replace(false) {
            tracing::debug!(target: "window", "window size is back ({ww}x{wh}); opaque region rebuilt");
        }

        // Never claim more than the toolbar view painted: the window's size can
        // run ahead while shrinking, showing transparent black beside the corner.
        let (ox, oy, ow, oh) = match toolbar.compute_bounds(window) {
            Some(b) => intersect_rects(
                (ox, oy, ow, oh),
                (
                    (b.x() as f64 + dx).ceil() as i32,
                    (b.y() as f64 + dy).ceil() as i32,
                    b.width().floor() as i32,
                    b.height().floor() as i32,
                ),
            ),
            None => (ox, oy, ow, oh),
        };

        // The corners are left out; see `corner_safe_rects`.
        let rects = corner_safe_rects(ox, oy, ow, oh, WINDOW_CORNER_RADIUS);
        let Some((fx, fy, fw, fh)) = rects.first().copied() else {
            return Some(None);
        };
        let opaque = gtk::cairo::Region::create_rectangle(&gtk::cairo::RectangleInt::new(fx, fy, fw, fh));
        for (rx, ry, rw, rh) in rects.iter().skip(1) {
            if opaque.union_rectangle(&gtk::cairo::RectangleInt::new(*rx, *ry, *rw, *rh)).is_err() {
                return None;
            }
        }
        if opaque.subtract_rectangle(&gtk::cairo::RectangleInt::new(x, y, w, h)).is_err() {
            return None;
        }
        Some(Some(opaque))
    }

    /// [`Self::compute_opaque_region`] as surface-coordinate rectangles, for
    /// `set_engine_stacking`, which must send something in this commit, so "leave it
    /// alone" and "nothing" are both empty.
    pub fn opaque_region_rects(&self) -> Vec<Rect> {
        let Some(region) = self.compute_opaque_region().flatten() else { return Vec::new() };
        (0..region.num_rectangles())
            .map(|i| {
                let r = region.rectangle(i);
                (r.x(), r.y(), r.width(), r.height())
            })
            .collect()
    }

    /// Rewrite both regions when the window or surface changed size. GDK resends the
    /// last opaque region on every configure, so a shrink would leave a stale one that
    /// paints the header's corner black.
    pub(super) fn refresh_regions_on_resize(&self) {
        let Some(surface) = self.window.surface() else { return };
        let now = cordial_window_policy::RegionSizes {
            window: (self.window.width(), self.window.height()),
            surface: (surface.width(), surface.height()),
        };
        if !cordial_window_policy::region_sizes_changed(self.region_sizes.get(), now) {
            // After the last configure nothing else makes GDK send the region,
            // so write it once more and damage the window to carry it.
            if self.resized_at.get().is_some_and(|t| t.elapsed() >= RESIZE_SETTLE) {
                self.resized_at.set(None);
                self.refresh_opaque_region();
                self.refresh_input_region();
                self.queue_commit();
            }
            return;
        }
        self.region_sizes.set(Some(now));
        self.resized_at.set(Some(Instant::now()));
        self.refresh_opaque_region();
        self.refresh_input_region();
    }
}

/// Whether the toplevel's input region should cover the canvas too (`modal` to
/// [`input_region`]). A web-view dialog is modal. KWin activates the pointer lock
/// only inside the toplevel's input region, so while the canvas is on top and the
/// lock path wants it the cut-out must go; the subsurface's own region still takes
/// the clicks. Not while see-through, when the editor needs the usual cut-out.
pub(super) fn claims_whole_window(dialog_up: bool, canvas_in_input_region: bool, see_through: bool) -> bool {
    cordial_window_policy::claims_whole_window(dialog_up, canvas_in_input_region, see_through)
}

/// The parent surface's input region: everything but the canvas, plus the
/// editor's rectangle.
///
/// **Two coordinate spaces**: `content` is in surface coordinates, `editor` in the
/// content area's (as `gtk::Fixed::move_` uses). Without the offset the hole lands
/// a header bar too high: visible text, unclickable. `surface` includes any CSD
/// shadow and is widened to cover the content if briefly smaller.
pub(super) fn input_region(
    surface: (i32, i32),
    content: Rect,
    editor: Option<Rect>,
    modal: bool,
) -> gtk::cairo::Region {
    let (cx, cy, cw, ch) = content;
    let w = surface.0.max(cx + cw);
    let h = surface.1.max(cy + ch);
    let region = gtk::cairo::Region::create_rectangle(&gtk::cairo::RectangleInt::new(0, 0, w, h));
    // **A web-view dialog wants the whole window**: it draws over the canvas,
    // and the hole would send its clicks to the engine.
    //
    // **Do not give the canvas an empty input region instead**: with this hole
    // in the parent, clicks then fall through to whatever is behind.
    if modal {
        return region;
    }
    // Subtract rather than build up from the chrome: the header bar is not the
    // only thing outside the canvas, and enumerating the rest by hand would go
    // stale the first time the layout changes.
    let _ = region.subtract_rectangle(&gtk::cairo::RectangleInt::new(cx, cy, cw, ch));
    if let Some((ex, ey, ew, eh)) = editor {
        // Into surface coordinates. See the doc comment: this `+ cx, + cy` is
        // the entire fix for "you cant click on a specific part of it to move
        // the caret".
        region.union_rectangle(&gtk::cairo::RectangleInt::new(cx + ex, cy + ey, ew, eh)).ok();
    }
    region
}
