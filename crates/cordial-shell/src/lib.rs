//! What the shell has that is not only the shell's.
//!
//! `cordial-shell` is a binary — see `main.rs` — and everything about the
//! landing page, settings and shell configuration stays inside it. The library half
//! is what `--doctor` and the tests reach.
//!
//! What the runtime needs too is in crates of its own, so that `cordial-run`
//! does not depend on the launcher (ADR-055): `cordial-host-core` without GTK
//! and `cordial-window` with it. Both are re-exported here under the old paths.

// Not the ABI edge ADR-036 carves out for `cordial-runtime` and
// `cordial-linker-sys`, but the same kind of boundary in miniature: the
// launcher's library modules make a few `libc` calls. None of it is
// memory-unsafe Rust hiding behind an `unsafe` marker; all of it is a syscall
// or an extern call that has no safe wrapper. Denying `unsafe_code` here and
// routing each through a hand-rolled safe shim would trade real, working code
// for the appearance of a clean crate (see ADR-036's discussion of why that
// trade was rejected workspace-wide).
#![allow(unsafe_code)]

pub use cordial_host_core::{
    branding, gamescope, network, nvidia, play_history, profile, secrets, stacking_gate, startup_watch, title_bar,
    version, vulkan_probe, TEARDOWN_TIMEOUT_EXIT, TEARDOWN_TIMEOUT_MARKER,
};
#[cfg(feature = "webview")]
pub use cordial_window::webview;
pub use cordial_window::{
    editor, gtk_renderer, host_window, portal_colour_scheme, prefers_dark, refresh_watch, webview_captcha,
    webview_policy, window_state, x11_editor,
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
