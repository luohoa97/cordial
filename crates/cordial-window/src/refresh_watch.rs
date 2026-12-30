//! What GDK knows about the monitors, kept current under a running client.
//!
//! A monitor appearing or disappearing is `items-changed` on
//! `gdk::Display::monitors`, and a mode change is `notify::refresh-rate` on the
//! monitor. Which monitor the game is on is not asked of GTK: its toplevel lies
//! under the engine's canvas, and sway stops telling a covered surface, so the
//! canvas listens for itself (`android/wayland/outputs.rs` in `cordial-runtime`).

use std::ffi::c_void;

use libadwaita::gtk;
use libadwaita::gtk::gdk;
use libadwaita::gtk::prelude::*;

/// The `wl_output` GDK holds for this monitor, to match one a surface entered.
/// `None` on X11.
pub fn wl_output(monitor: &gdk::Monitor) -> Option<*mut c_void> {
    monitor.downcast_ref::<gdk4_wayland::WaylandMonitor>()?.wl_output_raw().map(std::ptr::NonNull::as_ptr)
}

/// Call `on_change` when a monitor is added, removed or changes its refresh rate.
pub fn watch_monitors(on_change: impl Fn() + Clone + 'static) {
    let Some(display) = gdk::Display::default() else { return };
    let monitors = display.monitors();
    hook_rates(&monitors, 0, monitors.n_items(), &on_change);
    monitors.connect_items_changed(move |list, position, _, added| {
        hook_rates(list, position, added, &on_change);
        on_change();
    });
}

/// `notify::refresh-rate` on `count` monitors of `list` from `from`.
fn hook_rates(list: &impl IsA<gtk::gio::ListModel>, from: u32, count: u32, on_change: &(impl Fn() + Clone + 'static)) {
    let added = (from..from + count).filter_map(|i| list.item(i)).filter_map(|o| o.downcast::<gdk::Monitor>().ok());
    for monitor in added {
        let f = on_change.clone();
        monitor.connect_refresh_rate_notify(move |_| f());
    }
}
