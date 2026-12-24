//! GDK's monitors as a list shaped like `cordial_runtime::refresh::Output`, kept
//! current as the desktop changes.
//!
//! [`Output`] is a second, identically shaped type because `cordial-runtime`
//! depends on this crate and the reverse edge is a cycle. For the same reason
//! nothing here decides what `refresh.rs` decides: [`watch`] only calls back.
//!
//! A monitor appearing or disappearing is `items-changed` on
//! [`gdk::Display::monitors`]. A window moving to another monitor changes nothing
//! there and has no `notify::monitor`, so every `notify::` on the surface is
//! rechecked.
//!
//! **INFERRED:** the hotplug and crossing-outputs branches have never been seen
//! to fire.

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

/// Every monitor GDK lists, marking the one this window is mostly on. Empty
/// without a default display or surface, both normal before the window is mapped.
pub fn outputs(window: &impl IsA<gtk::Window>) -> Vec<Output> {
    let window = window.as_ref();
    let Some(display) = gdk::Display::default() else { return Vec::new() };

    // `monitor_at_surface` answers "mostly on" for a window across two outputs.
    // There is no surface before the window is realised.
    let current_monitor = window.surface().and_then(|s| display.monitor_at_surface(&s));

    let monitors = display.monitors();
    (0..monitors.n_items())
        .filter_map(|i| monitors.item(i))
        .filter_map(|obj| obj.downcast::<gdk::Monitor>().ok())
        .map(|m| {
            // `refresh::hz_from_millihertz` is out of reach (see the header); this is
            // the same unit conversion.
            let hz = m.refresh_rate() as f32 / 1000.0;
            // `PartialEq` on `gdk::Monitor` compares the object, so two identical
            // monitors side by side are not confused for one.
            let current = current_monitor.as_ref() == Some(&m);
            Output { hz, current }
        })
        .collect()
}

/// What [`watch`] calls with the new list.
type OnChange = Rc<dyn Fn(&[Output])>;

/// What [`watch`] remembers between rechecks, so a `notify::` storm on the
/// surface does not recompute and log on every single property.
struct State {
    window: gtk::Window,
    /// The list last reported, compared whole so a recheck that changed nothing (the
    /// usual case) does not call back. Coarser than `refresh::worth_announcing`,
    /// which the caller still has to apply.
    last: Rc<Cell<Option<Vec<Output>>>>,
    on_change: OnChange,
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

/// Start watching this window's monitors. `on_change` gets the fresh list
/// whenever it differs from the last one, and once immediately (typically empty,
/// before the window is mapped).
///
/// Deciding whether to tell the engine belongs to the caller. With the runtime's
/// `refresh` module it would look like:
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

    // Once up front, usually with no surface yet and so an empty list. The hooks
    // below fire when GTK maps the window.
    state.recheck();

    // Hotplug: a monitor being added or removed changes the list regardless
    // of where the window is.
    if let Some(display) = gdk::Display::default() {
        let s = state.clone();
        display.monitors().connect_items_changed(move |_, _, _, _| s.recheck());
    }

    // No signal says the window changed monitor, so connect broadly and let
    // `State::recheck`'s comparison drop the rest.
    hook_surface_notify(&window, &state);

    // Each realise gives a new surface object, so reinstall the hook then.
    let s = state.clone();
    window.connect_realize(move |w| hook_surface_notify(w, &s));
}

/// Connect to every property notification of the window's current surface, if it
/// has one. [`watch`] also hooks `realize`, so a window already shown and one not
/// yet realised are both covered.
fn hook_surface_notify(window: &gtk::Window, state: &Rc<State>) {
    let Some(surface) = window.surface() else { return };
    let s = state.clone();
    surface.connect_notify_local(None, move |_, _| s.recheck());
}
