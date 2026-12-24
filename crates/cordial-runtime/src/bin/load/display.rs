//! What the engine is told about the display and the battery.

use std::cell::Cell;
use std::rc::Rc;

use cordial_linker_sys as linker;
// `ListModelExt` and `Cast`, for walking `gdk::Display::monitors()`. The `gtk4` this
// crate already depends on: see Cargo.toml for why there can be only one version.
use gtk4::prelude::*;

use crate::natives::report_native;

/// The size the window is asked for, `CORDIAL_RESOLUTION=<w>x<h>` or 1280x720.
///
/// Roblox sizes its framebuffers and picks its interface assets from what the surface
/// reports, so this is the size the whole pipeline runs at. `CORDIAL_FULLSCREEN`
/// overrides it with the monitor's own.
pub(crate) fn requested_resolution() -> (u32, u32) {
    let Ok(v) = std::env::var("CORDIAL_RESOLUTION") else {
        return (1280, 720);
    };
    let mut parts = v.split(['x', 'X']).map(str::trim);
    if let (Some(Ok(w)), Some(Ok(h))) = (parts.next().map(str::parse::<u32>), parts.next().map(str::parse::<u32>)) {
        if w >= 320 && h >= 240 && w <= 7680 && h <= 4320 {
            return (w, h);
        }
    }
    tracing::warn!(target: "window", "CORDIAL_RESOLUTION={v:?} is not <w>x<h> within reason; using 1280x720");
    (1280, 720)
}

/// Every monitor GDK knows about, with the one the engine's window is mostly on marked
/// current. Empty before GDK is up.
///
/// Only from the thread that opened the window, which is the one that pumps it.
/// `INFERRED` with several monitors: nobody has watched the current one change there.
fn refresh_outputs() -> Vec<cordial_runtime::refresh::Output> {
    let Some(display) = gtk4::gdk::Display::default() else { return Vec::new() };

    // `None` until the window is realised; `current_for` then falls back to the
    // first plausible rate.
    let current_monitor = cordial_runtime::android::wayland::current()
        .and_then(|w| w.window().surface())
        .and_then(|s| display.monitor_at_surface(&s));

    let monitors = display.monitors();
    (0..monitors.n_items())
        .filter_map(|i| monitors.item(i))
        .filter_map(|obj| obj.downcast::<gtk4::gdk::Monitor>().ok())
        .map(|m| cordial_runtime::refresh::Output {
            hz: cordial_runtime::refresh::hz_from_millihertz(m.refresh_rate()),
            // Compares the underlying GObject, so two identical monitors side by side
            // are not confused for one.
            current: current_monitor.as_ref() == Some(&m),
        })
        .collect()
}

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

    // Shared by the call below and the hotplug callback, so a hotplug that leaves
    // the rate unchanged is not announced again (`refresh::worth_announcing`).
    let previous_current: Rc<Cell<Option<f32>>> = Rc::new(Cell::new(None));
    let announce = {
        let previous_current = previous_current.clone();
        move || {
            let outputs = refresh_outputs();
            let supported = cordial_runtime::refresh::supported_from(&outputs);
            if supported.is_empty() {
                tracing::debug!(target: "display", "no plausible output to report yet");
            } else {
                // SAFETY: `supported_native` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                match unsafe { linker::game_activity::pass_supported_refresh_rates(supported_native, &supported) } {
                    Ok(()) => tracing::info!(target: "display", "nativePassSupportedRefreshRates {supported:?}"),
                    Err(e) => tracing::warn!(target: "display", "nativePassSupportedRefreshRates failed: {e}"),
                }
            }
            let current = cordial_runtime::refresh::current_for(&outputs);
            if cordial_runtime::refresh::worth_announcing(previous_current.get(), current) {
                if let Some(hz) = current {
                    // The engine takes the rate as information and still runs at 60;
                    // "Display refresh" is the scheduler target set to it
                    // (`flags::display_refresh_flags`). Recorded before the re-apply
                    // is asked for, so the document that builds carries it (ADR-044).
                    cordial_runtime::refresh::note_announced(hz);
                    cordial_runtime::flag_reapply::request_apply();
                    // SAFETY: `current_native` is a native resolved via a symbol lookup against the loaded libroblox.so, which is never unloaded.
                    match unsafe { linker::game_activity::pass_current_refresh_rate(current_native, hz) } {
                        Ok(()) => tracing::info!(target: "display", "nativePassCurrentDisplayRefreshRate {hz}"),
                        Err(e) => tracing::warn!(target: "display", "nativePassCurrentDisplayRefreshRate failed: {e}"),
                    }
                }
            }
            previous_current.set(current);
        }
    };

    announce();

    // Hotplug only. GDK's `items-changed` fires from whichever code pumps the
    // process's one `glib::MainContext`, which `android::wayland` does on every tick.
    if let Some(display) = gtk4::gdk::Display::default() {
        display.monitors().connect_items_changed(move |_, _, _, _| announce());
    }
}

/// Tell the engine about the battery, and keep it told (`reportBatteryStateChanged`,
/// `reportBatteryStatus`). See `cordial_runtime::battery` for the sysfs read and for
/// what is `INFERRED` about the two integers.
///
/// Polled every fifteen seconds, as the Android app's `BatteryStatusObserver` does
/// (docs/traces/), and reported only when the reading differs from the last one.
/// Only the first read is made on this thread, before the game is up: see
/// [`cordial_runtime::battery::watch`].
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
