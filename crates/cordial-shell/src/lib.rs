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
// boundary in miniature: `profile.rs` takes the ADR-012 lock
// with `flock`/`fcntl`/`kill` on a raw fd and pid, and `host_window.rs` sets
// an environment variable before GTK reads it, which `glib` marks unsafe
// because `setenv` is not thread-safe against a concurrent `getenv`. None of
// it is memory-unsafe Rust hiding behind an `unsafe` marker; all of it is a
// syscall or an extern call that has no safe wrapper. Denying `unsafe_code`
// here and rewriting fifteen call sites to route through a hand-rolled safe
// shim would trade real, working code for the appearance of a clean crate —
// see ADR-036's discussion of why that trade was rejected workspace-wide.
#![allow(unsafe_code)]

pub mod branding;
mod build_remote;
pub mod doctor;
pub mod freeze_recovery;
// Which display backend a gamescope session gets; the launcher, `--doctor` and
// the loader all ask it, so it is here and not in any one of them.
pub mod editor;
pub mod gamescope;
pub mod host_window;
pub mod json_highlight;
pub mod log_export;
pub mod x11_editor;
pub use cordial_log as logging;
pub mod network;
pub mod rosemary_login;
pub mod runtime_session;
pub mod session_log;
pub mod startup_watch;
// What Cordial does only when the GPU is NVIDIA's, and the parsing the shell and
// the runtime both need for it. In the library half for the reason `network`
// is: `cordial-runtime` already depends on this crate and needs the same
// vendor gate and driver decode the launcher's diagnostics and crash page use.
pub mod nvidia;
pub mod plugin_listing;
pub mod plugin_preferences;
pub mod profile;
/// The headset half of getting the Quest build: `adb`, behind a trait so each
/// state the setup pages handle is tested without a headset.
pub mod quest_adb;
pub mod stacking_gate;
pub mod title_bar;
/// What "Play in VR" needs from the machine: the Quest build, an OpenXR
/// runtime, WiVRn's server (ADR-053). In the library so `--doctor` and the
/// launcher read the same answers.
pub mod vr;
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
pub mod gtk_renderer;
/// Remembered window geometry. In the library rather than the shell binary
/// because the window Roblox runs in is built by `cordial-runtime`, which
/// depends on this crate and has to read and write the same records.
pub mod version;
pub mod vulkan_probe;
pub mod webview_policy;
pub mod window_state;
pub use cordial_webview_core::captcha as webview_captcha;
#[cfg(feature = "webview")]
pub mod webview;

/// How long to wait for the settings portal before deciding nobody is there.
///
/// ADR-002 budgets the shell's first paint in milliseconds and this call sits in
/// front of it, so the number is a compromise rather than a safety margin: on a
/// session with a portal the reply comes back in about a millisecond and this is
/// never reached, and on one without it the bus refuses immediately rather than
/// hanging. What it actually bounds is the case in between — a portal that is
/// starting, or wedged — where half a second of default theming is a better
/// outcome than a launcher that appears to have failed to start.
const PORTAL_TIMEOUT_MS: i32 = 500;

/// The desktop's `org.freedesktop.appearance color-scheme`, asked for directly.
///
/// The launcher's `system_scheme` uses only the *presence* of an answer and
/// [`prefers_dark`] the value, so this does not interpret it. `ReadOne` first because
/// it is what current portals implement, then `Read`, which older ones offer and
/// which boxes the value one variant deeper; either shape is unwrapped by
/// following `v` down until something that is not a variant comes out.
///
/// Through `gio`: the shell already holds a GDBus connection through GTK, so
/// this portal query reuses it. The shared secret backend uses `zbus` separately.
pub fn portal_colour_scheme() -> Option<u32> {
    use gtk4::gio;
    use gtk4::glib::prelude::*;

    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()?;
    let arguments = ("org.freedesktop.appearance", "color-scheme").to_variant();

    for method in ["ReadOne", "Read"] {
        let Ok(reply) = bus.call_sync(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
            method,
            Some(&arguments),
            None,
            gio::DBusCallFlags::NONE,
            PORTAL_TIMEOUT_MS,
            gio::Cancellable::NONE,
        ) else {
            continue;
        };
        let mut value = reply.child_value(0);
        // `as_variant` logs a GLib critical when asked of anything else.
        while value.type_() == gtk4::glib::VariantTy::VARIANT {
            let Some(inner) = value.as_variant() else { break };
            value = inner;
        }
        if let Some(scheme) = value.get::<u32>() {
            return Some(scheme);
        }
    }
    None
}

/// Whether the desktop is asking for a dark appearance, which the runtime
/// passes to Roblox as the system theme.
///
/// The settings portal first, because it is the only one of the two that sees
/// the host from inside the Flatpak, and the one Plasma answers directly. Then
/// GSettings, for a session with no portal. Neither goes through libadwaita:
/// this runs in `cordial-run` before GTK is up, where
/// `libadwaita::is_initialized()` panics.
pub fn prefers_dark() -> bool {
    dark_from(portal_colour_scheme(), gsettings_colour_scheme().as_deref())
}

/// A portal answer of 0 is "no preference", which is what GNOME reports for its
/// light style, so anything but 1 is light. With no portal, only an explicit
/// `prefer-light` is light: not knowing is dark, the same guess the launcher
/// makes for itself (`shell_config::system_scheme`).
fn dark_from(portal: Option<u32>, gsettings: Option<&str>) -> bool {
    match (portal, gsettings) {
        (Some(scheme), _) => scheme == 1,
        (None, Some(scheme)) => scheme != "prefer-light",
        (None, None) => true,
    }
}

fn gsettings_colour_scheme() -> Option<String> {
    use gtk4::gio;
    use gtk4::prelude::SettingsExt;
    const SCHEMA: &str = "org.gnome.desktop.interface";
    gio::SettingsSchemaSource::default()?.lookup(SCHEMA, true)?;
    Some(gio::Settings::new(SCHEMA).string("color-scheme").to_string())
}

#[cfg(test)]
mod tests {
    use super::dark_from;

    #[test]
    fn the_portal_outranks_gsettings_and_silence_is_dark() {
        assert!(dark_from(Some(1), Some("prefer-light")));
        assert!(!dark_from(Some(2), Some("prefer-dark")));
        assert!(!dark_from(Some(0), None));
        assert!(!dark_from(None, Some("prefer-light")));
        assert!(dark_from(None, Some("prefer-dark")));
        assert!(dark_from(None, None));
    }
}
