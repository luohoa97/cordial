//! What the engine is told it runs on when nothing chooses an identity.
//!
//! **One test in a file of its own**: the native side caches its answer on first
//! use, and `user_agent.rs` asks it for the tablet.

use cordial_runtime::flags::{DeviceProfile, DEVICE_PROFILE_ENV};
use cordial_runtime::webview::{native_bridge_user_agent, user_agent};

#[test]
fn with_nothing_set_the_engine_and_a_sign_in_check_do_not_contradict_each_other() {
    std::env::remove_var(DEVICE_PROFILE_ENV);
    std::env::set_var("CORDIAL_ENGINE_VERSION", "2.732.0.1043");

    // The Rust default is what gets logged and this is what gets sent.
    assert_eq!(DeviceProfile::default(), DeviceProfile::RobloxApp);
    let engine = user_agent().expect("the native side answers");
    assert_eq!(engine, "RobloxApp/2.732.1043(GlobalDist; Cordial)");

    // The check's window has to say Android (ADR-063), so the engine must not name
    // another system, and its string must still yield a version for the window.
    let window = native_bridge_user_agent(&engine).expect("a version to carry over");
    assert!(window.contains("ROBLOX Android App 2.732.1043 "), "{window}");
}
