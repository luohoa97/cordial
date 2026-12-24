//! GDK's view of the monitors as a list shaped like
//! `cordial_runtime::refresh::Output`, kept current as the desktop changes.
//!
//! [`Output`] is a second, identically-shaped type, because `cordial-runtime`
//! depends on this crate and the reverse edge is a Cargo cycle. For the same
//! reason nothing here decides what `refresh.rs` decides (`supported_from`,
//! `current_for`, `worth_announcing`): [`watch`] takes a callback and calls no
//! engine function.
//!
//! ## Why two listeners
//!
//! A monitor appearing or disappearing is `items-changed` on
//! [`gdk::Display::monitors`]. The window moving to another monitor changes
//! nothing in that list, and there is no `notify::monitor`, so every `notify::`
//! on the surface is rechecked; the check is cheap and idempotent, and a caller
//! should filter with `refresh::worth_announcing`.
//!
//! **INFERRED:** the hotplug and window-crosses-outputs branches have never been
//! seen to fire; only the single-monitor path has been exercised.

use libadwaita::gtk;
use libadwaita::gtk::gdk;
use libadwaita::gtk::prelude::*;
use std::cell::Cell;
use std::rc::Rc;

/// One output, shaped to match `cordial_runtime::refresh::Output` field for
/// field -- see this file's header for why it cannot be that type.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Output {
    /// Refresh in hertz. GDK reports millihertz; converted on the way in.
    pub hz: f32,
    /// Whether the window is mostly on this one, per
    /// `gdk::Display::monitor_at_surface`.
    pub current: bool,
}

/// Every monitor GDK currently lists, each carrying whether this window is
/// mostly on it.
///
/// Empty rather than an error when there is no default display or the window
/// has no surface yet -- both are ordinary before the window is mapped, and
/// `refresh.rs`'s own functions already treat an empty list as "nothing
/// plausible is known" rather than a fault.
pub fn outputs(window: &impl IsA<gtk::Window>) -> Vec<Output> {
    let window = window.as_ref();
    let Some(display) = gdk::Display::default() else { return Vec::new() };

    // `monitor_at_surface` is what ADR-011's refresh.rs calls out by name as
    // the answer to "mostly on", for the window straddling two outputs case
    // its own header describes. `window.surface()` is `None` before the
    // window is realised, which this treats the same as "no current
    // monitor" rather than as a fault.
    let current_monitor = window.surface().and_then(|s| display.monitor_at_surface(&s));

    let monitors = display.monitors();
    (0..monitors.n_items())
        .filter_map(|i| monitors.item(i))
        .filter_map(|obj| obj.downcast::<gdk::Monitor>().ok())
        .map(|m| {
            // GDK's own millihertz-to-hertz conversion is
            // `refresh::hz_from_millihertz`, which this cannot call -- see
            // this file's header. Its whole body is `mhz as f32 / 1000.0`;
            // reproducing that division here is not a second copy of a
            // *decision*, there is none to make, only a unit to convert on
            // the way into a `Vec<Output>` this file is allowed to build.
            let hz = m.refresh_rate() as f32 / 1000.0;
            // `gdk::Monitor` is a GObject wrapper; `PartialEq` on it compares
            // the underlying pointer, which is what "the same monitor"
            // actually means here rather than, say, equal geometry -- two
            // identical monitors side by side must not be confused for one.
            let current = current_monitor.as_ref() == Some(&m);
            Output { hz, current }
        })
        .collect()
}

/// The list last reported, shared so it can be taken and put back.
type LastSeen = Rc<Cell<Option<Vec<Output>>>>;

/// What [`watch`] remembers between rechecks, so a `notify::` storm on the
/// surface does not recompute and log on every single property.
struct State {
    window: gtk::Window,
    /// The list last reported, compared whole so a recheck that changed
    /// nothing -- the common case, since GDK's `notify::` is not scoped to
    /// properties this file cares about -- neither logs nor calls back.
    /// `refresh::worth_announcing`'s hundredth-hertz tolerance and its
    /// "supported can shrink, current losing its answer is not news" rules
    /// are `cordial_runtime`'s to apply once this list reaches a caller that
    /// can reach them; this equality is only "did anything at all change",
    /// deliberately coarser and not a substitute for that comparison.
    last: LastSeen,
    on_change: Rc<dyn Fn(&[Output])>,
}

impl State {
    fn recheck(&self) {
        let outs = outputs(&self.window);
        let previous = self.last.take();
        let changed = previous.as_deref() != Some(outs.as_slice());
        if changed {
            log(&outs);
            (self.on_change)(&outs);
        }
        self.last.set(Some(outs));
    }
}

/// Log what was just observed, in the shell's own `"  shell: "` voice --
/// `main.rs` and `window.rs` both write it that way for anything worth seeing
/// in the terminal a launch was started from.
fn log(outputs: &[Output]) {
    tracing::info!(target: "display", "refresh -- {} monitor(s): {outputs:?}", outputs.len());
}

/// Start watching this window's monitors.
///
/// `on_change` gets the fresh `Output` list whenever it differs from the last
/// one, and once immediately (typically an empty list, before the window is
/// mapped), so a caller need not seed itself.
///
/// This is not the point at which to decide whether the engine should be told;
/// this crate cannot reach the functions that decide it. From
/// `cordial-runtime`'s side it would look like:
///
/// ```ignore
/// let previous_current = Rc::new(Cell::new(None));
/// cordial_window::refresh_watch::watch(&window, move |outs| {
///     let real: Vec<cordial_runtime::refresh::Output> = outs
///         .iter()
///         .map(|o| cordial_runtime::refresh::Output { hz: o.hz, current: o.current })
///         .collect();
///     let now = cordial_runtime::refresh::current_for(&real);
///     if cordial_runtime::refresh::worth_announcing(previous_current.get(), now) {
///         if let Some(hz) = now {
///             engine.pass_current_refresh_rate(hz);
///         }
///         engine.pass_supported_refresh_rates(&cordial_runtime::refresh::supported_from(&real));
///     }
///     previous_current.set(now);
/// });
/// ```
pub fn watch(window: &impl IsA<gtk::Window>, on_change: impl Fn(&[Output]) + 'static) {
    let window = window.as_ref().clone();
    let state =
        Rc::new(State { window: window.clone(), last: Rc::new(Cell::new(None)), on_change: Rc::new(on_change) });

    // Fires once up front, on whatever the window already knows -- usually
    // "no surface yet", reported as an empty list rather than skipped. The
    // real answer follows moments later once GTK has mapped the window and
    // the hooks below fire.
    state.recheck();

    // Hotplug: a monitor being added or removed changes the list regardless
    // of where the window is.
    if let Some(display) = gdk::Display::default() {
        let s = state.clone();
        display.monitors().connect_items_changed(move |_, _, _, _| s.recheck());
    }

    // The window landing on a different monitor changes which one is
    // current. There is no dedicated signal for that -- see this file's
    // header -- so this connects broadly and relies on `State::recheck`'s
    // whole-list comparison to drop the notifications that were about
    // something else.
    hook_surface_notify(&window, &state);

    // The surface GDK hands back is a new object each time the window is
    // realised, so the hook above has to be reinstalled whenever that
    // happens rather than assumed to survive it. In the ordinary case -- one
    // present, one surface, for the life of the window -- this fires zero
    // further times and costs nothing.
    let s = state.clone();
    window.connect_realize(move |w| hook_surface_notify(w, &s));
}

/// Connect to every property-change notification the window's current
/// surface fires, if it has one yet.
///
/// A no-op before the window is realised, which is why [`watch`] also hooks
/// `realize`: calling this from both places means neither ordering --
/// watching a window that is already on screen, or watching one that is
/// about to be built -- leaves the surface unwatched.
fn hook_surface_notify(window: &gtk::Window, state: &Rc<State>) {
    let Some(surface) = window.surface() else { return };
    let s = state.clone();
    surface.connect_notify_local(None, move |_, _| s.recheck());
}
