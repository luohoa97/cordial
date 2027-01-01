//! Fetching the build from APKPure, a mirror that is not Roblox
//! ([ADR-025](../../../docs/adr/ADR-025-fetching-from-a-third-party-mirror.md)).
//!
//! It is acceptable only because [`crate::apk_signature`] verifies that Roblox's certificate
//! signed these exact bytes: a caller that skips the check has removed that. The check covers
//! archives, **not the version list**, so a mirror can still be down, serve an old version as
//! current, or see who asked and when.
//!
//! The response is a protobuf-shaped encoding with no published schema, read by byte patterns that
//! held on measured responses, so treat the reader as a maintenance surface.
//! [`docs/analysis/apk-mirrors.md`](../../../../docs/analysis/apk-mirrors.md) shows a working
//! response, and `cargo run --release -p cordial-update --example fetch_probe` re-measures it.
//!
//! | Byte | Protobuf meaning |
//! |---|---|
//! | `0x2a` | field 5, length-delimited: the version code, ASCII decimal |
//! | `0x32` | field 6: the version name, ASCII |
//! | `0x3a` | field 7: its tag is the ASCII colon the scan anchors on |
//! | `0x4a` | field 9: a download URL |
//!
//! Lengths are single-byte varints except for URLs, whose length is two bytes.
//!
//! The ABI filter is only a hint to the service. The archive is opened and searched for
//! [`crate::apk::LIBRARY_IN_APK`], so the broad-filter retry buys availability and cannot buy a
//! wrong answer.

use super::{Archives, Available, Progress, Provider};
use crate::url_policy;
use crate::Unreachable;
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Where the version list is asked for, and which hosts may serve the bytes. Another URL must
/// answer in APKPure's exact shape.
///
/// Letting the user widen [`crate::url_policy`]'s allow-list is deliberate: it stops the
/// *mirror* sending Cordial somewhere of its choosing, and **whatever host serves the archive,
/// it installs only if Roblox's certificate signed it**, so a hostile base URL can waste
/// bandwidth and see who asked but cannot serve a modified Roblox.
#[derive(Debug, Clone)]
pub struct Mirror {
    pub metadata_url: String,
    pub download_hosts: Vec<String>,
    pub headers: Vec<(String, String)>,
}

/// The default endpoint; `docs/analysis/apk-mirrors.md` records a working response.
const DEFAULT_METADATA: &str = "https://api.pureapk.com/m/v3/cms/app_version?hl=en-US&package_name=com.roblox.client";

/// APKPure's own names, plus `winudf.com`, the CDN the bytes actually come from: without it every
/// real transfer is refused. It is a third organisation trusted with the transport, hence named.
const DEFAULT_DOWNLOAD_HOSTS: [&str; 3] = ["pureapk.com", "apkpure.com", "winudf.com"];

/// The APKPure client version code the service keys its response shape on. The constant most
/// likely to age out: look here first if a healthy 200 has no markers.
const X_CV: &str = "3172501";
/// Android 10, the SDK level claimed. Bounds which builds are offered.
const X_SV: &str = "29";
/// An opaque flag the client sends. It must be present; its meaning is not
/// known here and guessing at one would be worse than saying so.
const X_GP: &str = "1";

/// Point Cordial at a different endpoint of the same shape.
pub const MIRROR_URL_ENV: &str = "CORDIAL_MIRROR_URL";

/// Hosts that may serve the archives, comma separated, when the endpoint above
/// hands back URLs on names it does not itself use.
pub const MIRROR_HOSTS_ENV: &str = "CORDIAL_MIRROR_DOWNLOAD_HOSTS";

impl Default for Mirror {
    fn default() -> Self {
        Mirror {
            metadata_url: DEFAULT_METADATA.to_string(),
            download_hosts: DEFAULT_DOWNLOAD_HOSTS.iter().map(|s| s.to_string()).collect(),
            headers: vec![("x-cv".into(), X_CV.into()), ("x-sv".into(), X_SV.into()), ("x-gp".into(), X_GP.into())],
        }
    }
}

impl Mirror {
    /// The configured mirror, or the default one. A custom URL with no host list may download from
    /// its own host and subdomains only, not APKPure's CDN names.
    pub fn configured() -> Result<Self, Unreachable> {
        let Some(url) = std::env::var(MIRROR_URL_ENV).ok().filter(|s| !s.trim().is_empty()) else {
            return Ok(Mirror::default());
        };
        let url = url.trim().to_string();

        // Checked when read, so a typo names the variable instead of surfacing later as a
        // transport error.
        let host = url_policy::host_of(&url)?;
        url_policy::check(&url, &url_policy::Allowed::exactly(host.clone())).map_err(|e| Unreachable::Malformed {
            url: url.clone(),
            why: format!("{MIRROR_URL_ENV} is not a URL Cordial can fetch from: {e}"),
        })?;

        let hosts = match std::env::var(MIRROR_HOSTS_ENV).ok().filter(|s| !s.trim().is_empty()) {
            Some(list) => list.split(',').map(|h| h.trim().to_ascii_lowercase()).filter(|h| !h.is_empty()).collect(),
            None => vec![host],
        };

        Ok(Mirror { metadata_url: url, download_hosts: hosts, ..Mirror::default() })
    }

    fn metadata_allowed(&self) -> Result<url_policy::Allowed, Unreachable> {
        Ok(url_policy::Allowed::exactly(url_policy::host_of(&self.metadata_url)?))
    }

    fn download_allowed(&self) -> url_policy::Allowed {
        url_policy::Allowed::any_of(self.download_hosts.clone())
    }

    /// The metadata URL with the ABI filter this request wants.
    fn headers_with(&self, abi: &str) -> Vec<(String, String)> {
        let mut h = self.headers.clone();
        h.push(("x-abis".into(), abi.into()));
        h
    }
}

/// The `x-abis` value that gets APKPure's monolithic APK, with every ABI. It must not become
/// [`crate::apk::HOST_ABI`]: asked for `arm64-v8a`, APKPure serves XAPK bundles that
/// `held()`/`classify()` cannot open.
///
/// Known gap: on aarch64 an ARM-only release is invisible until an x86_64 build ships; fixing
/// that needs XAPK support
/// ([ADR-043](../../../../docs/adr/ADR-043-the-roblox-build-is-the-binarys-architecture.md)).
const ABI_EXACT: &str = "x86_64";
/// Every ABI, for the retry: APKPure's filtered index sometimes omits a bundle that has the
/// matching split, older versions especially. These are APKPure's names, not Cordial's.
const ABI_BROAD: &str = "arm64-v8a,armeabi-v7a,armeabi,x86,x86_64";

/// Metadata is small. Anything larger than this is not a version list, and
/// reading it into memory would be this fetcher's own denial of service.
const MAX_METADATA: u64 = 4 * 1024 * 1024;
/// One archive. Roblox's is about 150 MB across two files; a gigabyte is
/// generous and still bounded.
const MAX_ARCHIVE: u64 = 1024 * 1024 * 1024;

/// More than this many candidate archives for one version means the response
/// was not understood, and downloading them all to find out would cost
/// gigabytes to answer a question the first one usually answers.
const MAX_CANDIDATES: usize = 4;

const CONNECT: Duration = Duration::from_secs(10);
const METADATA_TRANSFER: Duration = Duration::from_secs(60);
const ARCHIVE_TRANSFER: Duration = Duration::from_secs(900);

/// The seconds to wait before each new try at continuing a cut download: two minutes in all,
/// enough for Wi-Fi to come back after a drop or a sleep.
const RESUME_PAUSES: [u64; 7] = [2, 5, 10, 15, 28, 30, 30];

/// No new try after this long. A host that accepts a request and never answers it holds each try
/// for all of [`ARCHIVE_TRANSFER`].
const RESUME_WITHIN: Duration = Duration::from_secs(240);

#[derive(Debug, Default)]
pub struct ApkPure;

/// Bytes that may appear in a version name.
fn version_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'_' | b'-')
}

/// Bytes that may appear in a URL, per the shape these URLs actually take.
fn url_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-@:%._+~#=?&/()".contains(&b)
}

/// Where a version name sits in the response.
#[derive(Debug, Clone)]
struct Marker {
    start: usize,
    /// The offset of the `0x3a` that terminates the name.
    colon: usize,
    name: String,
}

/// Every version name in the response, in file order: starts with a digit, not preceded by a
/// name byte, contains a dot and is followed by `0x3a`, which excludes every other digit run.
fn markers(d: &[u8]) -> Vec<Marker> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < d.len() {
        if d[i].is_ascii_digit() && (i == 0 || !version_byte(d[i - 1])) {
            let mut j = i;
            while j < d.len() && version_byte(d[j]) {
                j += 1;
            }
            let run = &d[i..j];
            if run.contains(&b'.') && j < d.len() && d[j] == 0x3a {
                if let Ok(name) = std::str::from_utf8(run) {
                    out.push(Marker { start: i, colon: j, name: name.to_string() });
                }
                i = j;
                continue;
            }
        }
        i += 1;
    }
    out
}

/// The version code before `marker`'s name. The last condition requires the name to begin
/// exactly at the marker, or one record's code could be attached to another's name.
fn code_before(d: &[u8], marker: &Marker) -> Option<u64> {
    let name_len = marker.colon - marker.start;
    if name_len > u8::MAX as usize {
        return None;
    }
    let floor = marker.start.saturating_sub(128);
    for p in (floor..marker.start).rev() {
        if d[p] != 0x2a {
            continue;
        }
        let len = *d.get(p + 1)? as usize;
        if !(1..=20).contains(&len) {
            continue;
        }
        let digits = d.get(p + 2..p + 2 + len)?;
        if !digits.iter().all(u8::is_ascii_digit) {
            continue;
        }
        if *d.get(p + 2 + len)? != 0x32 {
            continue;
        }
        if *d.get(p + 3 + len)? as usize != name_len {
            continue;
        }
        if p + 4 + len != marker.start {
            continue;
        }
        let mut code: u64 = 0;
        for b in digits {
            code = code.checked_mul(10)?.checked_add((b - b'0') as u64)?;
        }
        return (code != 0).then_some(code);
    }
    None
}

/// The download URLs inside one record. `APKJ` and `XAPKJ` are the artefact kind followed by the
/// `0x4a` tag; the URL starts two bytes later because its length is a two-byte varint.
fn urls_in(record: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    let mut at = 0usize;
    while at + 4 <= record.len() {
        let Some(found) = record[at..].windows(4).position(|w| w == b"APKJ") else { break };
        let x = at + found;
        let begin = x + 4 + 2;
        let mut j = begin;
        while j < record.len() && url_byte(record[j]) {
            j += 1;
        }
        // The record may end inside the length, with no URL after it.
        let Some(url) = record.get(begin..j) else { break };
        if let Ok(url) = std::str::from_utf8(url)
            && url.starts_with("https://")
        {
            out.push(url.to_string());
        }
        at = x + 4;
    }
    out
}

/// Ask the service for the version list, with `abi` as the filter.
fn metadata(mirror: &Mirror, abi: &str) -> Result<Vec<u8>, Unreachable> {
    let agent = url_policy::agent(CONNECT, METADATA_TRANSFER);
    let owned = mirror.headers_with(abi);
    let headers: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let (url, mut response) = url_policy::walk(&agent, &mirror.metadata_url, &mirror.metadata_allowed()?, &headers)?;

    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        let body = response.body_mut().with_config().limit(64 * 1024).read_to_string().unwrap_or_default();
        return Err(Unreachable::Status { url, status, body });
    }

    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(MAX_METADATA)
        .read_to_end(&mut bytes)
        .map_err(|e| Unreachable::Transport { url: url.clone(), why: e.to_string() })?;
    if bytes.len() as u64 >= MAX_METADATA {
        return Err(Unreachable::Malformed {
            url,
            why: "the version list exceeds its size limit, so it is not a version list".into(),
        });
    }
    Ok(bytes)
}

/// Every version the mirror lists for x86-64, newest first, for the Version page, which asks when
/// shown and never at startup. Narrow filter only, for the reason `newest` gives.
pub fn offered() -> Result<Vec<Available>, Unreachable> {
    let mirror = Mirror::configured()?;
    let body = metadata(&mirror, ABI_EXACT)?;
    let found = versions_in(&body);
    if found.is_empty() {
        return Err(Unreachable::Malformed {
            url: mirror.metadata_url.clone(),
            why: "the version list carries no versions Cordial can read".into(),
        });
    }
    Ok(found)
}

/// The versions in a response, once each, ordered by version code. Left out: a name with no
/// adjacent code (not a record's version), and one not digits and dots, because downloading it
/// makes it a directory name.
fn versions_in(d: &[u8]) -> Vec<Available> {
    let mut out: Vec<Available> = Vec::new();
    for m in markers(d) {
        if out.iter().any(|a| a.name == m.name) || !crate::store::is_valid_version(&m.name) {
            continue;
        }
        if let Some(code) = code_before(d, &m) {
            out.push(Available { name: m.name.clone(), code });
        }
    }
    out.sort_by_key(|b| std::cmp::Reverse(b.code));
    out
}

/// The download URLs the response offers for exactly `version`.
fn downloads_for(d: &[u8], version: &str) -> Vec<String> {
    let marks = markers(d);
    let mut out: Vec<String> = Vec::new();
    for (i, m) in marks.iter().enumerate() {
        if m.name != version {
            continue;
        }
        let end = marks.get(i + 1).map(|n| n.start).unwrap_or(d.len());
        // One URL per record: the first is the artefact, the rest are the same
        // file behind other names.
        if let Some(url) = urls_in(&d[m.colon + 1..end]).into_iter().next()
            && !out.contains(&url)
        {
            out.push(url);
        }
    }
    out
}

type Answer = Result<(String, ureq::http::Response<ureq::Body>), Unreachable>;

fn header(response: &ureq::http::Response<ureq::Body>, name: &str) -> Option<String> {
    response.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned)
}

/// One request, with these extra headers.
type Get<'a> = dyn FnMut(&[(&str, &str)]) -> Answer + 'a;

/// Stream one URL to `dest`.
fn download(
    mirror: &Mirror,
    url: &str,
    cancel: &super::Cancel,
    dest: &Path,
    progress: &mut dyn FnMut(Progress),
) -> Result<(), Unreachable> {
    let agent = url_policy::agent(CONNECT, ARCHIVE_TRANSFER);
    let allowed = mirror.download_allowed();
    let pauses = RESUME_PAUSES.map(Duration::from_secs);
    receive(&mut |headers| url_policy::walk(&agent, url, &allowed, headers), &pauses, cancel, dest, progress)
}

/// Write what `get` answers with to `dest`, capping the bytes that arrive, since
/// `Content-Length` is only the sender's claim.
///
/// The agent's time limit covers the whole body, so a response cut short after bringing bytes is
/// continued with `Range`; one that brings nothing ends the download. A `Range` request that
/// nothing answers is made again after each of `pauses`. `get` is a parameter because the tests'
/// server is plain http, which [`url_policy`] refuses.
fn receive(
    get: &mut Get,
    pauses: &[Duration],
    cancel: &super::Cancel,
    dest: &Path,
    progress: &mut dyn FnMut(Progress),
) -> Result<(), Unreachable> {
    let (mut final_url, mut response) = get(&[])?;

    let status = response.status().as_u16();
    if !(200..300).contains(&status) {
        return Err(Unreachable::Status { url: final_url, status, body: String::new() });
    }

    let mut total = header(&response, "content-length").and_then(|v| v.parse::<u64>().ok());
    if let Some(t) = total
        && t > MAX_ARCHIVE
    {
        return Err(Unreachable::Malformed {
            url: final_url,
            why: format!("the archive declares {t} bytes, which exceeds its size limit"),
        });
    }

    let name = dest.file_name().unwrap_or_default().to_string_lossy().to_string();
    let temporary = dest.with_extension("partial");
    let outcome = (|| -> Result<(), Unreachable> {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temporary)
            .map_err(|e| Unreachable::NoSource { why: e.to_string() })?;

        // What names this file to `If-Range`, which may not be given a weak ETag. Without one, or
        // without a length, two responses cannot be shown to be parts of one file.
        let mut validator = header(&response, "etag")
            .filter(|v| !v.starts_with("W/"))
            .map(|v| ("etag", v))
            .or_else(|| header(&response, "last-modified").map(|v| ("last-modified", v)));
        let mut buf = vec![0u8; 256 * 1024];
        let mut done: u64 = 0;
        let mut announced: u64 = 0;
        loop {
            let had = done;
            let mut reader = response.body_mut().as_reader();
            let cut = loop {
                let n = match reader.read(&mut buf) {
                    Ok(0) => break None,
                    Ok(n) => n,
                    Err(e) => break Some(e),
                };
                done += n as u64;
                // Between chunks: a read in flight cannot be interrupted. The error unwinds like any
                // failure, so the partial file is removed rather than mistaken for a resumable one.
                cancel.check()?;
                if done > MAX_ARCHIVE {
                    return Err(Unreachable::Malformed {
                        url: final_url.clone(),
                        why: "the archive exceeds its size limit".into(),
                    });
                }
                file.write_all(&buf[..n]).map_err(|e| Unreachable::NoSource { why: e.to_string() })?;
                // Every megabyte: a coarser step makes the progress bar jump.
                if done - announced >= 1024 * 1024 {
                    announced = done;
                    progress(Progress::Fetching { file: name.clone(), done, total });
                }
            };
            let Some(cut) = cut else { break };
            cancel.check()?;
            let (true, Some(length), Some((kind, value))) = (done > had, total, &validator) else {
                return Err(Unreachable::Transport { url: final_url.clone(), why: cut.to_string() });
            };
            tracing::info!("download cut at {done} of {length} bytes ({cut}), continuing");
            let range = format!("bytes={done}-");
            let mut pauses = pauses.iter();
            let since = std::time::Instant::now();
            (final_url, response) = loop {
                match (get(&[("Range", &range), ("If-Range", value)]), pauses.next()) {
                    (Err(Unreachable::Transport { why, .. }), Some(pause)) if since.elapsed() < RESUME_WITHIN => {
                        tracing::info!("could not continue the download ({why}), trying again in {pause:?}");
                        wait(*pause, cancel)?;
                    }
                    (answer, _) => break answer?,
                }
            };
            match response.status().as_u16() {
                206 if header(&response, "content-range")
                    == Some(format!("bytes {done}-{}/{length}", length.saturating_sub(1)))
                    && header(&response, kind).is_none_or(|v| v == *value) => {}
                // The whole file again: the range was ignored, or the file has changed. Start over,
                // and do not ask a second time, or a server with no ranges would loop for ever.
                200 => {
                    total = header(&response, "content-length").and_then(|v| v.parse().ok());
                    validator = None;
                    file.set_len(0)
                        .and_then(|()| file.rewind())
                        .map_err(|e| Unreachable::NoSource { why: e.to_string() })?;
                    (done, announced) = (0, 0);
                }
                206 => {
                    return Err(Unreachable::Malformed {
                        url: final_url.clone(),
                        why: "the server answered with a different part or a different file from \
                              the one asked for"
                            .into(),
                    })
                }
                status => return Err(Unreachable::Status { url: final_url.clone(), status, body: String::new() }),
            }
        }
        if done == 0 {
            return Err(Unreachable::Malformed { url: final_url.clone(), why: "the download is empty".into() });
        }
        file.sync_all().map_err(|e| Unreachable::NoSource { why: e.to_string() })?;
        drop(file);

        // A ZIP local header, checked before anything downstream opens it. An
        // HTML error page served with a 200 is caught here rather than three
        // steps later inside a zip reader, where it reads as a corrupt archive.
        let mut head = [0u8; 4];
        let mut f = std::fs::File::open(&temporary).map_err(|e| Unreachable::NoSource { why: e.to_string() })?;
        f.read_exact(&mut head).map_err(|e| Unreachable::NoSource { why: e.to_string() })?;
        if head[0] != b'P'
            || head[1] != b'K'
            || !matches!(head[2], 0x03 | 0x05 | 0x07)
            || !matches!(head[3], 0x04 | 0x06 | 0x08)
        {
            return Err(Unreachable::Malformed {
                url: final_url.clone(),
                why: "what arrived is not a ZIP archive, so it is not an APK".into(),
            });
        }

        std::fs::rename(&temporary, dest).map_err(|e| Unreachable::NoSource { why: e.to_string() })?;
        progress(Progress::Fetching { file: name.clone(), done, total });
        Ok(())
    })();

    if outcome.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    outcome
}

/// Sleep for `pause`, or until `cancel`.
fn wait(pause: Duration, cancel: &super::Cancel) -> Result<(), Unreachable> {
    let until = std::time::Instant::now() + pause;
    loop {
        cancel.check()?;
        let left = until.saturating_duration_since(std::time::Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        std::thread::sleep(left.min(Duration::from_millis(200)));
    }
}

impl Provider for ApkPure {
    fn name(&self) -> &'static str {
        "apkpure"
    }

    /// No retry on the broad filter, deliberately: it would let an ARM-only release become "the
    /// newest version" and send every later step towards a build that cannot start.
    /// `docs/analysis/apk-mirrors.md` has a real one.
    fn newest(&self, progress: &mut dyn FnMut(Progress)) -> Result<Available, Unreachable> {
        progress(Progress::Asking { provider: self.name() });
        let mirror = Mirror::configured()?;
        let body = metadata(&mirror, ABI_EXACT)?;
        let marks = markers(&body);
        let first = marks.first().ok_or_else(|| Unreachable::Malformed {
            url: mirror.metadata_url.clone(),
            why: "the version list carries no versions. If this endpoint was set with \
                  CORDIAL_MIRROR_URL it is answering in a shape this reader does not \
                  understand; otherwise the service has changed."
                .into(),
        })?;
        let code = code_before(&body, first).ok_or_else(|| Unreachable::Malformed {
            url: mirror.metadata_url.clone(),
            why: format!(
                "the version list names {} and carries no version code for it, so its shape \
                 has changed",
                first.name
            ),
        })?;
        Ok(Available { name: first.name.clone(), code })
    }

    fn fetch(
        &self,
        version: &Available,
        cancel: &super::Cancel,
        into: &Path,
        progress: &mut dyn FnMut(Progress),
    ) -> Result<Archives, Unreachable> {
        if into.read_dir().map(|mut d| d.next().is_some()).unwrap_or(false) {
            return Err(Unreachable::NoSource {
                why: format!(
                    "{} already holds files, and a download writes into an empty directory \
                     so a previous attempt's leftovers cannot be mistaken for this one's",
                    into.display()
                ),
            });
        }

        // The narrow filter, then the broad one. See ABI_BROAD: this buys
        // availability for older versions and cannot buy a wrong answer,
        // because what arrives is opened and checked for the engine.
        let mirror = Mirror::configured()?;
        let mut urls = downloads_for(&metadata(&mirror, ABI_EXACT)?, &version.name);
        if urls.is_empty() {
            urls = downloads_for(&metadata(&mirror, ABI_BROAD)?, &version.name);
        }
        if urls.is_empty() {
            return Err(Unreachable::Malformed {
                url: mirror.metadata_url.clone(),
                why: format!(
                    "the mirror does not offer version {}. It is reachable and it does not \
                     have that build.",
                    version.name
                ),
            });
        }
        if urls.len() > MAX_CANDIDATES {
            return Err(Unreachable::Malformed {
                url: mirror.metadata_url.clone(),
                why: format!(
                    "the mirror offers {} different archives for version {}, which is more \
                     than Cordial will try",
                    urls.len(),
                    version.name
                ),
            });
        }
        let allowed = mirror.download_allowed();
        for url in &urls {
            url_policy::check(url, &allowed)?;
        }

        let mut landed: Vec<PathBuf> = Vec::new();
        let result = (|| -> Result<(), Unreachable> {
            for (i, url) in urls.iter().enumerate() {
                let dest = into.join(format!("candidate-{i}.apk"));
                download(&mirror, url, cancel, &dest, progress)?;
                landed.push(dest);
                // Stop once the engine and assets have both landed: one monolithic archive (229 MB)
                // is the ordinary case, and fetching the other candidates would multiply that.
                let (engine, assets) = held(&landed);
                if engine.is_some() && assets.is_some() {
                    break;
                }
            }
            Ok(())
        })();
        if let Err(e) = result {
            // No partial candidate set: leftovers a later run takes for a complete download pair
            // assets from one release with an engine from another.
            for p in &landed {
                let _ = std::fs::remove_file(p);
            }
            return Err(e);
        }

        classify(&landed).ok_or_else(|| Unreachable::Malformed {
            url: mirror.metadata_url.clone(),
            why: format!(
                "the mirror served {} archive(s) for version {} and they do not carry both \
                 {} and the assets, so what arrived is not a whole build",
                landed.len(),
                version.name,
                crate::apk::LIBRARY_IN_APK
            ),
        })
    }
}

/// Which of `files`, if any, holds the engine and which the assets. Split out of [`classify`] so
/// `fetch` can ask after each candidate lands whether it already has enough.
fn held(files: &[PathBuf]) -> (Option<PathBuf>, Option<PathBuf>) {
    let mut engine: Option<PathBuf> = None;
    let mut assets: Option<PathBuf> = None;
    for f in files {
        let Ok(file) = std::fs::File::open(f) else { continue };
        let Ok(mut zip) = zip::ZipArchive::new(std::io::BufReader::new(file)) else { continue };
        if engine.is_none() && zip.by_name(crate::apk::LIBRARY_IN_APK).is_ok() {
            engine = Some(f.clone());
        }
        if assets.is_none()
            && (0..zip.len()).any(|i| zip.by_index(i).is_ok_and(|e| e.name().is_ok_and(|n| n.starts_with("assets/"))))
        {
            assets = Some(f.clone());
        }
    }
    (engine, assets)
}

/// Which of the downloaded archives is the base and which holds the engine, read from the archives
/// and not their names, which came from the mirror.
fn classify(files: &[PathBuf]) -> Option<Archives> {
    let (engine, assets) = held(files);
    // Both, or nothing: an engine installed as its own base has no assets, and
    // the client fails at launch instead of the download failing here.
    Some(Archives { base: assets?, split: engine? })
}

#[cfg(test)]
mod tests;
