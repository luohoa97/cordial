//! What the shell has that is not only the shell's.
//!
//! `cordial-shell` is a binary — see `main.rs` — and everything about the
//! chooser, settings and shell configuration stays inside it. The one part
//! that had to become a library is [`host_window`]: ADR-011 says the shell's
//! window and the engine's host window are the same window, and there is no
//! way to honour that sentence with two crates each building their own.
//!
//! `cordial-runtime` depends on this crate for that module alone.
//!
//! [`profile`] is here for a related but not identical reason. It is the
//! launcher's, not the window's — but the launcher is what takes ADR-012's
//! claim on a profile, and `cordial_runtime::profile` already implements the
//! same contract in a crate this one cannot depend on without a cycle. Putting
//! it in the library half means the runtime can adopt this copy and delete its
//! own without the code moving twice. See that module's header.
//!
//! [`network`] is here for the same shape of reason as
//! `profile`, deliberately placed rather than accidentally landing here: both
//! of Cordial's entry points — this crate's own `launch.rs`, and
//! `cordial-run` invoked directly, which AGENTS.md documents as fully
//! supported — need to refuse the same `vpn-required` profile the same way,
//! and `cordial-runtime` already depends on this crate for `host_window`, so
//! putting the gate here costs no new edge and needs no second copy.

// This crate's 15 unsafe sites are not the ABI edge ADR-036 carves out for
// `cordial-runtime`/`cordial-linker-sys`, but they are the same *kind* of
// boundary in miniature: `audio_devices.rs` calls the one C ABI
// `native/pipewire_backend.h` exposes, `profile.rs` takes the ADR-012 lock
// with `flock`/`fcntl`/`kill` on a raw fd and pid, and `host_window.rs` sets
// an environment variable before GTK reads it, which `glib` marks unsafe
// because `setenv` is not thread-safe against a concurrent `getenv`. None of
// it is memory-unsafe Rust hiding behind an `unsafe` marker; all of it is a
// syscall or an extern call that has no safe wrapper. Denying `unsafe_code`
// here and rewriting fifteen call sites to route through a hand-rolled safe
// shim would trade real, working code for the appearance of a clean crate —
// see ADR-036's discussion of why that trade was rejected workspace-wide.
#![allow(unsafe_code)]

mod build_remote;
pub mod branding;
pub mod doctor;
pub mod frame_rate_limit;
pub mod freeze_recovery;
// Which display backend a gamescope session gets; the launcher, `--doctor` and
// the loader all ask it, so it is here and not in any one of them.
pub mod gamescope;
pub mod editor;
pub mod host_window;
pub mod x11_editor;
pub mod json_highlight;
pub mod log_export;
pub mod rosemary_flags;
pub mod rosemary_login;
pub mod rosemary_overlay;
pub mod runtime_session;
pub mod session_log;
pub mod startup_watch;
pub mod network;
// What Cordial does only when the GPU is NVIDIA's, and the parsing the shell and
// the runtime both need for it. In the library half for the reason `network`
// is: `cordial-runtime` already depends on this crate and needs the same
// vendor gate and driver decode the launcher's diagnostics and crash page use.
pub mod nvidia;
pub mod plugin_listing;
pub mod plugin_preferences;
pub mod profile;
pub mod stacking_gate;
/// What "Play in VR" needs from the machine: the Quest build, an OpenXR
/// runtime, WiVRn's server (ADR-053). In the library so `--doctor` and the
/// launcher read the same answers.
pub mod vr;
/// The headset half of getting the Quest build: `adb`, behind a trait so each
/// state the setup pages handle is tested without a headset.
pub mod quest_adb;
pub mod title_bar;
// Not pulled in by `host_window` or `network` -- registered here on its own
// so `cordial-runtime` can reach it as `cordial_shell::refresh_watch`, which
// `refresh_watch.rs`'s own header names as the one thing left to do before
// its `watch` can be wired to the engine. Wiring `watch` itself onto the
// engine's own window is not done by this line alone -- see
// `crates/cordial-runtime/src/bin/load.rs`'s `wire_refresh_rate` for what
// that still needs and does not yet have.
pub mod refresh_watch;
pub mod secrets;
// `webview_policy` needs nothing beyond `gtk4::glib::Uri`, so it is always
// compiled and always under test -- see its own header on why it is the part
// that has to be right. `webview` needs `webkitgtk6.0-devel`, which is the
// `webview` feature's whole reason for existing (see `Cargo.toml`).
//
// Both used to be `mod`, private to the `cordial-shell` binary, and nothing
// else in that binary ever called `webview::open`. That made the module dead
// code in the strongest sense: not merely unused but unreachable from
// `cordial-runtime`, which is the crate that actually receives Roblox's
// `openWindow` request (`crates/cordial-runtime/src/webview.rs`). Declaring
// both here, the way `host_window` already is, is what makes that crate able
// to call them at all -- `main.rs` no longer declares its own copies, and
// nothing there used to reference them either.
/// Remembered window geometry. In the library rather than the shell binary
/// because the window Roblox runs in is built by `cordial-runtime`, which
/// depends on this crate and has to read and write the same records.
pub mod version;
pub mod gtk_renderer;
pub mod vulkan_probe;
pub mod window_state;
pub mod webview_policy;
pub mod webview_captcha;
#[cfg(feature = "webview")]
pub mod webview;

/// Whether the desktop is asking for a dark appearance.
///
/// Read from libadwaita's style manager, which is driven by
/// `org.freedesktop.appearance`'s `color-scheme` — the same source the rest of
/// the session uses, rather than a second opinion invented here.
///
/// This exists because `native/init_params.cpp` hardcoded Android's `uiMode`
/// night field to "no" and Roblox believed it, so the client stayed light
/// however the desktop was set. The engine was never ignoring the setting; it
/// was being told the wrong one.
///
/// **False when libadwaita is not initialised**, which is the honest answer for
/// a runtime started without the shell: no style manager means nobody has said,
/// and guessing dark would be as wrong as guessing light. `is_initialized`
/// rather than an unwrap, because this is called from the engine bring-up path
/// where a panic would take the client down over a colour.
pub fn prefers_dark() -> bool {
    // **`libadwaita::is_initialized()` panics if GTK is not up**, so it cannot
    // be used as the guard -- calling it early takes the process down with
    // "Gtk has to be initialized before using libadwaita". That is exactly what
    // happened when this was first called before `initializeNativeCode`, which
    // is where it has to be called from: the engine bakes `uiMode` into its
    // Configuration there, so anything read afterwards is read too late.
    //
    // So the setting is read through `gio`, which needs no display connection
    // and no `gtk_init`. `org.gnome.desktop.interface color-scheme` is the same
    // key the desktop's own appearance follows and the one libadwaita's style
    // manager watches, so this is the same answer from one layer down rather
    // than a second opinion.
    //
    // False when the schema is absent -- a desktop that does not publish it has
    // not said, and guessing dark would be as wrong as guessing light.
    use gtk4::gio;
    use gtk4::prelude::SettingsExt;
    const SCHEMA: &str = "org.gnome.desktop.interface";
    let Some(source) = gio::SettingsSchemaSource::default() else {
        return false;
    };
    if source.lookup(SCHEMA, true).is_none() {
        return false;
    }
    gio::Settings::new(SCHEMA).string("color-scheme") == "prefer-dark"
}
