//! What the engine is told it runs on when nothing chooses an identity.
//!
//! **One test in a file of its own**: the native side caches its answer on first
//! use, and `user_agent.rs` asks it for the tablet.

#![allow(unsafe_code)] // Tests set the environment, see ADR-036.

use cordial_runtime::flags::{DeviceProfile, DEVICE_PROFILE_ENV};
use cordial_runtime::webview::user_agent;

#[test]
fn with_nothing_set_the_engine_names_no_system() {
    // SAFETY: test only, see ADR-036.
    unsafe {
        std::env::remove_var(DEVICE_PROFILE_ENV);
        std::env::set_var("CORDIAL_ENGINE_VERSION", "2.732.0.1043");
    }

    // The Rust default is what gets logged and this is what gets sent.
    assert_eq!(DeviceProfile::default(), DeviceProfile::RobloxApp);
    // A sign-in check's window has to say Android (ADR-063), so the engine must not
    // name another system.
    assert_eq!(user_agent().as_deref(), Some("RobloxApp/2.732.1043(GlobalDist; Cordial)"));
}
