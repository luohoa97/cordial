//! The key for [`super::sealed`], from `org.freedesktop.portal.Secret`.

use std::collections::HashMap;
use std::io::{ErrorKind, Read as _};
use std::os::fd::OwnedFd;
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::time::{Duration, Instant};

use zbus::{Connection, Fd, Variant};

use super::sealed::Key;
use super::SERVICE;

/// Within the first call's time ([`super::CALL_TIMEOUT`]), and too short to type a
/// password in.
const LIMIT: Duration = Duration::from_millis(1500);
/// Far more than any secret, for a backend that never stops writing.
const MOST: u64 = 4096;
/// How long a portal that was too slow is left alone. Doubled every time, since each
/// try can hold up a game that is waiting for a stored value.
const FIRST_WAIT: Duration = Duration::from_secs(5);

/// The portal's answer. A refusal is kept for good. A late one is not: the launcher
/// runs for days, and the portal may only have been starting.
#[derive(Default)]
pub(super) struct Kept {
    answer: Option<Result<Key, String>>,
    /// When to ask a late portal again, and how long that wait was.
    again: Option<(Instant, Duration)>,
}

impl Kept {
    /// `ask` also says how long it took.
    pub(super) fn key(
        &mut self,
        now: Instant,
        ask: impl FnOnce() -> (Result<Key, String>, Duration),
    ) -> Result<&Key, &str> {
        if self.answer.is_none() || self.again.is_some_and(|(at, _)| now >= at) {
            let (key, took) = ask();
            let wait = self.again.map_or(FIRST_WAIT, |(_, wait)| wait.saturating_mul(2));
            self.again = (key.is_err() && took >= LIMIT).then(|| (now + took + wait, wait));
            self.answer = Some(key);
        }
        match &self.answer {
            Some(Ok(key)) => Ok(key),
            Some(Err(why)) => Err(why),
            None => Err("the Secret portal was not asked"),
        }
    }
}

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

#[cfg(test)]
#[test]
fn a_late_portal_is_asked_again_and_a_refusal_is_not() {
    let start = Instant::now();
    let after = |seconds| start + Duration::from_secs(seconds);
    let late = || (Err("late".to_string()), LIMIT);
    let quick = |key| (key, Duration::ZERO);
    let unasked = || -> (Result<Key, String>, Duration) { panic!("asked again") };

    let mut kept = Kept::default();
    assert_eq!(kept.key(start, late).err(), Some("late"));
    assert_eq!(kept.key(after(6), unasked).err(), Some("late"));
    // Late again, so the next wait is twice as long.
    assert_eq!(kept.key(after(7), late).err(), Some("late"));
    assert_eq!(kept.key(after(18), unasked).err(), Some("late"));
    assert!(kept.key(after(19), || quick(Key::new(vec![7; 64]))).is_ok());
    assert!(kept.key(after(9999), unasked).is_ok());

    let mut kept = Kept::default();
    assert_eq!(kept.key(start, || quick(Err("refused".to_string()))).err(), Some("refused"));
    assert_eq!(kept.key(after(9999), unasked).err(), Some("refused"));
}
