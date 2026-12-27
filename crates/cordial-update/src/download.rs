//! Streaming a file to disk, and keeping it only if it hashes to what was expected.
//!
//! The launcher's own fetch of a build goes through [`crate::provider`]. This serves
//! [`crate::deno`] and a build the user points Cordial at by URL and hash.
//!
//! Roblox hosts no Android build (Google Play and the Amazon Appstore only), so
//! [`Source::official`] refuses; see
//! [ADR-015](../../../docs/adr/ADR-015-fetching-the-roblox-build.md) for the measurements before
//! looking again. A hash supplied by a mirror is not a check; a mirror is acceptable only because
//! of [`crate::apk_signature`]
//! ([ADR-025](../../../docs/adr/ADR-025-fetching-from-a-third-party-mirror.md)).
//!
//! A split build is two files: `base.apk` has the assets and no engine,
//! `split_config.x86_64.apk` has `libroblox.so`. Hence [`Parts`], and [`crate::install`] checks
//! what arrived rather than trusting names.
//!
//! The scheme must be `https` (defence in depth behind the hash, ADR-014), the size is capped as
//! it streams rather than from `Content-Length`, and the hash is checked **before the file gets
//! the name anything else looks for**. It is staged as `.partial`, which nothing reads and any
//! refusal removes: 115 MB is too much to hash in memory first, as ADR-014 does for plugins.

use crate::http as _http;
use crate::sha256::{Hasher, Sha256Hash};
use crate::Unreachable;
use std::fmt;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Where a build comes from, and what it must hash to. The hash is not optional: a URL is not a
/// claim about content (ADR-015).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub url: String,
    pub hash: Sha256Hash,
}

/// What the user sets to point Cordial at a build. Two variables rather than
/// one string to split, so a malformed value fails at the one that is wrong.
pub const URL_ENV: &str = "CORDIAL_ROBLOX_APK_URL";
pub const HASH_ENV: &str = "CORDIAL_ROBLOX_APK_SHA256";

/// The other half of a split build, the one with the engine in it.
///
/// Optional, because a universal APK carries everything. [`crate::install`] asks which archive
/// holds the engine rather than deciding from the names.
pub const SPLIT_URL_ENV: &str = "CORDIAL_ROBLOX_SPLIT_APK_URL";
pub const SPLIT_HASH_ENV: &str = "CORDIAL_ROBLOX_SPLIT_APK_SHA256";

/// Roblox's deployment CDN, and the Android prefix it does not have.
///
/// Nothing here downloads from either: `update_probe` asks both, so that "Roblox publishes no
/// Android build" is re-measured. The desktop URL is the control that tells a 403 on the Android
/// prefix from a CDN or network fault.
pub const DEPLOY_HISTORY: &str = "https://setup.rbxcdn.com/DeployHistory.txt";
pub const ANDROID_DEPLOY_HISTORY: &str = "https://setup.rbxcdn.com/android/DeployHistory.txt";

impl Source {
    /// A source, if the URL is one this will act on.
    pub fn new(url: impl Into<String>, hash: Sha256Hash) -> Result<Self, Refusal> {
        let url = url.into();
        if !url.starts_with("https://") {
            return Err(Refusal::NotHttps(url));
        }
        Ok(Source { url, hash })
    }

    /// Roblox's own distribution of the Android build. There is none.
    ///
    /// The message is for a player: that the file exists and how Cordial gets it, with no
    /// engineering reasons. It must not read as Cordial being broken (ADR-015).
    pub fn official() -> Result<Self, Refusal> {
        Err(Refusal::NoSource(
            "Roblox publishes no download of its own, so Cordial fetches the build from \
             APKPure and installs it only if Roblox's signing certificate signed it."
                .to_string(),
        ))
    }

    /// What the environment says, or [`Source::official`] if it says nothing.
    pub fn configured() -> Result<Self, Refusal> {
        Source::from_env(URL_ENV, HASH_ENV).unwrap_or_else(Source::official)
    }

    /// One URL-and-hash pair out of the environment, or `None` if neither half is set.
    ///
    /// Unset and refused differ: an unset split pair is the ordinary case, half a pair is a
    /// mistake to report. These messages name the variable, since the reader set one.
    pub fn from_env(url_env: &str, hash_env: &str) -> Option<Result<Self, Refusal>> {
        let url = std::env::var(url_env).ok().filter(|s| !s.trim().is_empty());
        let hash = std::env::var(hash_env).ok().filter(|s| !s.trim().is_empty());
        match (url, hash) {
            (None, None) => None,
            (Some(_), None) => Some(Err(Refusal::NoSource(format!(
                "{url_env} is set and {hash_env} is not. Cordial will not download a build it \
                 cannot check."
            )))),
            (None, Some(_)) => Some(Err(Refusal::NoSource(format!(
                "{hash_env} is set and {url_env} is not, so there is nothing to fetch."
            )))),
            (Some(url), Some(hash)) => Some(
                Sha256Hash::parse(hash.trim())
                    .map_err(|why| Refusal::NoSource(format!("{hash_env}: {why}")))
                    .and_then(|hash| Source::new(url.trim(), hash)),
            ),
        }
    }

    /// Bypasses the scheme check so the streaming path can be exercised over a
    /// loopback socket. Compiled only into test builds, so there is nothing in
    /// a release binary that can be talked into plain HTTP.
    #[cfg(test)]
    pub(crate) fn for_test(url: impl Into<String>, hash: Sha256Hash) -> Self {
        Source { url: url.into(), hash }
    }
}

/// Every archive one build is made of. The runtime reads assets from one and `dlopen`s the engine
/// in the other, so no constructor takes a single URL and calls the result a build.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parts {
    pub base: Source,
    /// Absent on a universal APK. [`crate::install`] refuses if the engine turns
    /// out to be in neither.
    pub split: Option<Source>,
}

impl Parts {
    /// Each part with the name it is stored under, in fetch order. The name is not taken from the
    /// URL, because the launcher and the split search look for `base.apk` and
    /// `split_config.x86_64.apk`.
    pub fn named(&self) -> Vec<(&'static str, &Source)> {
        let mut parts: Vec<(&'static str, &Source)> = vec![(crate::install::BASE_APK, &self.base)];
        if let Some(split) = &self.split {
            parts.push((crate::install::SPLIT_APK, split));
        }
        parts
    }

    /// What Roblox publishes: nothing. See [`Source::official`].
    pub fn official() -> Result<Self, Refusal> {
        Source::official().map(|base| Parts { base, split: None })
    }

    /// What the environment says, or [`Parts::official`] if it says nothing. An unset split pair
    /// is not an error; a half-set one says which variable is missing.
    pub fn configured() -> Result<Self, Refusal> {
        let Some(base) = Source::from_env(URL_ENV, HASH_ENV) else {
            return Parts::official();
        };
        let base = base?;
        let split = Source::from_env(SPLIT_URL_ENV, SPLIT_HASH_ENV).transpose()?;
        Ok(Parts { base, split })
    }
}

/// How much a download may be.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_bytes: u64,
}

impl Default for Limits {
    /// The APK holding the engine is about 115 MB; half a gigabyte is far above anything seen and
    /// below what fills a disk.
    fn default() -> Self {
        Limits { max_bytes: 512 * 1024 * 1024 }
    }
}

/// Why nothing was downloaded, or why what was downloaded was not kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// There is no URL to fetch from. Carries the whole explanation, because
    /// this is the one a user actually meets.
    NoSource(String),
    NotHttps(String),
    Unreachable(Unreachable),
    TooLarge {
        url: String,
        limit: u64,
    },
    HashMismatch {
        url: String,
        expected: String,
        actual: String,
    },
    Io {
        path: String,
        why: String,
    },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::NoSource(why) => f.write_str(why),
            Refusal::NotHttps(url) => {
                write!(f, "Cordial only downloads over https, and {url} is not.")
            }
            Refusal::Unreachable(u) => write!(f, "{u}"),
            Refusal::TooLarge { url, limit } => {
                write!(f, "The download from {url} was over {limit} bytes, so Cordial stopped it.")
            }
            // Both digests stay. This is the message that says somebody was
            // served something other than what was published, and the two
            // numbers are what anybody investigating that would ask for first.
            Refusal::HashMismatch { url, expected, actual } => write!(
                f,
                "The download from {url} did not match its checksum ({actual}, expected \
                 {expected}), so nothing was kept."
            ),
            Refusal::Io { path, why } => write!(f, "{path}: {why}"),
        }
    }
}

impl std::error::Error for Refusal {}

impl From<Unreachable> for Refusal {
    fn from(u: Unreachable) -> Self {
        Refusal::Unreachable(u)
    }
}

/// How far along a download is: bytes so far, and the total if the server said.
pub type Progress<'a> = &'a mut dyn FnMut(u64, Option<u64>);

pub fn fetch(source: &Source, into: &Path, progress: Progress<'_>) -> Result<PathBuf, Refusal> {
    fetch_with(source, into, Limits::default(), progress)
}

/// Stream `source` into `into/name`, ignoring whatever the URL called it, for a caller such as
/// [`crate::install`] that needs `base.apk` and `split_config.x86_64.apk`.
pub fn fetch_named(source: &Source, into: &Path, name: &str, progress: Progress<'_>) -> Result<PathBuf, Refusal> {
    fetch_named_with(source, into, name, Limits::default(), progress)
}

pub fn fetch_named_with(
    source: &Source,
    into: &Path,
    name: &str,
    limits: Limits,
    progress: Progress<'_>,
) -> Result<PathBuf, Refusal> {
    std::fs::create_dir_all(into).map_err(|e| Refusal::Io { path: into.display().to_string(), why: e.to_string() })?;
    let partial = into.join(format!("{name}.partial"));
    let final_path = into.join(name);
    match stream_to(source, &partial, limits, progress) {
        Ok(()) => {
            std::fs::rename(&partial, &final_path).map_err(|e| {
                let _ = std::fs::remove_file(&partial);
                Refusal::Io { path: final_path.display().to_string(), why: e.to_string() }
            })?;
            Ok(final_path)
        }
        Err(e) => {
            // A refused download leaves nothing. "We deleted it again" is a
            // much weaker statement than "it was never given the name anything
            // looks for", and the partial is what makes the second one true.
            let _ = std::fs::remove_file(&partial);
            Err(e)
        }
    }
}

/// Stream `source` into `into`, returning the path it landed at.
///
/// Named after the URL's last path segment, or `base.apk`, never after anything the server said:
/// a `Content-Disposition` naming `../../.bashrc` must not choose the path.
pub fn fetch_with(source: &Source, into: &Path, limits: Limits, progress: Progress<'_>) -> Result<PathBuf, Refusal> {
    fetch_named_with(source, into, &file_name_for(&source.url), limits, progress)
}

fn stream_to(source: &Source, partial: &Path, limits: Limits, progress: Progress<'_>) -> Result<(), Refusal> {
    let mut response = agent(&source.url)
        .get(&source.url)
        .call()
        .map_err(|e| Unreachable::Transport { url: source.url.clone(), why: e.to_string() })?;

    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let body = response.body_mut().with_config().limit(4096).read_to_string().unwrap_or_default();
        return Err(Unreachable::Status { url: source.url.clone(), status, body }.into());
    }
    let declared = response.body().content_length();

    let mut body = response.body_mut().with_config().limit(limits.max_bytes + 1).reader();
    let mut file = std::fs::File::create(partial)
        .map_err(|e| Refusal::Io { path: partial.display().to_string(), why: e.to_string() })?;

    let mut hasher = Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = 0u64;
    loop {
        let n =
            body.read(&mut buf).map_err(|e| Unreachable::Transport { url: source.url.clone(), why: e.to_string() })?;
        if n == 0 {
            break;
        }
        total += n as u64;
        // Checked as it arrives rather than against Content-Length, which is a
        // number the server chose and is not a promise about what follows it.
        if total > limits.max_bytes {
            return Err(Refusal::TooLarge { url: source.url.clone(), limit: limits.max_bytes });
        }
        hasher.update(&buf[..n]);
        file.write_all(&buf[..n])
            .map_err(|e| Refusal::Io { path: partial.display().to_string(), why: e.to_string() })?;
        progress(total, declared);
    }
    file.flush().map_err(|e| Refusal::Io { path: partial.display().to_string(), why: e.to_string() })?;
    drop(file);

    let actual = hasher.finish();
    if actual != source.hash {
        return Err(Refusal::HashMismatch {
            url: source.url.clone(),
            expected: source.hash.to_string(),
            actual: actual.to_string(),
        });
    }
    Ok(())
}

/// As long as a Roblox download gets.
const TRANSFER: std::time::Duration = std::time::Duration::from_secs(900);

/// A download runs for minutes, so it gets its own agent rather than
/// [`crate::http`]'s, whose global timeout is sized for a metadata request and
/// would abandon this one part way through a perfectly healthy transfer. It still ends, or a
/// server that stops sending would hold the caller for ever.
///
/// Redirects are followed, because GitHub serves its releases through one, but not from HTTPS down
/// to HTTP. Only a test's URL is not HTTPS to begin with (see [`Source::new`]).
fn agent(url: &str) -> ureq::Agent {
    let config = ureq::config::Config::builder()
        .http_status_as_error(false)
        .https_only(url.starts_with("https://"))
        .user_agent(_http::USER_AGENT)
        .timeout_connect(Some(std::time::Duration::from_secs(30)))
        .timeout_global(Some(TRANSFER))
        .build();
    ureq::Agent::new_with_config(config)
}

/// The last path segment of a URL, if it is a plausible file name.
fn file_name_for(url: &str) -> String {
    let without_query = url.split(['?', '#']).next().unwrap_or(url);
    let last = without_query.rsplit('/').next().unwrap_or("");
    let plausible = !last.is_empty()
        && last != "."
        && last != ".."
        && !last.contains('/')
        && !last.contains('\\')
        && last.len() <= 128;
    if plausible {
        last.to_string()
    } else {
        "base.apk".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch;
    use std::io::BufRead;
    use std::net::TcpListener;

    /// A one-shot HTTP/1.1 server on loopback. A real socket, because the cap has to fire on bytes
    /// as they arrive and a fake handing over a `Vec` would not exercise that.
    fn serve(status: &str, body: Vec<u8>) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let status = status.to_string();
        std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(&stream);
            let mut line = String::new();
            while reader.read_line(&mut line).unwrap_or(0) > 0 {
                if line == "\r\n" || line == "\n" {
                    break;
                }
                line.clear();
            }
            let mut out = std::io::BufWriter::new(&stream);
            let _ = write!(
                out,
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\n\r\n",
                body.len()
            );
            let _ = out.write_all(&body);
            let _ = out.flush();
        });
        format!("http://127.0.0.1:{port}/base.apk")
    }

    #[test]
    fn a_download_ends_and_a_redirect_cannot_leave_https() {
        let agent = agent("https://example.invalid/deno.zip");
        assert!(agent.config().https_only());
        assert_eq!(agent.config().timeouts().global, Some(TRANSFER));
    }

    fn no_progress() -> impl FnMut(u64, Option<u64>) {
        |_, _| {}
    }

    /// The environment is process-wide, so every test that sets a variable takes this. One mutex at
    /// module scope: a `static` inside each test would exclude nobody.
    static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Every variable this module reads, cleared.
    fn clear_env() {
        for var in [URL_ENV, HASH_ENV, SPLIT_URL_ENV, SPLIT_HASH_ENV] {
            std::env::remove_var(var);
        }
    }

    #[test]
    fn an_honest_download_lands_and_verifies() {
        // The control for every refusal below.
        let body = b"PK\x03\x04 pretend this is an APK".to_vec();
        let url = serve("200 OK", body.clone());
        let source = Source::for_test(&url, Sha256Hash::of(&body));
        let dir = scratch("good");
        let mut seen = Vec::new();
        let path = fetch_with(&source, &dir, Limits::default(), &mut |n, total| seen.push((n, total))).unwrap();
        assert_eq!(path, dir.join("base.apk"));
        assert_eq!(std::fs::read(&path).unwrap(), body);
        assert!(!seen.is_empty(), "progress has to be reported, or the UI has nothing to show");
        assert_eq!(seen.last().unwrap().0, body.len() as u64);
        assert!(!dir.join("base.apk.partial").exists());
    }

    #[test]
    fn a_download_that_does_not_match_its_hash_is_not_kept() {
        // The assertion names HashMismatch and stays that specific: a weaker
        // one would pass with the check deleted, since a mismatching file is
        // still a perfectly readable file.
        let url = serve("200 OK", b"not what was published".to_vec());
        let source = Source::for_test(&url, Sha256Hash::of(b"what was published"));
        let dir = scratch("mismatch");
        let e = fetch_with(&source, &dir, Limits::default(), &mut no_progress()).unwrap_err();
        assert!(matches!(e, Refusal::HashMismatch { .. }), "{e}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0, "not even the partial should survive");
    }

    #[test]
    fn a_download_larger_than_the_cap_is_abandoned() {
        // Against the bytes as they arrive, not against Content-Length: a
        // server that understates its length is exactly the case a header check
        // would miss.
        let url = serve("200 OK", vec![0u8; 64 * 1024]);
        let source = Source::for_test(&url, Sha256Hash::of(&[0u8; 64 * 1024]));
        let dir = scratch("toolarge");
        let e = fetch_with(&source, &dir, Limits { max_bytes: 4096 }, &mut no_progress()).unwrap_err();
        assert!(matches!(e, Refusal::TooLarge { .. }), "{e}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }

    #[test]
    fn a_server_error_names_the_url_and_keeps_nothing() {
        let url = serve("503 Service Unavailable", b"try later".to_vec());
        let source = Source::for_test(&url, Sha256Hash::of(b"try later"));
        let dir = scratch("status");
        let e = fetch_with(&source, &dir, Limits::default(), &mut no_progress()).unwrap_err();
        let shown = e.to_string();
        assert!(shown.contains("127.0.0.1"), "{shown}");
        assert!(shown.contains("503"), "{shown}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
    }

    #[test]
    fn nothing_but_https_is_downloaded_from() {
        let h = Sha256Hash::of(b"");
        assert!(matches!(Source::new("http://example.invalid/base.apk", h), Err(Refusal::NotHttps(_))));
        assert!(matches!(Source::new("file:///etc/passwd", h), Err(Refusal::NotHttps(_))));
        assert!(Source::new("https://example.invalid/base.apk", h).is_ok());
    }

    #[test]
    fn there_is_no_built_in_url_and_the_refusal_says_where_the_build_lives() {
        // Permanent until Roblox publishes a deployment path. If somebody fills in an official URL,
        // rewrite this to assert it; do not delete it.
        let e = Source::official().unwrap_err();
        let shown = e.to_string();
        // The refusal points at what does work, not at a store Cordial cannot use.
        assert!(!shown.contains("Google Play"), "{shown}");
        assert!(shown.contains("APKPure"), "{shown}");
        assert!(shown.contains("signing certificate"), "{shown}");
    }

    #[test]
    fn the_refusal_a_user_meets_explains_nothing_about_the_engineering() {
        // Asserted so that a later edit adding "for the reasons in ADR-015" fails: a player who
        // pressed a button gets no engineering.
        let shown = Source::official().unwrap_err().to_string();
        for engineering in ["ADR", "mirror", "CDN", "download.rs", URL_ENV, HASH_ENV] {
            assert!(!shown.contains(engineering), "{engineering:?} is in {shown:?}");
        }
        assert!(shown.len() < 220, "{} characters is a paragraph: {shown}", shown.len());
    }

    #[test]
    fn a_split_url_without_its_hash_is_refused_and_names_the_variable() {
        // The half-configured case for the second pair. Unlike the message
        // above, this one names the variable: whoever reads it set one of them.
        let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        std::env::set_var(URL_ENV, "https://example.invalid/base.apk");
        std::env::set_var(HASH_ENV, Sha256Hash::of(b"").to_string());
        std::env::set_var(SPLIT_URL_ENV, "https://example.invalid/split.apk");
        std::env::remove_var(SPLIT_HASH_ENV);
        let e = Parts::configured().unwrap_err();
        for var in [URL_ENV, HASH_ENV, SPLIT_URL_ENV] {
            std::env::remove_var(var);
        }
        assert!(e.to_string().contains(SPLIT_HASH_ENV), "{e}");
    }

    #[test]
    fn an_unset_split_pair_is_a_universal_build_rather_than_an_error() {
        // The ordinary case for somebody who has one archive with everything in
        // it. `None` and a refusal have to stay different answers.
        let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        std::env::set_var(URL_ENV, "https://example.invalid/base.apk");
        std::env::set_var(HASH_ENV, Sha256Hash::of(b"").to_string());
        std::env::remove_var(SPLIT_URL_ENV);
        std::env::remove_var(SPLIT_HASH_ENV);
        let parts = Parts::configured().unwrap();
        for var in [URL_ENV, HASH_ENV] {
            std::env::remove_var(var);
        }
        assert_eq!(parts.split, None);
        assert_eq!(parts.named().len(), 1);
    }

    #[test]
    fn both_halves_are_fetched_under_the_names_cordial_stores_them_as() {
        // The two-APK trap, at the level this module can state it: whatever the
        // distribution URLs are called, the pair is base and split in that
        // order. `install` is where the engine's actual location is checked.
        let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        let hash = Sha256Hash::of(b"").to_string();
        std::env::set_var(URL_ENV, "https://example.invalid/download?id=1");
        std::env::set_var(HASH_ENV, &hash);
        std::env::set_var(SPLIT_URL_ENV, "https://example.invalid/download?id=2");
        std::env::set_var(SPLIT_HASH_ENV, &hash);
        let parts = Parts::configured().unwrap();
        for var in [URL_ENV, HASH_ENV, SPLIT_URL_ENV, SPLIT_HASH_ENV] {
            std::env::remove_var(var);
        }
        let named: Vec<&str> = parts.named().iter().map(|(name, _)| *name).collect();
        assert_eq!(named, vec![crate::install::BASE_APK, crate::install::SPLIT_APK]);
    }

    #[test]
    fn the_probe_constants_point_at_roblox_and_carry_their_control() {
        // Only the probe uses these, so nothing else would notice one edited to another host. The
        // desktop path is what makes a 403 on the Android one readable.
        assert!(DEPLOY_HISTORY.starts_with("https://setup.rbxcdn.com/"), "{DEPLOY_HISTORY}");
        assert!(ANDROID_DEPLOY_HISTORY.starts_with("https://setup.rbxcdn.com/"), "{ANDROID_DEPLOY_HISTORY}");
        assert_ne!(DEPLOY_HISTORY, ANDROID_DEPLOY_HISTORY);
    }

    #[test]
    fn a_configured_url_without_a_hash_is_refused() {
        // Half-configuring this must not silently fetch. The variables are
        // process-wide, so this test sets and clears them under the same guard
        // the rest of the workspace uses for env.
        let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
        clear_env();
        std::env::set_var(URL_ENV, "https://example.invalid/base.apk");
        std::env::remove_var(HASH_ENV);
        let e = Source::configured().unwrap_err();
        std::env::remove_var(URL_ENV);
        assert!(matches!(e, Refusal::NoSource(_)), "{e}");
        assert!(e.to_string().contains(HASH_ENV), "{e}");
    }

    #[test]
    fn the_file_name_comes_from_the_url_and_never_from_the_server() {
        assert_eq!(file_name_for("https://x.invalid/a/b/base.apk"), "base.apk");
        assert_eq!(file_name_for("https://x.invalid/base.apk?token=1"), "base.apk");
        assert_eq!(file_name_for("https://x.invalid/"), "base.apk");
        assert_eq!(file_name_for("https://x.invalid/.."), "base.apk");
    }
}
