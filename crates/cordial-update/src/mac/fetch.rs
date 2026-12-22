//! Downloading the macOS Player archive, from the CDN's hosts in turn.
//!
//! The streaming loop mirrors [`crate::download`]'s: a size cap checked on bytes
//! as they arrive, a `.partial` file that is removed on any failure, and a name
//! chosen here and never by the server. What differs is the integrity story.
//! The Android download has a hash to check against. This archive has none
//! published, so a successful fetch proves only that bytes arrived, and the
//! caller has to run [`super::codesign`] on what is inside before anything is
//! run. [`fetch_archive`] therefore returns a path and nothing that reads as
//! "verified".
//!
//! Measured against the live CDN on 2026-12-18 (HEAD and a 4-byte ranged GET,
//! nothing downloaded in full): the archive is an S3 object of about 166 MB,
//! `accept-ranges: bytes` holds and a `Range` request answers 206 with a
//! `content-range`, so a cut-off transfer resumes from its `.partial`. The
//! object's `etag` is a 32-hex digest that is probably its MD5 (INFERRED, S3's
//! rule for single-part uploads), which would catch a damaged transfer and
//! nothing more, and no manifest is served for it (`-rbxManifest.txt` is 403).

use super::{ClientVersion, ARCHIVE_HOST};
use crate::provider::Cancel;
use crate::url_policy::{self, Allowed};
use crate::Unreachable;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Hosts the archive may come from, in the order they are tried. Exact names:
/// a redirect to anywhere else is refused by [`url_policy::walk`], not followed.
pub const ARCHIVE_HOSTS: [&str; 3] = [ARCHIVE_HOST, "setup-aws.rbxcdn.com", "setup-ak.rbxcdn.com"];

/// The Player archive is on the order of 150 MB. A gigabyte is far above that
/// and far below filling a disk before the refusal arrives.
pub const MAX_BYTES: u64 = 1024 * 1024 * 1024;

/// Every URL the archive for `version` may be fetched from, best first.
pub fn archive_urls(version: &ClientVersion) -> Vec<String> {
    ARCHIVE_HOSTS.iter().map(|h| format!("https://{h}/mac/{}-RobloxPlayer.zip", version.upload)).collect()
}

fn agent() -> ureq::Agent {
    // A transfer takes minutes, so the global timeout is generous and the
    // connect timeout is not: a dead mirror should cost seconds, not minutes.
    url_policy::agent(Duration::from_secs(15), Duration::from_secs(30 * 60))
}

fn stream(
    url: &str,
    partial: &Path,
    cancel: &Cancel,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<(), Unreachable> {
    let allowed = Allowed { hosts: ARCHIVE_HOSTS.iter().map(|h| h.to_string()).collect(), subdomains: false };
    // Resume from what an earlier attempt left, if it left anything.
    let have = std::fs::metadata(partial).map(|m| m.len()).unwrap_or(0);
    let range = format!("bytes={have}-");
    let headers: Vec<(&str, &str)> = if have > 0 { vec![("Range", range.as_str())] } else { Vec::new() };
    let (final_url, mut response) = url_policy::walk(&agent(), url, &allowed, &headers)?;
    let status = response.status().as_u16();
    // A 200 to a ranged request means the server ignored the range and is
    // sending the whole object, so the old bytes are not a prefix of what
    // follows and are started over.
    let resuming = have > 0 && status == 206;
    if have > 0 && !resuming {
        let _ = std::fs::remove_file(partial);
    }
    if !(200..300).contains(&status) {
        let body = response.body_mut().with_config().limit(4096).read_to_string().unwrap_or_default();
        return Err(Unreachable::Status { url: final_url, status, body });
    }
    let declared = response.body().content_length();
    let io = |e: std::io::Error| Unreachable::Transport { url: final_url.clone(), why: e.to_string() };
    let mut body = response.body_mut().with_config().limit(MAX_BYTES + 1).reader();
    let mut file = match resuming {
        true => std::fs::OpenOptions::new().append(true).open(partial).map_err(io)?,
        false => std::fs::File::create(partial).map_err(io)?,
    };
    let mut buf = vec![0u8; 256 * 1024];
    let mut total = if resuming { have } else { 0 };
    let declared = declared.map(|d| if resuming { d + have } else { d });
    loop {
        if cancel.stopped() {
            return Err(Unreachable::Cancelled);
        }
        let n = body.read(&mut buf).map_err(io)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > MAX_BYTES {
            return Err(Unreachable::Refused { what: final_url, why: format!("more than {MAX_BYTES} bytes") });
        }
        file.write_all(&buf[..n]).map_err(io)?;
        progress(total, declared);
    }
    file.flush().map_err(io)
}

/// Download `version`'s archive into `into` as `<upload>.zip`, trying each host
/// until one delivers. The error is the last host's, which is the one the user
/// can act on; a cancel stops the whole thing at once.
pub fn fetch_archive(
    version: &ClientVersion,
    into: &Path,
    cancel: &Cancel,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<PathBuf, Unreachable> {
    std::fs::create_dir_all(into)
        .map_err(|e| Unreachable::Transport { url: into.display().to_string(), why: e.to_string() })?;
    let final_path = into.join(format!("{}.zip", version.upload));
    let partial = into.join(format!("{}.zip.partial", version.upload));
    let mut last = None;
    for url in archive_urls(version) {
        match stream(&url, &partial, cancel, progress) {
            Ok(()) => {
                std::fs::rename(&partial, &final_path).map_err(|e| Unreachable::Transport {
                    url: final_path.display().to_string(),
                    why: e.to_string(),
                })?;
                return Ok(final_path);
            }
            // A cancel or a dropped connection keeps what arrived, so the next
            // attempt resumes instead of starting again from zero.
            Err(Unreachable::Cancelled) => return Err(Unreachable::Cancelled),
            Err(e @ Unreachable::Transport { .. }) => last = Some(e),
            Err(e) => {
                let _ = std::fs::remove_file(&partial);
                last = Some(e);
            }
        }
    }
    Err(last.expect("ARCHIVE_HOSTS is not empty"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v() -> ClientVersion {
        ClientVersion { version: "0.1".into(), upload: "version-abc123".into() }
    }

    #[test]
    fn the_primary_host_is_tried_first_and_every_url_is_https_on_a_listed_host() {
        let urls = archive_urls(&v());
        assert_eq!(urls[0], "https://setup.rbxcdn.com/mac/version-abc123-RobloxPlayer.zip");
        assert_eq!(urls.len(), 3);
        let allowed = Allowed { hosts: ARCHIVE_HOSTS.iter().map(|h| h.to_string()).collect(), subdomains: false };
        for u in urls {
            assert!(url_policy::check(&u, &allowed).is_ok(), "{u}");
        }
    }

    #[test]
    fn a_host_not_on_the_list_is_refused_by_the_policy() {
        let allowed = Allowed { hosts: ARCHIVE_HOSTS.iter().map(|h| h.to_string()).collect(), subdomains: false };
        assert!(url_policy::check("https://evil.example/mac/x.zip", &allowed).is_err());
        assert!(url_policy::check("http://setup.rbxcdn.com/mac/x.zip", &allowed).is_err());
    }
}
