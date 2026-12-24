//! Fetching the official Roblox Android build, at the user's request.
//!
//! [ADR-015](../../../docs/adr/ADR-015-fetching-the-roblox-build.md) draws the line: Cordial may
//! **download** the official build to the user's own machine and may never **ship** one (nothing
//! committed, vendored, bundled in a release artefact, served to a third party, or modified on the
//! way through). Nothing in this crate writes a Roblox byte anywhere but the user's own
//! directories, and nothing re-serves one. A mirror is permitted only with signature
//! verification ([ADR-025](../../../docs/adr/ADR-025-fetching-from-a-third-party-mirror.md)).
//!
//! [`version`] asks Roblox what the current build is, in the background after the window is up,
//! because a slow network must delay the answer rather than the window. [`changelog`] fetches the
//! release notes. [`engine`] reads the installed engine's version out of `libroblox.so` without a
//! network at all.
//!
//! [`download`] is the expensive half and the only part [`settings`] governs, together with
//! [`metered`]. [`apk`] applies ADR-014's extraction refusals to what arrived, [`install`] owns
//! where the result goes and the order that keeps a working build working, and [`cache`] stamps
//! the extracted engine with the APK it came from.
//!
//! Roblox serves a version for `WindowsPlayer`, `MacPlayer` and `WindowsStudio64`, answers HTTP
//! 500 for `AndroidApp`, and hosts no Android download, so this crate ships no URL for one.
//! `cargo run -p cordial-update --example update_probe` re-measures the endpoints.
//!
//! ## Failure names what it could not reach
//!
//! Every fallible entry point returns a value carrying the URL, bus name or path it could not get
//! an answer from. ADR-015 requires it: a fetcher that reports success on a URL Roblox has moved
//! leaves the user debugging a build that is quietly six months old.

// The one `unsafe` this crate ever had was `libc::flock` in
// `provider::exclusive`, and it is gone -- `rustix::fs::flock` does the same
// syscall safely. `forbid` rather than `deny` so a future contributor cannot
// quietly reopen this with a local `#[allow(unsafe_code)]`; reopening it
// takes removing this line, which is a change
// [ADR-036](../../../docs/adr/ADR-036-unsafe-is-a-boundary-not-a-convention.md)
// asks be justified on its own.
#![forbid(unsafe_code)]

pub mod apk;
pub mod apk_signature;
pub mod cache;
pub mod changelog;
pub mod deno;
pub mod download;
pub mod engine;
pub mod install;
pub mod mac;
pub mod metered;
pub mod provider;
pub mod quest;
pub mod rosemary;
pub mod settings;
pub mod store;
pub mod url_policy;
pub mod version;

/// Public so the probe can ask a URL this crate deliberately does *not* fetch
/// from — Roblox's deployment CDN — with Cordial's own truthful user agent
/// rather than a second ad-hoc client built beside it. That the CDN has no
/// Android path is the claim [`download::Source::official`] rests on, and a
/// claim nothing re-measures is a claim that decays without anybody noticing.
pub mod http;

mod sha256;

pub use sha256::Sha256Hash;

/// Why something Cordial had to reach did not answer.
///
/// One type for every network call in this crate, because the three ways a
/// fetch fails want telling apart by whoever reads the message: nothing
/// answered, something answered with a refusal, or something answered with a
/// body that was not what this code knows how to read. The URL is in all three,
/// which is the requirement ADR-015 states.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unreachable {
    /// Nothing answered: DNS, TLS, connection, timeout.
    Transport { url: String, why: String },
    /// Something answered, and it was not a success.
    Status { url: String, status: u16, body: String },
    /// Something answered successfully with a body this code cannot read.
    /// Distinct from [`Unreachable::Status`] on purpose: a 200 whose shape
    /// changed is Roblox having moved something, which is the failure ADR-015
    /// says must not present as "no update available".
    Malformed { url: String, why: String },
    /// The archive arrived intact and was refused.
    ///
    /// **Distinct from every other variant here on purpose.** The rest describe
    /// a network that did not deliver; this one describes a delivery that was
    /// rejected, which is the single outcome ADR-025 exists to produce and the
    /// one a user must not read as "try again in a minute". Reported through
    /// `Malformed` it looked like a transport glitch, which is the most
    /// misleading possible framing for "somebody served bytes Roblox did not
    /// sign".
    Refused { what: String, why: String },
    /// The user asked to stop. Not a failure: nothing is wrong, and the
    /// message must not read as though something is.
    Cancelled,
    /// There was nothing to reach. A source that needs no network still fails
    /// -- the local build is simply absent -- and folding that into a transport
    /// error would put a URL in a message about a missing file.
    NoSource { why: String },
}

impl std::fmt::Display for Unreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Unreachable::Refused { what, why } => write!(
                f,
                "The downloaded build was refused rather than installed: {why} ({what}). \
                 Nothing was installed and the build you have is untouched."
            ),
            Unreachable::Cancelled => write!(f, "Download stopped."),
            Unreachable::NoSource { why } => write!(f, "{why}"),
            Unreachable::Transport { url, why } => write!(f, "could not reach {url}: {why}"),
            Unreachable::Status { url, status, body } => {
                let body = body.trim();
                if body.is_empty() {
                    write!(f, "{url} answered HTTP {status}")
                } else {
                    write!(f, "{url} answered HTTP {status}: {}", first_line(body))
                }
            }
            Unreachable::Malformed { url, why } => {
                write!(f, "{url} sent a reply Cordial could not read: {why}")
            }
        }
    }
}

impl std::error::Error for Unreachable {}

/// One line of a server's body, capped.
///
/// An error page is occasionally an entire HTML document, and a message that
/// pastes one into a dialog is a message nobody reads.
fn first_line(body: &str) -> String {
    let line = body.lines().next().unwrap_or_default().trim();
    match line.char_indices().nth(200) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.to_string(),
    }
}

/// An empty directory under the temp dir for one test. The same test gets the
/// same one on every run, so that nothing piles up in a `/tmp` that is RAM, and
/// another checkout gets its own, so that two testing at once cannot empty each
/// other's.
#[cfg(test)]
pub(crate) fn scratch(tag: &str) -> std::path::PathBuf {
    use std::hash::{Hash, Hasher};
    let mut checkout = std::collections::hash_map::DefaultHasher::new();
    env!("CARGO_MANIFEST_DIR").hash(&mut checkout);
    let test = std::thread::current().name().unwrap_or("main").replace("::", ".");
    let dir = std::env::temp_dir().join(format!("cordial-update-tests-{:x}", checkout.finish())).join(test).join(tag);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
