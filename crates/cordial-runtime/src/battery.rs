//! What Cordial tells the engine about the battery, read from
//! `/sys/class/power_supply`, the job Android's application does:
//!
//! ```text
//! NativeGLInterface.reportBatteryStateChanged(II)V
//! NativeGLInterface.reportBatteryStatus(Lcom/roblox/engine/jni/model/BatteryStatus;)V
//! ```
//!
//! **The meaning and numbering of the two ints is `INFERRED`**, from Android's
//! `BatteryManager` `BATTERY_STATUS_*` and `BATTERY_PLUGGED_*`: the dex's
//! `BatteryStatus` enums have exactly their member sets, and a real-device trace
//! (`docs/traces/waydroid-roblox-startup.log.gz`) logs the pair about every
//! fifteen seconds:
//!
//! ```text
//! I BatteryStatusObserver: startObserving
//! I rbx.perfdata: perfdata battery AC CHARGING 0uAmps 0mW
//! ```
//!
//! A field the kernel does not expose is `None`, never a made-up number, and a
//! desktop has no battery rather than a full one. With two batteries `scan` takes
//! the first by name that reports present (`INFERRED`).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use gtk4::{gio, glib};

/// Android's own `BatteryManager.BATTERY_STATUS_*` values. Public SDK
/// constants, not anything read out of Roblox's binary.
pub mod status {
    pub const UNKNOWN: i32 = 1;
    pub const CHARGING: i32 = 2;
    pub const DISCHARGING: i32 = 3;
    pub const NOT_CHARGING: i32 = 4;
    pub const FULL: i32 = 5;
}

/// Android's own `BatteryManager.BATTERY_PLUGGED_*` values — a bitmask, which
/// is why `scan` ORs together every online power-source entry rather than
/// picking just one.
pub mod plugged {
    pub const NOT_PLUGGED: i32 = 0;
    pub const AC: i32 = 1;
    pub const USB: i32 = 2;
    pub const WIRELESS: i32 = 4;
    pub const DOCK: i32 = 8;
}

/// Android's own `BatteryManager.BATTERY_HEALTH_*` values.
pub mod health {
    pub const UNKNOWN: i32 = 1;
    pub const GOOD: i32 = 2;
    pub const OVERHEAT: i32 = 3;
    pub const DEAD: i32 = 4;
    pub const OVER_VOLTAGE: i32 = 5;
    pub const UNSPECIFIED_FAILURE: i32 = 6;
    pub const COLD: i32 = 7;
}

/// One battery-type sysfs entry. Drivers answer different subsets, hence the
/// `Option`s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Battery {
    pub present: bool,
    /// 0-100, from `capacity`.
    pub percentage: Option<u8>,
    /// Always known: an unrecognised or missing `status` file reads as
    /// `status::UNKNOWN`, which is itself one of Android's real values, not a
    /// sentinel meaning "Cordial could not tell".
    pub status: i32,
    pub health: Option<i32>,
    pub voltage_mv: Option<i32>,
    pub current_now_ua: Option<i32>,
    pub current_avg_ua: Option<i32>,
    /// From `charge_counter` only: `charge_now` is a different node, not a
    /// substitute.
    pub charge_counter_uah: Option<i32>,
    pub power_now_uw: Option<i32>,
    pub technology: Option<String>,
    /// Tenths of a degree Celsius, straight from `temp` — the kernel and
    /// Android's own `EXTRA_TEMPERATURE` already agree on that unit, so this is
    /// a passthrough, not a conversion.
    pub temperature_tenths_c: Option<i32>,
}

/// One poll of `/sys/class/power_supply`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    /// `None` when no `type == "Battery"` entry exists at all — an ordinary
    /// desktop, not an error condition.
    pub battery: Option<Battery>,
    /// Android's `EXTRA_PLUGGED`: the OR of `plugged::*` for each online supply,
    /// or `NOT_PLUGGED`. `None` only when there is no supply to ask.
    pub plugged: Option<i32>,
}

fn trimmed(path: &Path) -> Option<String> {
    let s = fs::read_to_string(path).ok()?;
    let s = s.trim();
    if s.is_empty() {
        None
    } else {
        Some(s.to_string())
    }
}

fn read_int(path: &Path) -> Option<i32> {
    trimmed(path)?.parse().ok()
}

fn map_status(s: &str) -> i32 {
    match s {
        "Charging" => status::CHARGING,
        "Discharging" => status::DISCHARGING,
        "Not charging" => status::NOT_CHARGING,
        "Full" => status::FULL,
        // Includes the kernel's own "Unknown" and anything this project has
        // not seen a battery driver report yet — treated the same as absent,
        // rather than guessed at.
        _ => status::UNKNOWN,
    }
}

/// `None` only when the file is missing entirely — an unrecognised *value* in
/// a `health` file that does exist still resolves to `health::UNKNOWN`, which
/// is a real Android value, not "Cordial does not know".
fn map_health(s: &str) -> i32 {
    match s {
        "Good" => health::GOOD,
        "Overheat" | "Hot" | "Warm" => health::OVERHEAT,
        "Dead" => health::DEAD,
        "Over voltage" => health::OVER_VOLTAGE,
        "Unspecified failure"
        | "Watchdog timer expire"
        | "Safety timer expire"
        | "Over current"
        | "Calibration required" => health::UNSPECIFIED_FAILURE,
        "Cold" | "Cool" => health::COLD,
        _ => health::UNKNOWN,
    }
}

/// The kernel `type` values that are a power *source*. `USB` covers every USB
/// subtype.
fn map_plug_kind(type_str: &str) -> Option<i32> {
    if type_str == "Mains" {
        Some(plugged::AC)
    } else if type_str.starts_with("USB") {
        Some(plugged::USB)
    } else if type_str == "Wireless" {
        Some(plugged::WIRELESS)
    } else if type_str == "Dock" {
        Some(plugged::DOCK)
    } else {
        None
    }
}

fn read_battery(dir: &Path) -> Battery {
    // Absent on some drivers, and the entry existing suggests it is real.
    let present = trimmed(&dir.join("present")).map(|s| s == "1").unwrap_or(true);
    let percentage = trimmed(&dir.join("capacity"))
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|v| (0..=100).contains(v))
        .map(|v| v as u8);
    let status_val = trimmed(&dir.join("status")).as_deref().map(map_status).unwrap_or(status::UNKNOWN);
    let health_val = trimmed(&dir.join("health")).as_deref().map(map_health);
    let voltage_mv = read_int(&dir.join("voltage_now")).map(|uv| uv / 1000);
    let current_now_ua = read_int(&dir.join("current_now"));
    let current_avg_ua = read_int(&dir.join("current_avg"));
    let charge_counter_uah = read_int(&dir.join("charge_counter"));
    let power_now_uw = read_int(&dir.join("power_now"));
    let technology = trimmed(&dir.join("technology"));
    let temperature_tenths_c = read_int(&dir.join("temp"));

    Battery {
        present,
        percentage,
        status: status_val,
        health: health_val,
        voltage_mv,
        current_now_ua,
        current_avg_ua,
        charge_counter_uah,
        power_now_uw,
        technology,
        temperature_tenths_c,
    }
}

/// Scan `power_supply_dir` for a battery and whatever is supplying power. A
/// missing or empty directory reads as neither, which is true on many machines.
pub fn scan(power_supply_dir: &Path) -> Reading {
    let mut battery: Option<Battery> = None;
    let mut plugged_bits: Option<i32> = None;

    let mut entries: Vec<_> = fs::read_dir(power_supply_dir)
        .map(|rd| rd.filter_map(|e| e.ok()).map(|e| e.path()).collect())
        .unwrap_or_default();
    // Sorted so which entry wins when a machine has more than one battery is
    // at least deterministic, and so this module's own tests can pin it.
    entries.sort();

    for entry in entries {
        let Some(type_str) = trimmed(&entry.join("type")) else { continue };
        // A mouse or gamepad battery: it powers that device, not this computer.
        if trimmed(&entry.join("scope")).as_deref() == Some("Device") {
            continue;
        }
        if type_str == "Battery" {
            if battery.is_none() {
                battery = Some(read_battery(&entry));
            }
        } else if let Some(bit) = map_plug_kind(&type_str) {
            let online = trimmed(&entry.join("online")).map(|s| s == "1").unwrap_or(false);
            if online {
                plugged_bits = Some(plugged_bits.unwrap_or(0) | bit);
            } else {
                plugged_bits = plugged_bits.or(Some(0));
            }
        }
    }

    Reading { battery, plugged: plugged_bits }
}

/// `(status, plugged)` for `reportBatteryStateChanged`, or `None` to skip the
/// call: no battery, or an empty bay. The two-int call has no way to say "there
/// is no battery", so it is not invented.
pub fn state_changed_args(r: &Reading) -> Option<(i32, i32)> {
    let b = r.battery.as_ref()?;
    if !b.present {
        return None;
    }
    Some((b.status, r.plugged.unwrap_or(plugged::NOT_PLUGGED)))
}

/// Read the battery every `every` on a worker thread and hand each reading to
/// `report` on this one, whose `MainContext` must be pumped.
///
/// **A read is a question to the firmware and can take seconds.** On the input
/// thread it held key releases and the character walked on (#108).
pub fn watch(dir: PathBuf, every: Duration, mut report: impl FnMut(Reading) + 'static) {
    glib::spawn_future_local(async move {
        loop {
            glib::timeout_future(every).await;
            let dir = dir.clone();
            let Ok(reading) = gio::spawn_blocking(move || scan(&dir)).await else {
                tracing::warn!(target: "startup", "reading the battery failed; Roblox keeps the last level it was told");
                return;
            };
            report(reading);
        }
    });
}

#[cfg(test)]
mod tests;
