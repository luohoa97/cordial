//! The GTK code the launcher and the runtime both need.
//!
//! ADR-011 says the shell's window and the engine's host window are the same
//! window, and there is no way to honour that sentence with two crates each
//! building their own, so [`host_window`] and what hangs off it are here. These
//! modules began in `cordial-shell`'s library half, which made
//! `cordial-runtime` depend on the launcher for them (ADR-055). `cordial-shell`
//! re-exports each under its old path.

// ADR-036. Not the Android ABI edge of `cordial-runtime` and
// `cordial-linker-sys`, but the same kind of boundary in miniature:
// `host_window.rs` and `gtk_renderer.rs` set an environment variable before GTK
// reads it, which `glib` marks unsafe because `setenv` is not thread-safe
// against a concurrent `getenv`, and `x11_editor.rs` calls Xlib. None of it is
// memory-unsafe Rust hiding behind an `unsafe` marker; all of it is a syscall
// or an extern call that has no safe wrapper.
#![allow(unsafe_code)]

// The modules below name these as `crate::`, as they did when both halves were
// one library.
use cordial_host_core::{branding, nvidia, startup_watch, title_bar, version, vulkan_probe};

pub mod editor;
pub mod gtk_renderer;
pub mod host_window;
// Here rather than in the launcher so that the runtime can reach it: its own
// header names wiring `watch` onto the engine's window as what is left to do,
// and `crates/cordial-runtime/src/bin/load/`'s `wire_refresh_rate` says what
// that still needs.
pub mod refresh_watch;
// `webview_policy` needs nothing beyond `gtk4::glib::Uri`, so it is always
// compiled and always under test -- see its own header on why it is the part
// that has to be right. `webview` needs `webkitgtk6.0-devel`, which is the
// `webview` feature's whole reason for existing (see `Cargo.toml`).
pub mod webview_policy;
/// Remembered window geometry, which the launcher's window and the one Roblox
/// runs in both read and write.
pub mod window_state;
pub mod x11_editor;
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
