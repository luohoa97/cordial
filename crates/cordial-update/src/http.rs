//! The one HTTP client this crate uses.
//!
//! **Status codes are not errors.** ureq turns 4xx and 5xx into `Err` and discards the body, and
//! the body is where Roblox says what went wrong: a 500 outage for `AndroidApp` and a 400 for a
//! name Cordial got wrong must be told apart.
//!
//! **Cordial says it is Cordial** (ADR-015: never pretend to be the official client).
//!
//! **Redirects are walked and re-checked**, as for a mirror ([`crate::url_policy`]). The URLs here
//! are compile-time constants, so the risk is a redirect taking the request off the host it was
//! sent to, and every hop must stay on that host.

use crate::url_policy;
use crate::Unreachable;
use std::io::Read as _;
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// Identifies this as Cordial, truthfully. ADR-015: never pretends to be the
/// official client.
pub const USER_AGENT: &str = concat!("Cordial/", env!("CARGO_PKG_VERSION"), " (Linux)");

/// How long to wait for the connection itself. `url_policy::agent`'s other
/// knob; `mirror` measured the same number and there is no reason for a
/// metadata request here to wait longer to find out nobody is answering.
const CONNECT: Duration = Duration::from_secs(10);

/// Long enough for a CDN having a slow morning, short enough that the
/// background check after launch does not hold a thread for a minute. Nothing
/// waits on this: the check runs after the window is up.
const TIMEOUT: Duration = Duration::from_secs(20);

/// Roblox's settings CDN answers a bad application name with a well-formed JSON
/// error body of a few dozen bytes, and its release-notes listing is a few
/// hundred kilobytes. Anything larger than this from a *metadata* endpoint is
/// not metadata, and reading it into a `String` would be the fetcher's own
/// denial of service. The APK download does not come through here — see
/// [`crate::download`], which streams.
const MAX_BODY: u64 = 8 * 1024 * 1024;

/// How long the connections are kept after the last request. ureq has a limit of
/// its own that does nothing in 3.3.0: `Connection::age` subtracts a time from
/// itself. Without one, a search after a change of network waits [`TIMEOUT`] for
/// an answer on a connection that no longer goes anywhere.
const KEEP: Duration = Duration::from_secs(15);

/// The agent the last request used, and when. A new one for each request meant a
/// new connection for each: 459 ms for a game search against 280 on a kept one
/// (medians of 12 pairs, 2026-12-22).
static LAST: Mutex<Option<(SystemTime, ureq::Agent)>> = Mutex::new(None);

/// The agent to use at `now`, and whether it may have connections already.
///
/// The wall clock, because the monotonic one stands still while the machine
/// sleeps.
fn agent(last: &mut Option<(SystemTime, ureq::Agent)>, now: SystemTime) -> (ureq::Agent, bool) {
    let kept = last.take().filter(|(at, _)| now.duration_since(*at).is_ok_and(|idle| idle < KEEP));
    let known = kept.is_some();
    let agent = kept.map_or_else(|| url_policy::agent(CONNECT, TIMEOUT), |(_, agent)| agent);
    *last = Some((now, agent.clone()));
    (agent, known)
}

fn last() -> std::sync::MutexGuard<'static, Option<(SystemTime, ureq::Agent)>> {
    LAST.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Open new connections from here on. For a request that must not go out on one
/// opened before a VPN was up (ADR-016).
pub fn forget_connections() {
    last().take();
}

/// [`url_policy::walk`] on `url`'s own host.
///
/// ureq looks whether the server has closed a connection before it uses it
/// again, but the server can still close it a moment later. So a quick failure
/// on an old connection is tried once more on a new one.
///
/// `limit` is for the two together, in place of [`TIMEOUT`].
fn get(url: &str, limit: Option<Duration>) -> Result<(String, ureq::http::Response<ureq::Body>), Unreachable> {
    let allowed = url_policy::Allowed::exactly(url_policy::host_of(url)?);
    let (first, known) = agent(&mut last(), SystemTime::now());
    let started = Instant::now();
    // Running into the limit is not a quick failure.
    let quick = limit.map_or(CONNECT, |limit| limit / 2);
    match url_policy::walk_within(&first, url, &allowed, &[], limit) {
        Err(Unreachable::Transport { .. }) if known && started.elapsed() < quick => {
            forget_connections();
            let (second, _) = agent(&mut last(), SystemTime::now());
            let left = limit.map(|limit| limit.saturating_sub(started.elapsed()));
            url_policy::walk_within(&second, url, &allowed, &[], left)
        }
        answer => answer,
    }
}

/// GET `url` and return its body, or why there is no body.
///
/// A non-2xx answer comes back as [`Unreachable::Status`] carrying the body
/// rather than as a bare code, because that body is the difference between "the
/// endpoint moved" and "Roblox is having a bad day".
///
/// Every hop of a redirect has to stay on `url`'s own host: nothing calling
/// this hands it anything but a Roblox endpoint, and a redirect leaving that
/// host is exactly the thing [`url_policy::walk`] exists to refuse rather than
/// follow.
pub fn get_text(url: &str) -> Result<String, Unreachable> {
    let (final_url, mut response) = get(url, None)?;

    let status = response.status().as_u16();
    let body = response
        .body_mut()
        .with_config()
        .limit(MAX_BODY)
        .read_to_string()
        .map_err(|e| Unreachable::Transport { url: final_url.clone(), why: e.to_string() })?;

    if !(200..300).contains(&status) {
        return Err(Unreachable::Status { url: final_url, status, body });
    }
    Ok(body)
}

/// GET `url` and return its raw bytes, rather than requiring UTF-8.
///
/// [`get_text`] assumes the body decodes as text, which the CDN's compressed
/// settings documents (`.zst`) do not -- reading one through `get_text` would
/// either fail outright or silently mangle it under lossy conversion,
/// depending on the underlying reader. Split out rather than made the default
/// so every existing caller, which does want text and the clearer error
/// `get_text` gives on a genuine encoding problem, is untouched.
pub fn get_bytes(url: &str) -> Result<Vec<u8>, Unreachable> {
    let (final_url, mut response) = get(url, None)?;

    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let body = response.body_mut().with_config().limit(MAX_BODY).read_to_string().unwrap_or_default();
        return Err(Unreachable::Status { url: final_url, status, body });
    }
    read(&mut response, final_url)
}

fn read(response: &mut ureq::http::Response<ureq::Body>, final_url: String) -> Result<Vec<u8>, Unreachable> {
    // `read_to_vec` is not a thing on this ureq version's `BodyWithConfig`
    // (only `read_to_string`, text-shaped); `download.rs` already reads a
    // response this way for the same reason, via the plain `std::io::Read`
    // the config hands back.
    let mut buf = Vec::new();
    response
        .body_mut()
        .with_config()
        .limit(MAX_BODY)
        .reader()
        .read_to_end(&mut buf)
        .map_err(|e| Unreachable::Transport { url: final_url, why: e.to_string() })?;
    Ok(buf)
}

/// What a server said, whatever its status.
pub struct Answer {
    pub status: u16,
    /// How long it asks to be left alone, where it says so in seconds.
    pub retry_after: Option<Duration>,
    pub body: Vec<u8>,
}

/// GET `url` with `limit` in place of [`TIMEOUT`], for somebody who is watching
/// and for whom a 429 and a 503 are not the same failure.
pub fn get_within(url: &str, limit: Duration) -> Result<Answer, Unreachable> {
    let (final_url, mut response) = get(url, Some(limit))?;
    let seconds = response.headers().get("retry-after").and_then(|value| value.to_str().ok()?.trim().parse().ok());
    Ok(Answer {
        status: response.status().as_u16(),
        retry_after: seconds.map(Duration::from_secs),
        body: read(&mut response, final_url)?,
    })
}

/// GET `url` and parse the body as JSON.
///
/// Separate from [`get_text`] only so the "answered 200 with a shape this
/// Cordial cannot read" case gets its own name. Roblox changing a field is the
/// failure ADR-015 says must not look like "no update available", and folding it
/// into a transport error would do exactly that.
pub fn get_json(url: &str) -> Result<serde_json::Value, Unreachable> {
    let body = get_text(url)?;
    serde_json::from_str(&body).map_err(|e| Unreachable::Malformed { url: url.to_string(), why: e.to_string() })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn connections_are_kept_for_a_moment_and_not_over_a_break() {
        let (mut last, start) = (None, SystemTime::UNIX_EPOCH + KEEP * 100);
        let mut known = |now| agent(&mut last, now).1;
        assert!(!known(start));
        assert!(known(start + KEEP / 2));
        // From the last request, not the first.
        assert!(known(start + KEEP));
        assert!(!known(start + KEEP * 3));
        // A clock set back says nothing about how long it was.
        assert!(!known(start));
    }
}
