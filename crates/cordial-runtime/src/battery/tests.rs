use super::*;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;

fn scratch(tag: &str) -> std::path::PathBuf {
    let p = std::env::temp_dir().join(format!("cordial-battery-test-{tag}"));
    let _ = fs::remove_dir_all(&p);
    fs::create_dir_all(&p).unwrap();
    p
}

fn write(dir: &Path, name: &str, contents: &str) {
    fs::write(dir.join(name), contents).unwrap();
}

fn battery_dir(root: &Path, name: &str) -> std::path::PathBuf {
    let d = root.join(name);
    fs::create_dir_all(&d).unwrap();
    write(&d, "type", "Battery");
    d
}

fn mains_dir(root: &Path, name: &str, online: bool) -> std::path::PathBuf {
    let d = root.join(name);
    fs::create_dir_all(&d).unwrap();
    write(&d, "type", "Mains");
    write(&d, "online", if online { "1" } else { "0" });
    d
}

#[test]
fn a_machine_with_no_power_supply_directory_reads_as_no_battery() {
    let root = scratch("no-dir").join("does-not-exist");
    let r = scan(&root);
    assert_eq!(r, Reading { battery: None, plugged: None });
    assert_eq!(state_changed_args(&r), None);
}

#[test]
fn an_empty_power_supply_directory_reads_as_no_battery() {
    let root = scratch("empty");
    let r = scan(&root);
    assert_eq!(r, Reading { battery: None, plugged: None });
}

/// Mirrors this developer's own `BAT0`/`ADP1`: full, not charging because
/// full, on mains, no `health` or `temp` node at all.
#[test]
fn a_full_battery_on_mains_with_no_health_or_temp_node() {
    let root = scratch("bat0-adp1");
    let bat = battery_dir(&root, "BAT0");
    write(&bat, "present", "1");
    write(&bat, "capacity", "100");
    write(&bat, "status", "Not charging");
    write(&bat, "technology", "Li-ion");
    write(&bat, "voltage_now", "12903000");
    write(&bat, "current_now", "0");
    mains_dir(&root, "ADP1", true);

    let r = scan(&root);
    let b = r.battery.as_ref().expect("a battery entry was written");
    assert!(b.present);
    assert_eq!(b.percentage, Some(100));
    assert_eq!(b.status, status::NOT_CHARGING);
    assert_eq!(b.health, None, "no health node was written; must not be guessed at");
    assert_eq!(b.temperature_tenths_c, None);
    assert_eq!(b.voltage_mv, Some(12903));
    assert_eq!(r.plugged, Some(plugged::AC));
    assert_eq!(state_changed_args(&r), Some((status::NOT_CHARGING, plugged::AC)));
}

#[test]
fn a_desktop_with_no_battery_type_entry_reports_no_battery() {
    let root = scratch("desktop");
    mains_dir(&root, "ADP1", true);
    let r = scan(&root);
    assert_eq!(r.battery, None);
    // Mains is real information even with no battery to charge, and is
    // reported; the two-int call about a battery is not.
    assert_eq!(r.plugged, Some(plugged::AC));
    assert_eq!(state_changed_args(&r), None);
}

#[test]
fn a_battery_bay_reporting_not_present_is_not_reported_as_a_reading() {
    let root = scratch("not-present");
    let bat = battery_dir(&root, "BAT0");
    write(&bat, "present", "0");
    let r = scan(&root);
    let b = r.battery.as_ref().expect("the entry exists even though empty");
    assert!(!b.present);
    assert_eq!(state_changed_args(&r), None, "an absent battery has no state to report changing");
}

/// Two batteries: the first present one, sorted by directory name, wins —
/// see this module's header for why that specific rule and not a merge.
#[test]
fn two_batteries_the_first_sorted_present_one_is_reported() {
    let root = scratch("dual");
    let bat0 = battery_dir(&root, "BAT0");
    write(&bat0, "present", "0");
    let bat1 = battery_dir(&root, "BAT1");
    write(&bat1, "present", "1");
    write(&bat1, "capacity", "42");

    let r = scan(&root);
    // "First by name" is the rule, not "first present": preferring BAT1
    // should be a deliberate change.
    let b = r.battery.expect("BAT0 exists");
    assert!(!b.present);
    assert_eq!(b.percentage, None);
}

#[test]
fn a_malformed_capacity_file_is_ignored_rather_than_misparsed() {
    let root = scratch("malformed");
    let bat = battery_dir(&root, "BAT0");
    write(&bat, "present", "1");
    write(&bat, "capacity", "not-a-number");
    write(&bat, "status", "Charging");
    let r = scan(&root);
    let b = r.battery.expect("battery entry exists");
    assert_eq!(b.percentage, None);
    assert_eq!(b.status, status::CHARGING);
}

#[test]
fn an_out_of_range_capacity_is_dropped_rather_than_clamped() {
    let root = scratch("oor-capacity");
    let bat = battery_dir(&root, "BAT0");
    write(&bat, "present", "1");
    write(&bat, "capacity", "142");
    let r = scan(&root);
    assert_eq!(r.battery.unwrap().percentage, None);
}

#[test]
fn an_unrecognised_status_string_is_unknown_not_a_guess() {
    let root = scratch("weird-status");
    let bat = battery_dir(&root, "BAT0");
    write(&bat, "present", "1");
    write(&bat, "status", "Something a future kernel invents");
    let r = scan(&root);
    assert_eq!(r.battery.unwrap().status, status::UNKNOWN);
}

#[test]
fn a_missing_status_file_is_unknown_rather_than_a_default_guess() {
    let root = scratch("no-status-file");
    battery_dir(&root, "BAT0");
    let r = scan(&root);
    assert_eq!(r.battery.unwrap().status, status::UNKNOWN);
}

#[test]
fn a_ups_type_entry_does_not_count_as_a_battery_or_a_power_source() {
    let root = scratch("ups");
    let d = root.join("UPS0");
    fs::create_dir_all(&d).unwrap();
    write(&d, "type", "UPS");
    let r = scan(&root);
    assert_eq!(r.battery, None);
    assert_eq!(r.plugged, None);
}

#[test]
fn usb_pd_subtypes_still_count_as_usb() {
    let root = scratch("usb-pd");
    let d = root.join("usb0");
    fs::create_dir_all(&d).unwrap();
    write(&d, "type", "USB_PD");
    write(&d, "online", "1");
    let r = scan(&root);
    assert_eq!(r.plugged, Some(plugged::USB));
}

#[test]
fn charge_now_never_substitutes_for_the_distinct_charge_counter_node() {
    let root = scratch("charge-now-not-counter");
    let bat = battery_dir(&root, "BAT0");
    write(&bat, "present", "1");
    write(&bat, "charge_now", "3441000");
    let r = scan(&root);
    assert_eq!(
        r.battery.unwrap().charge_counter_uah,
        None,
        "charge_now must not be reported under the charge_counter name"
    );
}

#[test]
fn two_online_power_sources_are_reported_together() {
    let root = scratch("two-sources");
    mains_dir(&root, "ADP1", true);
    let d = root.join("usb0");
    fs::create_dir_all(&d).unwrap();
    write(&d, "type", "USB");
    write(&d, "online", "1");
    let r = scan(&root);
    assert_eq!(r.plugged, Some(plugged::AC | plugged::USB));
}

#[test]
fn a_slow_battery_read_does_not_hold_the_thread_that_reports_it() {
    // A FIFO stands in for a firmware that is slow to answer: opening it
    // blocks until somebody writes, and only the thread turning the loop does.
    // No turn is timed, since a loaded machine can delay any of them.
    let root = scratch("slow-read");
    let slow = battery_dir(&root, "BAT0").join("capacity");
    assert!(std::process::Command::new("mkfifo").arg(&slow).status().unwrap().success());

    // Releases a loop that did block, so that is a failure and not a hang.
    let (answered, waiting) = std::sync::mpsc::channel::<()>();
    let held = slow.clone();
    let watchdog = std::thread::spawn(move || {
        let stuck = waiting.recv_timeout(Duration::from_secs(30)).is_err();
        if stuck {
            fs::write(held, "80").unwrap();
        }
        stuck
    });

    let context = glib::MainContext::new();
    context
        .with_thread_default(|| {
            let got = std::rc::Rc::new(std::cell::Cell::new(None));
            let seen = got.clone();
            watch(root, Duration::from_millis(1), move |r| seen.set(r.battery.and_then(|b| b.percentage)));
            let started = std::time::Instant::now();
            let mut unanswered = Some(answered);
            while got.get().is_none() && started.elapsed() < Duration::from_secs(60) {
                context.iteration(false);
                // Opens only while a read is waiting at the other end, so this
                // is the loop's thread running with that read unanswered.
                if unanswered.is_some()
                    && let Ok(mut fifo) = fs::OpenOptions::new().write(true).custom_flags(libc::O_NONBLOCK).open(&slow)
                {
                    fifo.write_all(b"80").unwrap();
                    unanswered.take().unwrap().send(()).unwrap();
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            assert_eq!(got.get(), Some(80));
        })
        .unwrap();
    assert!(!watchdog.join().unwrap(), "the read held the thread that reports it");
}
