//! Whether this connection is one somebody pays for by the megabyte, from NetworkManager's
//! `Metered` property on the system bus.
//!
//! It has five values, and a phone hotspot commonly reports *guess-yes*. **Both guesses, unknown
//! and any unrecognised number count as metered**: only an explicit `NO` allows a background
//! download, and being wrong that way costs a button press. One machine has reported both
//! `GUESS_NO` and `NO`, so do not assume what the ordinary case reports.
//!
//! A Flatpak needs `--system-talk-name=org.freedesktop.NetworkManager`, or [`current`] returns
//! [`Metered::Unknown`]. The `NetworkMonitor` portal needs no grant but reports only a boolean.
//! `INFERRED` that GLib folds `No`, `GuessNo` and `Unknown` to `false`
//! ([ADR-015](../../../docs/adr/ADR-015-fetching-the-roblox-build.md)).

use std::fmt;

/// `NMMetered`, as NetworkManager defines it. [`Metered::Unrecognised`] keeps a value added later
/// from arriving as `No`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Metered {
    Unknown,
    Yes,
    No,
    GuessYes,
    GuessNo,
    Unrecognised(u32),
}

impl Metered {
    /// NetworkManager's numbering, from `NMMetered` in `nm-dbus-interface.h`.
    pub fn from_nm(value: u32) -> Self {
        match value {
            0 => Metered::Unknown,
            1 => Metered::Yes,
            2 => Metered::No,
            3 => Metered::GuessYes,
            4 => Metered::GuessNo,
            other => Metered::Unrecognised(other),
        }
    }

    /// Whether a download should be held back. "Everything except `No`", so a new variant cannot
    /// default to cheap.
    pub fn is_metered(self) -> bool {
        !matches!(self, Metered::No)
    }

    /// The sentence for a user told their download is waiting, without naming NetworkManager
    /// ([`Display`](std::fmt::Display) is the diagnostic token). The guesses keep their hedge, so
    /// a wired desktop's owner does not conclude Cordial is wrong.
    pub fn describe(self) -> String {
        match self {
            Metered::Unknown => "Cordial cannot tell whether this connection is metered".into(),
            Metered::Yes => "This connection is metered".into(),
            Metered::No => "This connection is not metered".into(),
            Metered::GuessYes => "This connection looks metered, such as a phone hotspot".into(),
            Metered::GuessNo => "This connection is probably not metered, but that is a guess".into(),
            // Still carries the number. Somebody meeting this has hit a value
            // added to NetworkManager since this was written, and the number is
            // the whole of what they need to fix it.
            Metered::Unrecognised(n) => {
                format!("Cordial does not recognise what this connection reported ({n})")
            }
        }
    }
}

impl fmt::Display for Metered {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Metered::Unknown => "unknown",
            Metered::Yes => "yes",
            Metered::No => "no",
            Metered::GuessYes => "guess-yes",
            Metered::GuessNo => "guess-no",
            Metered::Unrecognised(_) => "unrecognised",
        })
    }
}

const SERVICE: &str = "org.freedesktop.NetworkManager";
const OBJECT: &str = "/org/freedesktop/NetworkManager";

/// Ask NetworkManager. The error says what could not be reached, for the log: "no system bus" and
/// "NetworkManager is not running" are different machines to fix.
pub fn query() -> Result<Metered, String> {
    let connection = zbus::blocking::Connection::system()
        .map_err(|e| format!("no system bus, so {SERVICE} could not be asked: {e}"))?;
    let reply = connection
        .call_method(Some(SERVICE), OBJECT, Some("org.freedesktop.DBus.Properties"), "Get", &(SERVICE, "Metered"))
        .map_err(|e| format!("{SERVICE} did not answer Get(Metered): {e}"))?;
    // The body has to outlive the `Value` borrowed out of it, which is why this
    // is two bindings rather than a chain.
    let body = reply.body();
    let value: zbus::zvariant::Value =
        body.deserialize().map_err(|e| format!("{SERVICE} answered Get(Metered) with something unreadable: {e}"))?;
    match u32::try_from(&value) {
        Ok(n) => Ok(Metered::from_nm(n)),
        Err(e) => Err(format!("{SERVICE} answered Get(Metered) with {value:?}, not a u32: {e}")),
    }
}

/// What to act on: NetworkManager's answer, or metered. No NetworkManager means nobody asked, not
/// that the connection is free.
pub fn current() -> Metered {
    match query() {
        Ok(m) => m,
        Err(why) => {
            tracing::info!(target: "update", "treating the connection as metered: {why}");
            Metered::Unknown
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_numbering_is_networkmanagers() {
        assert_eq!(Metered::from_nm(0), Metered::Unknown);
        assert_eq!(Metered::from_nm(1), Metered::Yes);
        assert_eq!(Metered::from_nm(2), Metered::No);
        assert_eq!(Metered::from_nm(3), Metered::GuessYes);
        assert_eq!(Metered::from_nm(4), Metered::GuessNo);
        assert_eq!(Metered::from_nm(9), Metered::Unrecognised(9));
    }

    #[test]
    fn only_an_explicit_no_counts_as_unmetered() {
        // The rule the whole module exists for. A guess-yes read as cheap is
        // somebody's phone plan paying for 115 MB they did not ask for; the
        // symmetric mistake costs a button press.
        assert!(!Metered::No.is_metered());
        for m in [Metered::Unknown, Metered::Yes, Metered::GuessYes, Metered::GuessNo, Metered::Unrecognised(7)] {
            assert!(m.is_metered(), "{m} must be treated as metered");
        }
    }

    #[test]
    fn a_guess_no_is_metered_and_that_is_the_ordinary_desktop() {
        // Guess-no is what an ordinary LAN can answer, so the default settings hold the download
        // there, and guesses must not come to go the way they lean.
        assert!(Metered::GuessNo.is_metered());
        assert!(Metered::GuessNo.describe().contains("guess"));
        // And it says so without naming a system service at somebody who asked
        // about their data allowance.
        for m in [Metered::Unknown, Metered::Yes, Metered::No, Metered::GuessYes, Metered::GuessNo] {
            assert!(!m.describe().contains("NetworkManager"), "{}", m.describe());
        }
    }
}
