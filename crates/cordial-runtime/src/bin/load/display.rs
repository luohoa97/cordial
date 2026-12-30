//! What the engine is told about the display and the battery.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use cordial_linker_sys as linker;
// `ListModelExt` and `Cast`, for walking `gdk::Display::monitors()`. The `gtk4` this
// crate already depends on: see Cargo.toml for why there can be only one version.
use gtk4::prelude::*;

use crate::natives::report_native;

/// The window size asked for, `CORDIAL_RESOLUTION=<w>x<h>` or 1280x720. The whole
/// pipeline runs at it; `CORDIAL_FULLSCREEN` overrides it.
pub(crate) fn requested_resolution() -> (u32, u32) {
    let Ok(v) = std::env::var("CORDIAL_RESOLUTION") else {
        return (1280, 720);
    };
    let mut parts = v.split(['x', 'X']).map(str::trim);
    if let (Some(Ok(w)), Some(Ok(h))) = (parts.next().map(str::parse::<u32>), parts.next().map(str::parse::<u32>))
        && w >= 320
        && h >= 240
        && w <= 7680
        && h <= 4320
    {
        return (w, h);
    }
    tracing::warn!(target: "window", "CORDIAL_RESOLUTION={v:?} is not <w>x<h> within reason; using 1280x720");
    (1280, 720)
}

/// Every monitor GDK knows, the window's current one marked. Empty before GDK is
/// up. Only from the thread that pumps the window. `INFERRED` with several.
fn refresh_outputs() -> Vec<cordial_runtime::refresh::Output> {
    let Some(display) = gtk4::gdk::Display::default() else { return Vec::new() };

    // The outputs the canvas is on, once the compositor has said; until then GTK's
    // answer for the toplevel under it, and `None` until that is realised.
    let entered = cordial_runtime::android::wayland::canvas_outputs();
    let current_monitor = cordial_runtime::android::wayland::current()
        .and_then(|w| w.window().surface())
        .and_then(|s| display.monitor_at_surface(&s));

    let monitors = display.monitors();
    (0..monitors.n_items())
        .filter_map(|i| monitors.item(i))
        .filter_map(|obj| obj.downcast::<gtk4::gdk::Monitor>().ok())
        .map(|m| cordial_runtime::refresh::Output {
            hz: cordial_runtime::refresh::hz_from_millihertz(m.refresh_rate()),
            current: match &entered {
                Some(on) => cordial_window::refresh_watch::wl_output(&m).is_some_and(|o| on.contains(&(o as usize))),
                // Compares the underlying GObject, so two identical monitors side by
                // side are not confused for one.
                None => current_monitor.as_ref() == Some(&m),
            },
        })
        .collect()
}

/// How long a monitor change has to hold before the engine hears of it, so a window
/// dragged to and fro over an edge does not re-apply the flags at every crossing.
const SETTLE: Duration = Duration::from_millis(500);

/// Tell the engine what the display can do, and keep it told
/// (`nativePassSupportedRefreshRates`, `nativePassCurrentDisplayRefreshRate`). The
/// policy is `cordial_runtime::refresh`'s.
pub(crate) fn wire_refresh_rate(lib: linker::Library) {
    let supported_native = lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativePassSupportedRefreshRates");
    let current_native = lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_nativePassCurrentDisplayRefreshRate");
    report_native(
        "nativePassSupportedRefreshRates",
        supported_native.is_some(),
        "the engine will not learn the refresh rate",
    );
    report_native(
        "nativePassCurrentDisplayRefreshRate",
        current_native.is_some(),
        "the engine will not learn the refresh rate",
    );
    let (Some(supported_native), Some(current_native)) = (supported_native, current_native) else {
        return;
    };

    // False on X11, where there is no canvas to ask which monitor it is on.
    let tracked = cordial_runtime::android::wayland::current().is_some();

    // What was last told, so that nothing is said twice.
    let previous_current: Cell<Option<f32>> = Cell::new(None);
    let previous_supported: RefCell<Vec<f32>> = RefCell::default();
    let announce = Rc::new(move || {
        let outputs = refresh_outputs();
        tracing::debug!(target: "display", "refresh: {outputs:?}");
        let supported = cordial_runtime::refresh::supported_from(&outputs);
        if supported.is_empty() {
            tracing::debug!(target: "display", "no plausible output to report yet");
        } else if previous_supported.replace(supported.clone()) != supported {
            // SAFETY: `supported_native` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            match unsafe { linker::game_activity::pass_supported_refresh_rates(supported_native, &supported) } {
                Ok(()) => tracing::info!(target: "display", "nativePassSupportedRefreshRates {supported:?}"),
                Err(e) => tracing::warn!(target: "display", "nativePassSupportedRefreshRates failed: {e}"),
            }
        }
        if let Some(hz) = cordial_runtime::refresh::to_announce(previous_current.get(), &outputs, tracked) {
            previous_current.set(Some(hz));
            // The engine still runs at 60; "Display refresh" is the scheduler
            // target. Record before asking for the re-apply (ADR-044).
            cordial_runtime::refresh::note_announced(hz);
            cordial_runtime::flag_reapply::request_apply();
            // SAFETY: `current_native` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            match unsafe { linker::game_activity::pass_current_refresh_rate(current_native, hz) } {
                Ok(()) => tracing::info!(target: "display", "nativePassCurrentDisplayRefreshRate {hz}"),
                Err(e) => tracing::warn!(target: "display", "nativePassCurrentDisplayRefreshRate failed: {e}"),
            }
        }
    });

    announce();

    // GDK's signals and the canvas's events arrive from whichever code pumps the process's one
    // `glib::MainContext`: `android::wayland` on every tick, the text editor on X11.
    let pending: Rc<Cell<Option<gtk4::glib::SourceId>>> = Rc::default();
    let changed = move || {
        if let Some(waiting) = pending.take() {
            waiting.remove();
        }
        let (announce, pending_done) = (announce.clone(), pending.clone());
        pending.set(Some(gtk4::glib::timeout_add_local_once(SETTLE, move || {
            pending_done.set(None);
            announce();
        })));
    };
    cordial_window::refresh_watch::watch_monitors(changed.clone());
    cordial_runtime::android::wayland::on_canvas_outputs_changed(changed);
}

/// Tell the engine about the battery, polled every fifteen seconds as the Android
/// app does and reported on change (`cordial_runtime::battery`). Only the first
/// read is on this thread.
pub(crate) fn wire_battery_reporting(lib: linker::Library) {
    let state_changed_native = lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_reportBatteryStateChanged");
    let status_native = lib.symbol("Java_com_roblox_engine_jni_NativeGLInterface_reportBatteryStatus");
    report_native("reportBatteryStateChanged", state_changed_native.is_some(), "Roblox will not see the battery");
    report_native("reportBatteryStatus", status_native.is_some(), "Roblox will not see the battery");
    let (Some(state_changed_native), Some(status_native)) = (state_changed_native, status_native) else {
        return;
    };

    let power_supply_dir = std::path::PathBuf::from("/sys/class/power_supply");
    let last: Rc<Cell<Option<cordial_runtime::battery::Reading>>> = Rc::new(Cell::new(None));

    let report = move |reading: cordial_runtime::battery::Reading| {
        let previous = last.take();
        let changed = previous.as_ref() != Some(&reading);
        if changed {
            match cordial_runtime::battery::state_changed_args(&reading) {
                Some((status, plugged)) => {
                    // SAFETY: `state_changed_native` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                    match unsafe {
                        linker::game_activity::report_battery_state_changed(state_changed_native, status, plugged)
                    } {
                        Ok(()) => {
                            tracing::debug!(target: "battery", "reportBatteryStateChanged({status}, {plugged})")
                        }
                        Err(e) => tracing::warn!(target: "battery", "reportBatteryStateChanged failed: {e}"),
                    }
                }
                // No battery: see `battery::state_changed_args` for why that skips the
                // call.
                None => tracing::debug!(
                    target: "battery",
                    "no present battery; reportBatteryStateChanged skipped"
                ),
            }

            let b = reading.battery.as_ref();
            let fields = linker::game_activity::BatteryStatusFields {
                present: b.map(|b| b.present),
                percentage: b.and_then(|b| b.percentage).map(|p| p as i32),
                status: b.map(|b| b.status),
                health: b.and_then(|b| b.health),
                voltage_mv: b.and_then(|b| b.voltage_mv),
                current_now_ua: b.and_then(|b| b.current_now_ua),
                current_avg_ua: b.and_then(|b| b.current_avg_ua),
                charge_counter_uah: b.and_then(|b| b.charge_counter_uah),
                power_now_uw: b.and_then(|b| b.power_now_uw),
                technology: b.and_then(|b| b.technology.clone()),
                // The field is a `Float` in degrees, not Android's tenths of a degree
                // (native/battery.cpp).
                temperature_c: b.and_then(|b| b.temperature_tenths_c).map(|t| t as f32 / 10.0),
                plugged: reading.plugged,
            };
            // SAFETY: `status_native` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
            match unsafe { linker::game_activity::report_battery_status(status_native, &fields) } {
                Ok(()) => tracing::debug!(target: "battery", "reportBatteryStatus {fields:?}"),
                Err(e) => tracing::warn!(target: "battery", "reportBatteryStatus failed: {e}"),
            }
        }
        last.set(Some(reading));
    };

    report(cordial_runtime::battery::scan(&power_supply_dir));
    cordial_runtime::battery::watch(power_supply_dir, std::time::Duration::from_secs(15), report);
}
