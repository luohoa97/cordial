//! `notify.send`: a desktop notification through the freedesktop portal.
//!
//! Cordial owns the D-Bus connection; the plugin sends a summary and a body. The portal rather
//! than `org.freedesktop.Notifications`, because Flatpak reaches portals with no `--talk-name`
//! entry (ADR-007 on keeping those few).

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use zbus::blocking::Connection;
use zbus::zvariant::Value;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// Send one notification. `summary` is the title and must be non-empty, so a forgotten field is a
/// refusal rather than a blank toast.
pub fn send(summary: &str, body: &str) -> Result<(), String> {
    if summary.trim().is_empty() {
        return Err("notify.send needs a non-empty summary".into());
    }
    let conn = Connection::session().map_err(|e| format!("could not reach the session bus: {e}"))?;

    // The portal takes a sender-chosen id. Plugins cannot withdraw, so unique per call is enough.
    let id = format!("cordial-{}", NEXT_ID.fetch_add(1, Ordering::Relaxed));

    let mut notification: HashMap<&str, Value> = HashMap::new();
    notification.insert("title", Value::from(summary));
    notification.insert("body", Value::from(body));

    conn.call_method(
        Some("org.freedesktop.portal.Desktop"),
        "/org/freedesktop/portal/desktop",
        Some("org.freedesktop.portal.Notification"),
        "AddNotification",
        &(id.as_str(), notification),
    )
    .map_err(|e| format!("the notification portal refused the call: {e}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// CI and some sandboxes have no session bus, and whether the notification was seen cannot be
    /// asserted: the test only checks that the portal call round-trips.
    fn have_session_bus() -> bool {
        std::env::var_os("DBUS_SESSION_BUS_ADDRESS").is_some()
    }

    #[test]
    fn an_empty_summary_is_refused_before_any_bus_call() {
        // Checked first so this assertion holds even in environments with no
        // session bus at all — it is a payload-shape refusal, not a D-Bus
        // outcome.
        assert!(send("", "body").is_err());
        assert!(send("   ", "body").is_err());
    }

    /// Ignored because it posts a real notification to the developer's desktop. Run it
    /// deliberately when changing the portal call:
    ///
    /// ```text
    /// cargo test -p cordial-plugins -- --ignored notify
    /// ```
    #[test]
    #[ignore = "posts a real desktop notification; run with --ignored"]
    fn a_notification_round_trips_through_the_real_portal_when_one_is_reachable() {
        if !have_session_bus() {
            eprintln!("skipping: no DBUS_SESSION_BUS_ADDRESS in this environment");
            return;
        }
        match send("Cordial", "cargo test exercised notify.send") {
            Ok(()) => {}
            Err(e) => panic!("the portal call failed against a real session bus: {e}"),
        }
    }
}
