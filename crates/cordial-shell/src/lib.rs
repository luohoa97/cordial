//! What the shell has that is not only the shell's.
//!
//! `cordial-shell` is a binary (`main.rs`), and everything about the landing page,
//! settings and shell configuration stays inside it. The library half is what
//! `--doctor` and the tests reach.
//!
//! What the runtime needs too is in crates of its own, so that `cordial-run` does not
//! depend on the launcher (ADR-055): `cordial-host-core` without GTK and
//! `cordial-window` with it. Both are re-exported here under the old paths.

// The launcher's library modules make a few `libc` calls, syscalls or externs
// with no safe wrapper. A hand-rolled shim to satisfy `deny(unsafe_code)` would
// only look cleaner (ADR-036).
#![allow(unsafe_code)]

pub use cordial_host_core::{
    branding, gamescope, gpu, i18n, network, nvidia, play_history, profile, secrets, stacking_gate, startup_watch,
    title_bar, version, vulkan_probe, web_sandbox, SETTINGS_UNAVAILABLE_MARKER, TEARDOWN_TIMEOUT_EXIT,
    TEARDOWN_TIMEOUT_MARKER, UNPACK_DISK_FULL_MARKER,
};
#[cfg(feature = "webview")]
pub use cordial_window::webview;
pub use cordial_window::{
    editor, gtk_renderer, host_window, portal_colour_scheme, prefers_dark, webview_captcha, webview_policy,
    window_state, x11_editor,
};

pub mod character;
pub mod doctor;
pub mod freeze_recovery;
pub mod json_highlight;
pub mod log_export;
pub use cordial_log as logging;
pub mod plugin_listing;
pub mod plugin_preferences;
/// The headset half of getting the Quest build: `adb`, behind a trait so each
/// state the setup pages handle is tested without a headset.
pub mod quest_adb;
pub mod rosemary_login;
pub mod runtime_session;
pub mod session_log;
pub mod settings_table;
/// What "Play in VR" needs from the machine: the Quest build, an OpenXR
/// runtime, WiVRn's server (ADR-053). In the library so `--doctor` and the
/// launcher read the same answers.
pub mod vr;
