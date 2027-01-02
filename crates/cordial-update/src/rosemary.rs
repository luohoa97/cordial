//! Fetching Rosemary itself, for the Cordial (rosemary) runtime (ADR-068).
//!
//! Releases of `luohoa97/rosemary` (GPL-3.0-only) carry an AppImage per architecture, a
//! `SHA256SUMS` and a build-provenance bundle. The newest stable one is checked, then kept
//! under `<data>/cordial/rosemary/<version>/` behind a `current` pointer, with one previous
//! version for rolling back.
//!
//! **"Verified" means integrity, not authenticity.** The AppImage must match its `SHA256SUMS`
//! line, the provenance bundle's in-toto subject must name the file and its digest, and it must be
//! an ELF for the requested architecture. Both checksum and bundle come from the same release, so
//! whoever can edit the release can replace them with the asset. The Sigstore signature chain is
//! **not** verified, so nothing proves GitHub Actions built the file: the user is trusting the
//! release host's TLS and the repository owner's account. INFERRED addable with a Sigstore client
//! (ADR-068).
//!
//! Network access goes through [`Net`] so tests can use fixtures: the real client is https-only
//! and cannot reach a loopback server.

use crate::provider::{Cancel, Progress};
use crate::sha256::{Hasher, Sha256Hash};
use crate::url_policy::{self, Allowed};
use crate::Unreachable;
use serde::Deserialize;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

/// The fork Cordial fetches from. Pinned in code; [`REPO_ENV`] overrides it.
pub const DEFAULT_REPO: &str = "luohoa97/rosemary";
/// `owner/name`, for pointing Cordial at a fork or a test repository.
pub const REPO_ENV: &str = "CORDIAL_ROSEMARY_REPO";
/// Set to `0` to stop Cordial looking for a newer Rosemary release.
pub const UPDATE_ENV: &str = "CORDIAL_ROSEMARY_UPDATE";
/// The file kept under each version directory.
pub const APPIMAGE: &str = "Rosemary.AppImage";
const CURRENT: &str = "current";
const PREVIOUS: &str = "previous";
const MARKER: &str = "verified.json";

/// Far above any AppImage the CI makes and far below a full disk.
const MAX_APPIMAGE: u64 = 2 * 1024 * 1024 * 1024;
pub(crate) const MAX_SMALL: u64 = 2 * 1024 * 1024;
/// Hosts the release API and its assets may be served from. A redirect to any
/// other host is refused by [`url_policy::walk`].
const HOSTS: [&str; 3] = ["api.github.com", "github.com", "githubusercontent.com"];

/// Where managed Rosemary builds live: data, not cache, because a cleaner that
/// empties a cache would otherwise delete the only copy of a version the user
/// may be unable to fetch again.
pub fn root() -> PathBuf {
    crate::store::data_root().join("rosemary")
}

/// The repository to fetch from: [`REPO_ENV`] if set and well-formed.
pub fn repo() -> Result<String, String> {
    match std::env::var(REPO_ENV).ok().filter(|v| !v.is_empty()) {
        Some(v) if valid_repo(&v) => Ok(v),
        Some(v) => Err(format!("{REPO_ENV}={v:?} is not an owner/name pair")),
        None => Ok(DEFAULT_REPO.to_string()),
    }
}

fn valid_repo(s: &str) -> bool {
    let part = |p: &str| {
        !p.is_empty()
            && p != "."
            && p != ".."
            && p.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    s.split_once('/').is_some_and(|(o, n)| part(o) && part(n))
}

/// The architectures the CI builds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    X86_64,
    Aarch64,
}

/// The architectures the fork's releases carry an AppImage for. Adding aarch64 here, once a
/// release ships one, is the whole change that enables Cordial (rosemary) on ARM.
pub const PUBLISHED: &[Arch] = &[Arch::X86_64];

impl Arch {
    /// Whether releases carry a build for this architecture.
    pub fn published(self) -> bool {
        PUBLISHED.contains(&self)
    }

    pub fn host() -> Option<Arch> {
        match std::env::consts::ARCH {
            "x86_64" => Some(Arch::X86_64),
            "aarch64" => Some(Arch::Aarch64),
            _ => None,
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Arch::X86_64 => "x86_64",
            Arch::Aarch64 => "aarch64",
        }
    }
    fn elf_machine(self) -> u16 {
        match self {
            Arch::X86_64 => 0x3e,
            Arch::Aarch64 => 0xb7,
        }
    }
}

#[derive(Debug)]
pub enum RosemaryError {
    /// The repository has no stable release yet.
    NoRelease {
        repo: String,
    },
    /// Releases exist and none carries an AppImage for this architecture.
    NoAsset {
        arch: &'static str,
        tag: String,
    },
    Net(Unreachable),
    /// A file arrived and does not say what it must.
    Malformed {
        what: String,
        why: String,
    },
    /// A file arrived and was refused; nothing was installed.
    Refused {
        what: String,
        why: String,
    },
    /// The offered release is older than the one installed.
    Downgrade {
        installed: String,
        offered: String,
    },
    UnsupportedHost,
    Io(std::io::Error),
}

impl std::fmt::Display for RosemaryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RosemaryError::NoRelease { repo } => {
                write!(f, "no Rosemary release published yet (https://github.com/{repo}/releases has no stable release)")
            }
            RosemaryError::NoAsset { arch, tag } => {
                write!(f, "the Rosemary release {tag} has no AppImage for {arch}")
            }
            RosemaryError::Net(e) => write!(f, "{e}"),
            RosemaryError::Malformed { what, why } => write!(f, "{what} could not be read: {why}"),
            RosemaryError::Refused { what, why } => {
                write!(f, "Rosemary was refused rather than installed: {why} ({what}). Nothing was installed.")
            }
            RosemaryError::Downgrade { installed, offered } => write!(
                f,
                "the newest release is {offered}, older than the installed {installed}; not downgrading without being told to"
            ),
            RosemaryError::UnsupportedHost => write!(f, "Rosemary is built for x86_64 and aarch64 only"),
            RosemaryError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for RosemaryError {}

impl From<std::io::Error> for RosemaryError {
    fn from(e: std::io::Error) -> Self {
        RosemaryError::Io(e)
    }
}

impl From<Unreachable> for RosemaryError {
    fn from(e: Unreachable) -> Self {
        RosemaryError::Net(e)
    }
}

/// The two network operations this module needs.
pub trait Net {
    fn get_text(&self, url: &str, max: u64) -> Result<String, Unreachable>;
    /// Stream `url` into the file `into`, calling `progress(done, total)`.
    fn download(
        &self,
        url: &str,
        into: &Path,
        max: u64,
        cancel: &Cancel,
        progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<(), Unreachable>;
}

/// The real client: https only, redirects re-checked against [`HOSTS`].
/// `quick` bounds the small text fetches to a few seconds, for the update
/// check that must never make Play wait on a dead network.
pub struct Http {
    pub quick: bool,
}

fn agent() -> ureq::Agent {
    url_policy::agent(Duration::from_secs(15), Duration::from_secs(30 * 60))
}

fn allowed() -> Allowed {
    Allowed::any_of(HOSTS.iter().map(|h| h.to_string()))
}

const ACCEPT: [(&str, &str); 2] = [("Accept", "application/vnd.github+json"), ("X-GitHub-Api-Version", "2022-11-28")];

impl Net for Http {
    fn get_text(&self, url: &str, max: u64) -> Result<String, Unreachable> {
        let agent =
            if self.quick { url_policy::agent(Duration::from_secs(4), Duration::from_secs(10)) } else { agent() };
        let (final_url, mut response) = url_policy::walk(&agent, url, &allowed(), &ACCEPT)?;
        let status = response.status().as_u16();
        let body = response
            .body_mut()
            .with_config()
            .limit(max)
            .read_to_string()
            .map_err(|e| Unreachable::Transport { url: final_url.clone(), why: e.to_string() })?;
        if !(200..300).contains(&status) {
            return Err(Unreachable::Status { url: final_url, status, body });
        }
        Ok(body)
    }

    fn download(
        &self,
        url: &str,
        into: &Path,
        max: u64,
        cancel: &Cancel,
        progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<(), Unreachable> {
        let (final_url, mut response) = url_policy::walk(&agent(), url, &allowed(), &[])?;
        let status = response.status().as_u16();
        if !(200..300).contains(&status) {
            let body = response.body_mut().with_config().limit(4096).read_to_string().unwrap_or_default();
            return Err(Unreachable::Status { url: final_url, status, body });
        }
        let declared = response.body().content_length();
        let io = |e: std::io::Error| Unreachable::Transport { url: final_url.clone(), why: e.to_string() };
        let chunks = read_apart(response.into_body().into_with_config().limit(max + 1).reader());
        let mut file = std::fs::File::create(into).map_err(io)?;
        let mut total = 0u64;
        loop {
            let chunk = next_chunk(&chunks, STALLED, cancel)?.map_err(io)?;
            if chunk.is_empty() {
                break;
            }
            total += chunk.len() as u64;
            if total > max {
                return Err(Unreachable::Refused { what: final_url.clone(), why: format!("more than {max} bytes") });
            }
            file.write_all(&chunk).map_err(io)?;
            progress(total, declared);
        }
        file.flush().map_err(io)
    }
}

/// How long a download may bring nothing. A connection that died without saying so, as one does
/// when the Wi-Fi goes, otherwise waits for the agent's half hour.
const STALLED: Duration = Duration::from_secs(60);

/// `body` in pieces, the last one empty, read on a thread of its own: a read cannot be given up, so
/// it is the wait for it that is. The thread ends with its read.
fn read_apart(mut body: impl Read + Send + 'static) -> Receiver<std::io::Result<Vec<u8>>> {
    let (send, chunks) = std::sync::mpsc::sync_channel(4);
    std::thread::spawn(move || loop {
        let mut chunk = vec![0u8; 256 * 1024];
        let read = body.read(&mut chunk).map(|n| {
            chunk.truncate(n);
            chunk
        });
        let more = read.as_ref().is_ok_and(|chunk| !chunk.is_empty());
        if send.send(read).is_err() || !more {
            return;
        }
    });
    chunks
}

fn next_chunk(
    chunks: &Receiver<std::io::Result<Vec<u8>>>,
    stalled: Duration,
    cancel: &Cancel,
) -> Result<std::io::Result<Vec<u8>>, Unreachable> {
    let asked = Instant::now();
    loop {
        cancel.check()?;
        match chunks.recv_timeout(Duration::from_millis(100)) {
            Ok(chunk) => return Ok(chunk),
            Err(RecvTimeoutError::Timeout) if asked.elapsed() < stalled => {}
            Err(_) => {
                return Ok(Err(std::io::Error::new(std::io::ErrorKind::TimedOut, "the download stopped arriving")))
            }
        }
    }
}

// ---- versions ----------------------------------------------------------------

/// `X.Y.Z` or `X.Y.Z-pre`. Anything else never reaches a path or a URL.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Version {
    nums: [u64; 3],
    pre: Option<String>,
}

impl Version {
    pub(crate) fn parse(s: &str) -> Option<Version> {
        if s.is_empty() || s.len() > 32 {
            return None;
        }
        let (core, pre) = match s.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (s, None),
        };
        if pre.is_some_and(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.')) {
            return None;
        }
        let mut it = core.split('.');
        let mut nums = [0u64; 3];
        for n in nums.iter_mut() {
            let part = it.next()?;
            if part.is_empty() || part.len() > 9 || !part.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            *n = part.parse().ok()?;
        }
        if it.next().is_some() {
            return None;
        }
        Some(Version { nums, pre: pre.map(String::from) })
    }
}

/// The words and numbers of a pre-release, so that `rc10` comes after `rc2`. A longer number is a
/// larger one.
fn pre_parts(pre: &str) -> impl Iterator<Item = (bool, usize, &[u8])> {
    pre.as_bytes().chunk_by(|a, b| a.is_ascii_digit() == b.is_ascii_digit()).map(|part| {
        let word = !part[0].is_ascii_digit();
        (word, if word { 0 } else { part.len() }, part)
    })
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.nums.cmp(&other.nums).then_with(|| match (&self.pre, &other.pre) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (Some(a), Some(b)) => pre_parts(a).cmp(pre_parts(b)),
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

// ---- what is installed ---------------------------------------------------------

fn read_pointer(root: &Path, name: &str) -> Option<String> {
    let text = std::fs::read_to_string(root.join(name)).ok()?;
    let v = text.trim();
    Version::parse(v).map(|_| v.to_string())
}

/// The version `current` points at, if it names a kept build.
pub fn current_version(root: &Path) -> Option<String> {
    let v = read_pointer(root, CURRENT)?;
    root.join(&v).join(APPIMAGE).is_file().then_some(v)
}

pub fn previous_version(root: &Path) -> Option<String> {
    let v = read_pointer(root, PREVIOUS)?;
    root.join(&v).join(APPIMAGE).is_file().then_some(v)
}

/// The managed AppImage `current` points at.
pub fn current_appimage(root: &Path) -> Option<PathBuf> {
    current_version(root).map(|v| root.join(v).join(APPIMAGE))
}

fn write_pointer(root: &Path, name: &str, version: &str) -> std::io::Result<()> {
    let tmp = root.join(format!(".{name}.{}", std::process::id()));
    std::fs::write(&tmp, format!("{version}\n"))?;
    std::fs::rename(&tmp, root.join(name))
}

/// Where a Rosemary is, in the order `cordial-rosemary` looks: `CORDIAL_ROSEMARY`, the managed
/// copy, `rosemary` on `PATH`. The runtime has its own copy of the rule
/// (`cordial_rosemary::find_rosemary`) and a test there keeps the layouts equal.
pub fn present(explicit: Option<&Path>, path: Option<&std::ffi::OsString>) -> Option<PathBuf> {
    if let Some(p) = explicit.filter(|p| !p.as_os_str().is_empty()) {
        return p.is_file().then(|| p.to_path_buf());
    }
    current_appimage(&root()).or_else(|| std::env::split_paths(path?).map(|d| d.join("rosemary")).find(|c| c.is_file()))
}

/// [`present`] with the live environment.
pub fn present_now() -> Option<PathBuf> {
    present(std::env::var_os("CORDIAL_ROSEMARY").map(PathBuf::from).as_deref(), std::env::var_os("PATH").as_ref())
}

/// Whether Cordial would download Rosemary when asked: releases carry a build
/// for this host and the user has not pinned `CORDIAL_ROSEMARY` to something.
pub fn fetchable() -> bool {
    Arch::host().is_some_and(Arch::published) && std::env::var_os("CORDIAL_ROSEMARY").is_none_or(|v| v.is_empty())
}

/// Why Rosemary cannot be downloaded for this host, when the reason is that no
/// release carries a build for its architecture. `None` on a host that has one
/// and on one Cordial does not know the architecture of.
pub fn unpublished_host() -> Option<Arch> {
    Arch::host().filter(|a| !a.published())
}

// ---- the release ---------------------------------------------------------------

#[derive(Deserialize)]
struct RawRelease {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<RawAsset>,
}

#[derive(Deserialize)]
struct RawAsset {
    name: String,
    #[serde(default)]
    size: Option<u64>,
}

/// The release chosen, with only the names this module will ever put in a URL
/// or a path: all of them built here from a validated version, never copied
/// out of the answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    pub tag: String,
    pub version: String,
    pub appimage: String,
    pub size: Option<u64>,
    pub bundle: String,
}

fn asset_names(version: &str, arch: Arch) -> (String, String) {
    let base = format!("Rosemary-{version}-{}", arch.name());
    (format!("{base}.AppImage"), format!("{base}.intoto.jsonl"))
}

/// The newest stable release that carries an AppImage for `arch`.
pub fn select(json: &str, arch: Arch, repo: &str) -> Result<Release, RosemaryError> {
    let raw: Vec<RawRelease> = serde_json::from_str(json)
        .map_err(|e| RosemaryError::Malformed { what: "the releases list".into(), why: e.to_string() })?;
    let stable: Vec<(Version, &RawRelease)> = raw
        .iter()
        .filter(|r| !r.draft && !r.prerelease)
        .filter_map(|r| Some((Version::parse(r.tag_name.strip_prefix('v')?)?, r)))
        .collect();
    if stable.is_empty() {
        return Err(RosemaryError::NoRelease { repo: repo.to_string() });
    }
    let mut best: Option<(Version, Release)> = None;
    for (ver, r) in &stable {
        let version = r.tag_name.trim_start_matches('v').to_string();
        let (appimage, bundle) = asset_names(&version, arch);
        // Exact name equality is the whole defence against a crafted asset list, such as
        // an entry called `../x` or `Rosemary-1.0.0-x86_64.AppImage/..`.
        let Some(asset) = r.assets.iter().find(|a| a.name == appimage) else { continue };
        if best.as_ref().is_none_or(|(b, _)| ver > b) {
            best =
                Some((ver.clone(), Release { tag: r.tag_name.clone(), version, appimage, size: asset.size, bundle }));
        }
    }
    best.map(|(_, r)| r).ok_or_else(|| {
        let newest = stable.iter().max_by(|a, b| a.0.cmp(&b.0)).map(|(_, r)| r.tag_name.clone()).unwrap_or_default();
        RosemaryError::NoAsset { arch: arch.name(), tag: newest }
    })
}

fn api_url(repo: &str) -> String {
    format!("https://api.github.com/repos/{repo}/releases?per_page=30")
}

pub(crate) fn asset_url(repo: &str, tag: &str, name: &str) -> String {
    format!("https://github.com/{repo}/releases/download/{tag}/{name}")
}

/// Parse a `sha256sum` file. A name with a path in it, or any control
/// character, makes the whole file untrustworthy rather than one line.
pub fn parse_sums(text: &str) -> Result<Vec<(Sha256Hash, String)>, String> {
    let mut out = Vec::new();
    for (i, line) in text.lines().enumerate().filter(|(_, l)| !l.trim().is_empty()) {
        let (hash, rest) = line.split_at_checked(64).ok_or_else(|| format!("line {}: too short", i + 1))?;
        let name = rest
            .strip_prefix("  ")
            .or_else(|| rest.strip_prefix(" *"))
            .ok_or_else(|| format!("line {}: no name", i + 1))?;
        if name.is_empty()
            || name == "."
            || name == ".."
            || name.contains(['/', '\\'])
            || name.chars().any(|c| c.is_control())
        {
            return Err(format!("line {}: {name:?} is not a plain file name", i + 1));
        }
        let hash = Sha256Hash::parse(&format!("sha256:{hash}")).map_err(|e| format!("line {}: {e}", i + 1))?;
        out.push((hash, name.to_string()));
    }
    Ok(out)
}

pub(crate) fn hash_file(path: &Path) -> std::io::Result<Sha256Hash> {
    let mut f = std::fs::File::open(path)?;
    let mut h = Hasher::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(h.finish());
        }
        h.update(&buf[..n]);
    }
}

pub(crate) fn check_elf(path: &Path, arch: Arch) -> Result<(), String> {
    let mut head = [0u8; 20];
    std::fs::File::open(path)
        .and_then(|mut f| f.read_exact(&mut head))
        .map_err(|_| "shorter than an ELF header".to_string())?;
    if &head[..4] != b"\x7fELF" {
        return Err("not an ELF file".into());
    }
    let machine = u16::from_le_bytes([head[18], head[19]]);
    if machine != arch.elf_machine() {
        return Err(format!("built for machine {machine:#x}, not {}", arch.name()));
    }
    Ok(())
}

// ---- provenance ------------------------------------------------------------------

/// What the offline provenance check established.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Provenance {
    /// The bundle's in-toto subject names this file and carries its digest.
    pub subject_matches: bool,
    /// Always false: the Sigstore signature chain is not verified (ADR-068).
    pub signature_chain_verified: bool,
}

pub(crate) fn b64_decode(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0u32);
    for b in s.trim_end_matches('=').bytes() {
        let v = match b {
            b'A'..=b'Z' => b - b'A',
            b'a'..=b'z' => b - b'a' + 26,
            b'0'..=b'9' => b - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// Does any bundle line carry an in-toto statement whose subject is `name`
/// with digest `hash`? Offline, and not a signature check.
pub fn check_provenance(jsonl: &str, name: &str, hash: &Sha256Hash) -> Result<Provenance, String> {
    let want = hash.to_string();
    let want = want.strip_prefix("sha256:").unwrap_or_default();
    let mut seen_statement = false;
    for line in jsonl.lines().filter(|l| !l.trim().is_empty()) {
        let v: serde_json::Value = serde_json::from_str(line).map_err(|e| format!("not JSON lines: {e}"))?;
        let env = &v["dsseEnvelope"];
        if env["payloadType"].as_str() != Some("application/vnd.in-toto+json") {
            continue;
        }
        let Some(payload) = env["payload"].as_str().and_then(b64_decode) else { continue };
        let Ok(stmt) = serde_json::from_slice::<serde_json::Value>(&payload) else { continue };
        if !stmt["predicateType"].as_str().is_some_and(|p| p.starts_with("https://slsa.dev/provenance/")) {
            continue;
        }
        seen_statement = true;
        let hit = stmt["subject"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|s| s["name"].as_str() == Some(name) && s["digest"]["sha256"].as_str() == Some(want));
        if hit {
            return Ok(Provenance { subject_matches: true, signature_chain_verified: false });
        }
    }
    Err(if seen_statement {
        format!("no provenance subject is {name} with digest {hash}")
    } else {
        "the bundle holds no SLSA provenance statement".into()
    })
}

// ---- install ---------------------------------------------------------------------

#[derive(Debug)]
pub struct Installed {
    pub version: String,
    pub appimage: PathBuf,
    pub sha256: Sha256Hash,
    /// True when the release was already the installed one and nothing was fetched.
    pub already_installed: bool,
    pub provenance: Provenance,
    /// True when the network failed and the kept build was used instead.
    pub offline: bool,
}

impl Installed {
    /// One honest sentence for a log or a settings row.
    pub fn summary(&self) -> String {
        format!(
            "Rosemary {}: SHA-256 {} the release's SHA256SUMS (integrity only); provenance subject {}; Sigstore signature chain not verified",
            self.version,
            // A kept build is not hashed again.
            if self.already_installed { "matched, when it was installed," } else { "matches" },
            if self.provenance.subject_matches { "matches the file digest" } else { "not checked" },
        )
    }
}

fn io_err(e: std::io::Error) -> RosemaryError {
    RosemaryError::Io(e)
}

/// Fetch the newest stable Rosemary for `arch` into `root` and keep it, unless
/// it is already there. `force` allows installing an older release than the
/// current one.
pub fn fetch_latest(
    root: &Path,
    repo: &str,
    arch: Arch,
    net: &dyn Net,
    force: bool,
    cancel: &Cancel,
    progress: &mut dyn FnMut(Progress),
) -> Result<Installed, RosemaryError> {
    // The staging directory is named after the process, and one launcher can
    // start this from its first-run window and from Settings.
    let _lock = crate::provider::exclusive(
        &root.join(".downloading"),
        "Rosemary is already being downloaded. Wait for that to finish.",
    )?;
    progress(Progress::Asking { provider: "rosemary" });
    let listing = match net.get_text(&api_url(repo), MAX_SMALL) {
        Ok(t) => t,
        Err(Unreachable::Status { status: 404, .. }) => {
            return Err(RosemaryError::NoRelease { repo: repo.to_string() })
        }
        Err(e) => return Err(e.into()),
    };
    let release = select(&listing, arch, repo)?;
    let offered = Version::parse(&release.version).expect("select only returns parsed versions");
    let installed = current_version(root).and_then(|v| Version::parse(&v).map(|p| (v, p)));
    if let Some((v, parsed)) = &installed {
        if *parsed == offered {
            return kept(root, v, false);
        }
        if *parsed > offered && !force {
            return Err(RosemaryError::Downgrade { installed: v.clone(), offered: release.version });
        }
    }
    cancel.check()?;

    std::fs::create_dir_all(root).map_err(io_err)?;
    let staging = root.join(format!(".staging-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(io_err)?;
    let result = stage_and_keep(root, &staging, repo, arch, net, &release, cancel, progress);
    let _ = std::fs::remove_dir_all(&staging);
    result
}

#[allow(clippy::too_many_arguments)]
fn stage_and_keep(
    root: &Path,
    staging: &Path,
    repo: &str,
    arch: Arch,
    net: &dyn Net,
    release: &Release,
    cancel: &Cancel,
    progress: &mut dyn FnMut(Progress),
) -> Result<Installed, RosemaryError> {
    let refuse = |what: &str, why: String| RosemaryError::Refused { what: what.to_string(), why };

    let sums = net.get_text(&asset_url(repo, &release.tag, "SHA256SUMS"), MAX_SMALL)?;
    let entries = parse_sums(&sums).map_err(|why| RosemaryError::Malformed { what: "SHA256SUMS".into(), why })?;
    let mut matching = entries.iter().filter(|(_, n)| *n == release.appimage).map(|(h, _)| *h);
    let expected =
        matching.next().ok_or_else(|| refuse("SHA256SUMS", format!("it has no line for {}", release.appimage)))?;
    if matching.any(|h| h != expected) {
        return Err(refuse("SHA256SUMS", format!("it lists {} twice with different digests", release.appimage)));
    }

    let part = staging.join(APPIMAGE);
    net.download(
        &asset_url(repo, &release.tag, &release.appimage),
        &part,
        MAX_APPIMAGE,
        cancel,
        &mut |done, total| progress(Progress::Fetching { file: release.appimage.clone(), done, total }),
    )?;

    progress(Progress::Verifying { file: release.appimage.clone() });
    let got_len = std::fs::metadata(&part).map_err(io_err)?.len();
    if let Some(size) = release.size.filter(|s| *s != got_len) {
        return Err(refuse(&release.appimage, format!("{got_len} bytes arrived, the release says {size}")));
    }
    let actual = hash_file(&part).map_err(io_err)?;
    if actual != expected {
        return Err(refuse(&release.appimage, format!("its digest is {actual}, SHA256SUMS says {expected}")));
    }
    check_elf(&part, arch).map_err(|why| refuse(&release.appimage, why))?;

    let bundle = net.get_text(&asset_url(repo, &release.tag, &release.bundle), MAX_SMALL)?;
    let provenance =
        check_provenance(&bundle, &release.appimage, &actual).map_err(|why| refuse(&release.bundle, why))?;
    cancel.check()?;

    // Executable only now, after every check above passed.
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o755)).map_err(io_err)?;
    let marker = serde_json::json!({
        "version": release.version,
        "arch": arch.name(),
        "repo": repo,
        "sha256": actual.to_string(),
        "checksum_source": "SHA256SUMS of the same release (integrity only)",
        "provenance_subject_matches": provenance.subject_matches,
        "signature_chain_verified": false,
    });
    std::fs::write(staging.join(MARKER), serde_json::to_vec_pretty(&marker).unwrap_or_default()).map_err(io_err)?;

    // Moving the whole directory is the atomic step: a version directory is
    // either absent or complete. An existing one (a forced reinstall) is moved
    // aside first and removed only after the new one is in place.
    let dest = root.join(&release.version);
    let aside = root.join(format!(".old-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&aside);
    let had = dest.exists();
    if had {
        std::fs::rename(&dest, &aside).map_err(io_err)?;
    }
    if let Err(e) = std::fs::rename(staging, &dest) {
        if had {
            let _ = std::fs::rename(&aside, &dest);
        }
        return Err(io_err(e));
    }
    let _ = std::fs::remove_dir_all(&aside);

    let before = current_version(root);
    if before.as_deref() != Some(release.version.as_str())
        && let Some(old) = &before
    {
        write_pointer(root, PREVIOUS, old).map_err(io_err)?;
    }
    write_pointer(root, CURRENT, &release.version).map_err(io_err)?;
    prune(root);
    Ok(Installed {
        version: release.version.clone(),
        appimage: dest.join(APPIMAGE),
        sha256: actual,
        already_installed: false,
        provenance,
        offline: false,
    })
}

/// Keep `current` and `previous`; remove every other version directory and any
/// leftover staging directory from a dead process.
fn prune(root: &Path) {
    let keep: Vec<String> = [current_version(root), previous_version(root)].into_iter().flatten().collect();
    let Ok(dir) = std::fs::read_dir(root) else { return };
    for entry in dir.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let stale = name.starts_with(".staging-") || name.starts_with(".old-");
        let old_version = Version::parse(&name).is_some() && !keep.contains(&name);
        if (stale && name != format!(".staging-{}", std::process::id())) || old_version {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

fn kept(root: &Path, version: &str, offline: bool) -> Result<Installed, RosemaryError> {
    let appimage = root.join(version).join(APPIMAGE);
    let marker: serde_json::Value = std::fs::read(root.join(version).join(MARKER))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default();
    let sha256 = marker["sha256"]
        .as_str()
        .and_then(|s| Sha256Hash::parse(s).ok())
        .map_or_else(|| hash_file(&appimage), Ok)
        .map_err(io_err)?;
    Ok(Installed {
        version: version.to_string(),
        appimage,
        sha256,
        already_installed: true,
        provenance: Provenance {
            subject_matches: marker["provenance_subject_matches"].as_bool().unwrap_or(false),
            signature_chain_verified: false,
        },
        offline,
    })
}

/// [`ensure`] with the pinned repository and the real network: what the shell's
/// download job runs when no Rosemary is present.
pub fn ensure_live(cancel: &Cancel, progress: &mut dyn FnMut(Progress)) -> Result<Installed, String> {
    // Refused before any request: an unpublished architecture would otherwise
    // list the releases only to report that none of them has an asset.
    if let Some(arch) = unpublished_host() {
        return Err(RosemaryError::NoAsset { arch: arch.name(), tag: "any release".into() }.to_string());
    }
    let repo = repo()?;
    ensure(&root(), &repo, &Http { quick: false }, cancel, progress).map_err(|e| e.to_string())
}

/// [`fetch_latest`] for the host, falling back to a kept build **only** when nothing answered: an
/// unreachable host says nothing about the file the user has, a refusal does.
pub fn ensure(
    root: &Path,
    repo: &str,
    net: &dyn Net,
    cancel: &Cancel,
    progress: &mut dyn FnMut(Progress),
) -> Result<Installed, RosemaryError> {
    let arch = Arch::host().ok_or(RosemaryError::UnsupportedHost)?;
    match fetch_latest(root, repo, arch, net, false, cancel, progress) {
        Err(RosemaryError::Net(Unreachable::Transport { .. })) if current_version(root).is_some() => {
            let v = current_version(root).expect("checked");
            kept(root, &v, true)
        }
        other => other,
    }
}

// ---- keeping the managed copy current -----------------------------------------

/// False when `CORDIAL_ROSEMARY_UPDATE` is `0`, `false`, `off` or `no`.
pub fn update_enabled() -> bool {
    !std::env::var(UPDATE_ENV)
        .is_ok_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "0" | "false" | "off" | "no"))
}

/// A stable release newer than the managed copy, without downloading it: the caller decides,
/// under `UpdateSettings::plan`. `None` with no managed copy or nothing newer.
pub fn newer_than_installed(
    root: &Path,
    repo: &str,
    arch: Arch,
    net: &dyn Net,
) -> Result<Option<String>, RosemaryError> {
    let Some((_, installed)) = current_version(root).and_then(|v| Version::parse(&v).map(|p| (v, p))) else {
        return Ok(None);
    };
    let listing = match net.get_text(&api_url(repo), MAX_SMALL) {
        Ok(t) => t,
        Err(Unreachable::Status { status: 404, .. }) => {
            return Err(RosemaryError::NoRelease { repo: repo.to_string() })
        }
        Err(e) => return Err(e.into()),
    };
    let release = select(&listing, arch, repo)?;
    let offered = Version::parse(&release.version).expect("select only returns parsed versions");
    Ok((offered > installed).then_some(release.version))
}

/// [`newer_than_installed`] with the real network, the pinned repository and
/// the environment's say. `Ok(None)` also covers a host with no published
/// build and `CORDIAL_ROSEMARY_UPDATE=0`.
pub fn check_live() -> Result<Option<String>, String> {
    let (true, true, Some(arch)) = (update_enabled(), fetchable(), Arch::host()) else { return Ok(None) };
    newer_than_installed(&root(), &repo()?, arch, &Http { quick: true }).map_err(|e| e.to_string())
}

/// Install the newest release over the managed copy, with every check the first
/// download has. The previous version is kept and a failure leaves the working
/// copy untouched. Call it only once the policy or the user has said yes.
pub fn install_update_live(cancel: &Cancel, progress: &mut dyn FnMut(Progress)) -> Result<Installed, String> {
    let arch = Arch::host().ok_or_else(|| RosemaryError::UnsupportedHost.to_string())?;
    fetch_latest(&root(), &repo()?, arch, &Http { quick: false }, false, cancel, progress).map_err(|e| e.to_string())
}

#[cfg(test)]
pub(crate) mod tests;
