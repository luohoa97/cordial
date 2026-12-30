//! Whether GTK painted after the engine's first frame, for the log.

use gdk4_wayland::prelude::*;
use libadwaita::glib;
use libadwaita::prelude::*;

/// What [`HostWindow::arm_present_probe`] remembers between ticks.
pub(super) struct PresentProbe {
    /// The last frame that had begun when the probe was armed. Any frame with a
    /// higher counter was laid out after the window was made transparent, so it
    /// carries the new background.
    counter: i64,
    /// Set by the frame clock's `after-paint`. Weaker than a presentation
    /// report -- see [`HostWindow::present_probe_committed`] -- and only the
    /// answer when the compositor cannot report presentation at all.
    painted: std::rc::Rc<std::cell::Cell<bool>>,
    handler: glib::SignalHandlerId,
}

impl HostWindow {
    /// Prepare the window for the canvas to be lowered beneath it (transparent
    /// background, both regions, a redraw, the frame clock kept ticking) and start
    /// waiting for proof the compositor has it (ADR-047). The canvas stays on top:
    /// the caller polls [`Self::present_probe_committed`] and restacks only then, or
    /// calls [`Self::disarm_present_probe`].
    pub fn arm_present_probe(&self) {
        // A second arming without a disarm would leak the first handler and the
        // `begin_updating` it holds.
        self.disarm_present_probe(false);
        self.set_canvas_see_through(true);
        self.window.queue_draw();
        let Some(clock) = self.window.frame_clock() else { return };
        let painted = std::rc::Rc::new(std::cell::Cell::new(false));
        let handler = {
            let painted = painted.clone();
            clock.connect_after_paint(move |_| painted.set(true))
        };
        // The clock does not tick when nothing else is animating, and the
        // whole point of this call is that a tick be produced.
        clock.begin_updating();
        *self.present_probe.borrow_mut() = Some(PresentProbe { counter: clock.frame_counter(), painted, handler });
    }

    /// Whether GTK has committed a frame, laid out after [`Self::arm_present_probe`],
    /// that the compositor has presented.
    ///
    /// **`after-paint` is not that**: it fires even when the render was skipped and no
    /// `attach` follows. A frame gets a presentation time only after
    /// `wp_presentation_feedback.presented`, which needs a commit, and the caller
    /// sends none of its own meanwhile. `after-paint` is used only without
    /// `wp_presentation`.
    ///
    /// INFERRED: a presented frame necessarily attached a buffer.
    pub fn present_probe_committed(&self, presentation_reported: bool) -> bool {
        let probe = self.present_probe.borrow();
        let Some(probe) = probe.as_ref() else { return false };
        let Some(clock) = self.window.frame_clock() else { return false };
        if !presentation_reported {
            return probe.painted.get();
        }
        ((probe.counter + 1)..=clock.frame_counter())
            .any(|n| clock.timings(n).is_some_and(|t| t.is_complete() && t.presentation_time() > 0))
    }

    /// Whether [`Self::arm_present_probe`] has run and not been disarmed.
    pub fn is_probe_armed(&self) -> bool {
        self.present_probe.borrow().is_some()
    }

    /// Stop preparing. With `revert`, also give the window its background
    /// back, which is right when the lowering was abandoned and wrong when it
    /// went ahead.
    pub fn disarm_present_probe(&self, revert: bool) {
        if let Some(probe) = self.present_probe.borrow_mut().take()
            && let Some(clock) = self.window.frame_clock()
        {
            clock.disconnect(probe.handler);
            clock.end_updating();
        }
        if revert {
            self.set_canvas_see_through(false);
        }
    }

    /// One line of what GTK's frame clock has been doing, for the log line that
    /// says a frame did not arrive. Reading `toplevel_state` here is the check
    /// on the compositor having told the window it is suspended.
    pub fn present_probe_report(&self) -> String {
        let probe = self.present_probe.borrow();
        let Some(clock) = self.window.frame_clock() else { return "no frame clock".into() };
        let armed = probe.as_ref().map_or(-1, |p| p.counter);
        let now = clock.frame_counter();
        let painted = probe.as_ref().is_some_and(|p| p.painted.get());
        let (mut complete, mut presented) = (0, 0);
        for n in (armed + 1).max(clock.history_start())..=now {
            if let Some(t) = clock.timings(n) {
                complete += usize::from(t.is_complete());
                presented += usize::from(t.presentation_time() > 0);
            }
        }
        // The renderer is the first thing to know when this line is read: GTK on
        // its GL renderer inside a process whose engine is running GLES is what
        // never presented in #53, and cairo presented from the same binary.
        let renderer = self
            .window
            .native()
            .and_then(|n| n.renderer())
            .map_or_else(|| "none".to_string(), |r| r.type_().name().to_string());
        format!(
            "renderer {renderer}, frames since arming {}, after-paint seen {painted}, complete {complete}, presented {presented}, toplevel state {:?}",
            now - armed,
            self.toplevel_state()
        )
    }
}
