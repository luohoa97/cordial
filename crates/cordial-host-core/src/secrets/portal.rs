//! The key for [`super::sealed`], from `org.freedesktop.portal.Secret`.

use std::collections::HashMap;
use std::io::{ErrorKind, Read as _};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::Duration;

use zbus::{Connection, Fd, Variant};

use super::sealed::Key;
use super::SERVICE;

/// Within the first call's time ([`super::CALL_TIMEOUT`]), and too short to type a
/// password in.
const LIMIT: Duration = Duration::from_millis(1500);
/// Far more than any secret, for a backend that never stops writing.
const MOST: u64 = 4096;

/// Only a sandboxed application has an identity that the portal can keep a secret
/// for, and only the Flatpak is to lose the keyring.
pub(super) fn wanted() -> bool {
    Path::new("/.flatpak-info").exists()
}

/// Ask for this application's secret. The caller has seen that the keyring is open.
///
/// **The portal unlocks a locked keyring, and that is a password dialog.** So it is
/// asked only when the service whose `Locked` was read is itself what answers for it:
/// KeePassXC can be open while the KWallet behind the portal is not.
pub(super) fn key(bus: &Connection) -> Result<Key, String> {
    let path = "/org/freedesktop/portal/desktop";
    let answers: String =
        cordial_bus::call(bus, SERVICE, path, "org.freedesktop.DBus.Introspectable", "Introspect", &())
            .map_err(|_| "this keyring is not one the Secret portal uses".to_string())?;
    if !answers.contains("\"org.freedesktop.impl.portal.Secret\"") {
        return Err("this keyring is not one the Secret portal uses".to_string());
    }

    let failed = |e: std::io::Error| format!("the Secret portal's answer could not be read ({e})");
    let (ours, theirs) = UnixStream::pair().map_err(failed)?;
    let body = (Fd::from(OwnedFd::from(theirs)), HashMap::<&str, Variant<'_>>::new());
    let (code, results) =
        cordial_bus::portal_request(bus, "org.freedesktop.portal.Secret", "RetrieveSecret", &body, LIMIT)
            .map_err(|e| format!("the Secret portal cannot be used ({e})"))?;
    if code != 0 {
        return Err(format!("the Secret portal refused (code {code})"));
    }
    // To be given back with the next request, or the secret may be another one. No
    // backend is known to send it, and xdg-desktop-portal does not pass it on.
    if results.contains_key("token") {
        return Err("the Secret portal wants its token kept, which Cordial does not do".to_string());
    }
    // It is all there once the portal has answered, and a copy of the other end left
    // open somewhere must not be waited for.
    ours.set_nonblocking(true).map_err(failed)?;
    let mut secret = Vec::new();
    match ours.take(MOST).read_to_end(&mut secret) {
        Err(e) if e.kind() != ErrorKind::WouldBlock => Err(failed(e)),
        _ => Key::new(secret),
    }
}
