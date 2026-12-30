//! Fetching the official Roblox Android build, at the user's request.
//!
//! [ADR-015](../../../docs/adr/ADR-015-fetching-the-roblox-build.md): Cordial may **download** the
//! official build to the user's own machine and may never **ship** one (nothing committed,
//! vendored, bundled in a release, served to a third party, or modified on the way through).
//! Nothing here writes a Roblox byte outside the user's own directories. A mirror is permitted
//! only with signature verification
//! ([ADR-025](../../../docs/adr/ADR-025-fetching-from-a-third-party-mirror.md)).
//!
//! [`version`] asks Roblox what the current build is, after the window is up so that a slow
//! network delays the answer and not the window; [`changelog`] fetches the notes; [`engine`] reads
//! the installed version out of `libroblox.so` offline. [`settings`] and [`metered`] govern when a
//! download may run, [`apk`] applies ADR-014's extraction refusals, [`install`] owns where the
//! result goes and the order that keeps a working build working, and [`cache`] stamps the
//! extracted engine with its APK.
//!
//! Roblox hosts no Android download (`cargo run -p cordial-update --example update_probe`
//! re-measures), so this crate ships no URL for one.
//!
//! Every fallible entry point names the URL, bus name or path it got no answer from, as ADR-015
//! requires: success on a URL Roblox has moved would leave a build quietly months old.

// `forbid` rather than `deny`, so a local `#[allow(unsafe_code)]` cannot reopen it: removing this
// line needs its own justification
// ([ADR-036](../../../docs/adr/ADR-036-unsafe-is-a-boundary-not-a-convention.md)).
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

/// Public so `update_probe` can ask a URL this crate does not fetch from, Roblox's CDN, with
/// Cordial's own user agent. [`download::Source::official`] rests on what it finds.
pub mod http;

mod sha256;

pub use sha256::Sha256Hash;

/// Why something Cordial had to reach did not answer. Every network call uses it, to tell no
/// answer from a refusal from an unreadable body, and each names the URL (ADR-015).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unreachable {
    /// Nothing answered: DNS, TLS, connection, timeout.
    Transport { url: String, why: String },
    /// Something answered, and it was not a success.
    Status { url: String, status: u16, body: String },
    /// Something answered with a body this code cannot read. Distinct from
    /// [`Unreachable::Status`]: a changed 200 must not present as "no update available" (ADR-015).
    Malformed { url: String, why: String },
    /// The archive arrived intact and was refused (ADR-025). Separate so that "somebody served
    /// bytes Roblox did not sign" never reads as a transport glitch to retry.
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

/// One line of a server's body, capped: an error page can be a whole HTML document.
fn first_line(body: &str) -> String {
    let line = body.lines().next().unwrap_or_default().trim();
    match line.char_indices().nth(200) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.to_string(),
    }
}

/// The engine literal this crate's own scanner looks for, in bytes a test wrote.
/// Nothing here comes from Roblox.
#[cfg(test)]
pub(crate) fn engine_bytes(version: &str) -> Vec<u8> {
    let mut v = b"\0not an engine, just the shape of one\0".to_vec();
    v.extend_from_slice(version.as_bytes());
    v.push(0);
    v
}

/// A zip at `path` holding `entries`.
#[cfg(test)]
pub(crate) fn zip_at(path: &std::path::Path, entries: &[(&str, &[u8])]) {
    use std::io::Write;
    let mut w = zip::ZipWriter::new(std::fs::File::create(path).unwrap());
    for (name, body) in entries {
        w.start_file(*name, zip::write::SimpleFileOptions::default()).unwrap();
        w.write_all(body).unwrap();
    }
    w.finish().unwrap();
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
