//! A process of its own, because the filter is the process's.

#![allow(unsafe_code)] // Tests set the environment, see ADR-036.

use tracing::{enabled, Level};

/// One callsite asked again after each change, as `trace_mouse` is.
fn mouse() -> bool {
    enabled!(target: "input::mouse", Level::TRACE)
}

#[test]
fn a_running_process_can_be_asked_for_more_and_for_less() {
    // SAFETY: test only, see ADR-036.
    unsafe { std::env::remove_var("CORDIAL_LOG") };
    assert!(cordial_log::set_filter("input=trace").is_err(), "nothing to change before init");
    cordial_log::init(false);
    assert!(!mouse());

    cordial_log::set_filter("input::mouse=trace").unwrap();
    assert!(mouse() && enabled!(target: "engine", Level::DEBUG), "adds to the default");
    assert_eq!(cordial_log::active_filter(), "info,engine=debug,input::mouse=trace");

    assert!(cordial_log::set_filter("input=loud").is_err());
    assert!(mouse(), "a bad filter changes nothing");

    cordial_log::set_filter("").unwrap();
    assert!(!mouse());
    assert_eq!(cordial_log::active_filter(), cordial_log::DEFAULT_FILTER);

    cordial_log::set_filter(cordial_log::DETAILED_FILTER).unwrap();
    assert!(!mouse() && enabled!(target: "startup", Level::DEBUG) && !enabled!(target: "zbus", Level::DEBUG));
}
