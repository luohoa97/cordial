//! What the engine is told about the display and the battery.

use std::cell::Cell;
use std::rc::Rc;

use cordial_linker_sys as linker;
// `ListModelExt` (`n_items`/`item`) and `Cast` (`downcast`), for
// `refresh_outputs` walking `gdk::Display::monitors()`. The same `gtk4` this
// crate already depends on for `instr_close_window` -- see that dependency's
// own comment in Cargo.toml for why a second gtk4-rs version is not an option.
use gtk4::prelude::*;

use crate::natives::report_native;

/// The render resolution, and why it is not simply the window size.
///
/// Roblox sizes its framebuffers and picks UI asset resolutions from what the
/// surface reports, so 1280x720 is not just a small window — it is the whole
/// pipeline running at 720p. On a 1920x1200 panel that is the difference
/// between a native image and an upscaled one.
///
/// `CORDIAL_RESOLUTION=<w>x<h>`; defaults to 1280x720, and `CORDIAL_FULLSCREEN`
/// overrides both with the monitor's own size.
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

/// Every monitor GDK currently knows about, as `cordial_runtime::refresh::Output`.
///
/// **This used to say no window was reachable from here, and that is now
/// wrong.** `android::wayland::WaylandWindow::window()` was added afterwards
/// specifically to unblock this function -- its own doc comment in
/// `android/wayland.rs` names `wire_refresh_rate` by name as one of the two
/// callers waiting on it -- and `android::wayland::current()` is already
/// called elsewhere in this file (see the asset and looper call sites above),
/// so reading it here follows the same thread rule that accessor documents:
/// safe because everything that reaches the window runs on the thread that
/// called `open`, which is the same thread `wire_refresh_rate`'s caller pumps.
/// The `monitor_at_surface` lookup itself is the identical pattern
/// `cordial_shell::refresh_watch::outputs` already uses and this project has
/// run, not a new one invented here.
///
/// **UNVERIFIED beyond that:** this has not been built or run -- see this
/// task's brief for why -- so treat the "current" it now marks as a claim,
/// not a result, until something has watched `nativePassCurrentDisplayRefreshRate`
/// actually fire on a multi-monitor machine.
///
/// `gdk::Display::default()` answers regardless of whether the window exists
/// yet, because GTK/GDK is initialised once, process-wide, as a side effect
/// of the engine's window opening (`cordial_shell::host_window::init_wayland`,
/// called from inside `wayland::open`) -- it does not itself need the window
/// object, only that something in the process has already brought GDK up.
/// Empty before that has happened, which `refresh::supported_from`/
/// `current_for` already treat as "nothing plausible is known" rather than a
/// fault.
fn refresh_outputs() -> Vec<cordial_runtime::refresh::Output> {
    let Some(display) = gtk4::gdk::Display::default() else { return Vec::new() };

    // The monitor the engine's own window is mostly on, if the window exists
    // and has been realised yet -- both ordinary things to not have yet at
    // the very first call, which `None` here already falls through to
    // `current_for`'s documented single-candidate fallback for.
    let current_monitor = cordial_runtime::android::wayland::current()
        .and_then(|w| w.window().surface())
        .and_then(|s| display.monitor_at_surface(&s));

    let monitors = display.monitors();
    (0..monitors.n_items())
        .filter_map(|i| monitors.item(i))
        .filter_map(|obj| obj.downcast::<gtk4::gdk::Monitor>().ok())
        .map(|m| cordial_runtime::refresh::Output {
            // Reusing `refresh::hz_from_millihertz` rather than repeating its
            // one-line body: `refresh_watch.rs` only re-derives that division
            // because the Cargo cycle noted in its header leaves it no other
            // choice, and load.rs is on the correct side of that edge.
            hz: cordial_runtime::refresh::hz_from_millihertz(m.refresh_rate()),
            // `gdk::Monitor` is a GObject wrapper, so this compares the
            // underlying pointer -- "the same monitor" is what that means
            // here, matching `refresh_watch.rs`'s identical comparison for
            // the identical reason: two identical monitors side by side must
            // not be confused for one.
            current: current_monitor.as_ref() == Some(&m),
        })
        .collect()
}

/// Tell the engine what the display can do, and keep it told.
///
/// `NativeGLInterface.nativePassSupportedRefreshRates`/
/// `nativePassCurrentDisplayRefreshRate` are exported by every build this
/// project has looked at and neither had ever been called -- see
/// `cordial_runtime::refresh` for the policy this follows.
///
/// **This used to say "current" could only be `current_for`'s single-candidate
/// fallback dressed up as a real answer, because nothing here could reach the
/// engine's window. That is no longer true** -- `refresh_outputs` now asks
/// `monitor_at_surface` about the engine's actual window (see that function's
/// own comment) -- but it is worth recording what the old design cost while it
/// stood: on a machine with two monitors running two different rates, this
/// function used to refuse to name a current rate at all, forever, because
/// nothing here could tell which output the window was on. If the picker this
/// investigation was opened over gates on the engine having been told a
/// current rate, that silence is one plausible reason it never appeared here
/// on exactly that kind of machine while it did under a host that always
/// answers `nativePassCurrentDisplayRefreshRate` unconditionally at startup.
///
/// **UNVERIFIED**: this has not been built or run -- see `refresh_outputs`'s
/// own comment and this task's brief for why. The measurement that would
/// confirm it: build, launch with two monitors attached at different rates,
/// and look for `refresh: nativePassCurrentDisplayRefreshRate` in the log
/// where before there was only `refresh: nativePassSupportedRefreshRates`.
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

    // Shared between the startup call below and the hotplug callback, so a
    // hotplug that leaves the rate unchanged does not re-announce -- see
    // `refresh::worth_announcing`'s own reasoning for why that matters.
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
            // `refresh_outputs` now marks the monitor the engine's window is
            // mostly on via `monitor_at_surface` (see that function's own
            // comment), so this no longer needs to refuse a "current" answer
            // just because more than one output exists -- that guard existed
            // only because every `Output` used to arrive with `current: false`
            // unconditionally. Before the window is realised `current_monitor`
            // is `None` for every output and `current_for` falls back to the
            // first plausible rate, same as the single-output case always got.
            let current = cordial_runtime::refresh::current_for(&outputs);
            if cordial_runtime::refresh::worth_announcing(previous_current.get(), current) {
                if let Some(hz) = current {
                    // The engine takes the rate as information and still runs
                    // at 60; "Display refresh" is the scheduler target set to
                    // it (`flags::display_refresh_flags`). Recorded
                    // before the re-apply below so the document it builds
                    // already carries it, and requested here because the
                    // launch-time document was built before any rate was known.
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

    // Hotplug only -- a monitor appearing or disappearing changes
    // `display.monitors()` regardless of where the window is, so this needs
    // no window reference either. GDK's `items-changed` fires from whichever
    // code pumps the process's one `glib::MainContext`, which
    // `android::wayland`'s own pump already does on every tick; nothing here
    // has to add a second pump loop.
    if let Some(display) = gtk4::gdk::Display::default() {
        display.monitors().connect_items_changed(move |_, _, _, _| announce());
    }
}

/// Tell the engine about the battery, and keep it told.
///
/// `NativeGLInterface.reportBatteryStateChanged`/`reportBatteryStatus` are
/// exported by every build this project has looked at and neither had ever
/// been called — see `cordial_runtime::battery` for the sysfs read and for
/// where the two-int call's argument meaning came from (settled that the two
/// things travel together and roughly how often; `INFERRED` on which int is
/// which and their exact numbering).
///
/// Polls `/sys/class/power_supply` every fifteen seconds — the cadence
/// `docs/traces/waydroid-roblox-startup.log.gz` shows the real Android app's
/// own `BatteryStatusObserver` using for this same job, not a number invented
/// here — well below the rate the engine itself polls cpufreq at, and only
/// calls the engine when the reading actually differs from the one last
/// reported, the same "do not re-announce nothing" shape `wire_refresh_rate`
/// above uses `worth_announcing` for.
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

    let report = move || {
        let reading = cordial_runtime::battery::scan(&power_supply_dir);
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
                // No battery present — see `battery::state_changed_args`'s own
                // doc for why that skips the call rather than inventing a
                // reading for a battery that does not exist.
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
                // The DTO field is `Float`, not `Integer` — a real degree
                // value, not Android's own tenths-of-a-degree convention. See
                // `native/battery.cpp`'s `CordialBatteryStatus` doc.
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

    report();

    gtk4::glib::timeout_add_local(std::time::Duration::from_secs(15), move || {
        report();
        gtk4::glib::ControlFlow::Continue
    });
}
