//! Fetching the plugin interpreter, for the hosts that cannot get one.
//!
//! Plugins are Deno programs (ADR-008) and Cordial execs `deno` off `PATH`. Fedora and Debian do
//! not package it, so the deb, rpm, AppImage and Flatpak would otherwise ship a plugin system that
//! cannot run a plugin.
//!
//! ## Why fetched rather than bundled
//!
//! A Flatpak user *cannot* install an interpreter: `PATH` is the runtime's, and `flatpak-spawn
//! --host` needs a name ADR-002 refuses as a sandbox escape. One fetch then covers every format,
//! where bundling adds size to four artefacts and turns a Deno CVE into four re-releases
//! ([ADR-008](../../../docs/adr/ADR-008-plugins-are-typescript-on-deno.md)). Arch never fetches:
//! its package is a dependency and `PATH` is searched first.
//!
//! ## What is pinned, and why both halves
//!
//! The version *and* its hash are constants here. Nothing asks the network what the current
//! release is, so there is no answer to be lied to about, and `download` checks the hash before
//! the file gets the name anything looks for. Bumping Deno is a commit that changes these
//! constants.

use crate::download::{self, Progress, Refusal, Source};
use crate::sha256::Sha256Hash;
use std::path::{Path, PathBuf};

/// The pinned release. Keep in step with
/// `cordial_plugins::sandbox::MANAGED_DENO_VERSION`, which is where the
/// install path's version component comes from; the test below pins that they
/// agree, because two constants that must match eventually do not.
pub const VERSION: &str = "2.9.9";

/// The build Cordial fetches, one per host architecture.
///
/// **This was a single unconditional constant until the aarch64 port**, with a
/// comment claiming "Cordial is x86-64 only -- the whole project exists to run
/// an x86-64 Android library". That stopped being true the moment
/// `cordial_update::apk` grew an aarch64 `HOST_ABI` -- Deno itself ships a
/// `linux-gnu` build for both, and there is no reason the plugin interpreter
/// should be the one thing on an aarch64 build that has no download to reach
/// for.
#[cfg(target_arch = "x86_64")]
const ASSET: &str = "deno-x86_64-unknown-linux-gnu.zip";
#[cfg(target_arch = "aarch64")]
const ASSET: &str = "deno-aarch64-unknown-linux-gnu.zip";

/// The expected hash of [`ASSET`] for [`VERSION`].
///
/// Written down rather than fetched alongside the archive, because a checksum served from the same
/// place as the file proves only that the two agree. Take a new one from Deno's published
/// `.sha256sum` for the release and check it against the downloaded archive.
#[cfg(target_arch = "x86_64")]
const SHA256: &str = "sha256:96d071a7efe3104f3aab665ea4cfd7be8268a9b0e1ecdb4648b0108da91dd909";
#[cfg(target_arch = "aarch64")]
const SHA256: &str = "sha256:038787cef2029b4c8260abfea17bbfd7b7af2d62e023d4d629d0006848c36df1";

fn url() -> String {
    format!("https://github.com/denoland/deno/releases/download/v{VERSION}/{ASSET}")
}

/// Where the archive says the interpreter is, inside itself.
const ENTRY: &str = "deno";

/// Fetch and install the interpreter into `dir`, returning the binary's path.
///
/// `dir` comes from the caller -- `cordial_plugins::sandbox::managed_deno_dir`
/// -- rather than being decided here. Neither crate depends on the other, and
/// a path computed in two places is a path that drifts; passing it keeps one
/// definition without inventing a dependency edge between a downloader and a
/// sandbox.
///
/// Already-installed is success, not an error, so a caller may run this
/// unconditionally.
pub fn install(dir: &Path, progress: Progress<'_>) -> Result<PathBuf, String> {
    let binary = dir.join(ENTRY);
    if binary.is_file() {
        return Ok(binary);
    }

    let hash = Sha256Hash::parse(SHA256).map_err(|why| format!("pinned hash: {why}"))?;
    let source = Source::new(url(), hash).map_err(describe)?;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;

    let archive = download::fetch_named(&source, dir, ASSET, progress).map_err(describe)?;
    let unpacked = unzip_interpreter(&archive, dir);
    // The archive is 39 MB and has done its job either way.
    let _ = std::fs::remove_file(&archive);
    unpacked
}

/// Pull the one entry out, make it executable, and put it in place atomically.
///
/// Atomic because the check that decides whether to download is "is there a
/// file at this path": a half-written one left by a crash mid-extract would be
/// treated as an interpreter for ever after, and would fail as
/// `Exec format error` somewhere with no relationship to the cause.
fn unzip_interpreter(archive: &Path, dir: &Path) -> Result<PathBuf, String> {
    use std::io::Read;

    let file = std::fs::File::open(archive).map_err(|e| format!("{}: {e}", archive.display()))?;
    let mut zip = zip::ZipArchive::new(file).map_err(|e| format!("not a usable archive: {e}"))?;
    let mut entry = zip.by_name(ENTRY).map_err(|_| format!("the archive has no {ENTRY:?} in it"))?;

    let mut bytes = Vec::with_capacity(entry.size() as usize);
    entry.read_to_end(&mut bytes).map_err(|e| format!("reading {ENTRY}: {e}"))?;

    let temporary = dir.join("deno.partial");
    std::fs::write(&temporary, &bytes).map_err(|e| format!("{}: {e}", temporary.display()))?;
    executable(&temporary)?;

    let binary = dir.join(ENTRY);
    std::fs::rename(&temporary, &binary).map_err(|e| format!("{}: {e}", binary.display()))?;
    Ok(binary)
}

fn executable(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?.permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(path, perms).map_err(|e| format!("{}: {e}", path.display()))
}

/// A `Refusal` in the words a person reads, since this one reaches Settings.
fn describe(refusal: Refusal) -> String {
    refusal.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// **The pinned version and the install path must name the same release.**
    /// They live in different crates that do not depend on each other, which is
    /// exactly the arrangement where two constants drift apart and the symptom
    /// is a download that installs somewhere nothing looks.
    #[test]
    fn the_pinned_version_matches_the_path_the_sandbox_looks_in() {
        assert_eq!(VERSION, cordial_plugins::sandbox::MANAGED_DENO_VERSION);
    }

    /// The URL is built from the pinned version, over https, and names the
    /// The host's own Linux build. Checked because a typo here is a 404 a
    /// user meets. `ASSET` rather than a literal, so this holds on both
    /// x86-64 and aarch64.
    #[test]
    fn the_url_is_the_pinned_release_over_https() {
        let u = url();
        assert!(u.starts_with("https://"), "{u}");
        assert!(u.contains(&format!("/v{VERSION}/")), "{u}");
        assert!(u.ends_with(ASSET), "{u}");
    }

    /// The pinned hash parses as a SHA-256. A malformed constant would
    /// otherwise fail only at the end of a 39 MB download.
    #[test]
    fn the_pinned_hash_is_a_sha256() {
        Sha256Hash::parse(SHA256).expect("the pinned hash must parse");
    }

    /// An interpreter already in place is success and costs no network.
    #[test]
    fn an_existing_interpreter_is_not_downloaded_again() {
        let dir = std::env::temp_dir().join(format!("cordial-deno-present-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("deno"), b"not really deno").unwrap();

        let mut noop: Box<dyn FnMut(u64, Option<u64>)> = Box::new(|_, _| {});
        let got = install(&dir, &mut *noop).expect("an installed interpreter is success");
        assert_eq!(got, dir.join("deno"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// **A half-written interpreter must never be left at the final name.**
    /// The presence check is "is there a file here", so a torn extract would be
    /// mistaken for an interpreter for ever and fail as `Exec format error`
    /// somewhere unrelated. This drives the extract against an archive with no
    /// `deno` in it -- the failure closest to a torn write that a test can
    /// arrange without a crash -- and asserts nothing was left behind.
    #[test]
    fn a_failed_extract_leaves_no_interpreter() {
        let dir = std::env::temp_dir().join(format!("cordial-deno-torn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let archive = dir.join("empty.zip");
        {
            let f = std::fs::File::create(&archive).unwrap();
            let mut w = zip::ZipWriter::new(f);
            w.start_file::<_, ()>("something-else", zip::write::SimpleFileOptions::default()).unwrap();
            w.finish().unwrap();
        }

        let err = unzip_interpreter(&archive, &dir).expect_err("no deno entry means no install");
        assert!(err.contains("deno"), "{err}");
        assert!(!dir.join("deno").is_file(), "nothing may be left at the final name");
        assert!(!dir.join("deno.partial").is_file(), "and no partial either");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The whole thing, against Deno's real release. Ignored by default
    /// because it moves 39 MB; run with `--ignored` when the pin changes.
    ///
    /// This is the control the unit tests above cannot be: they check the URL
    /// is well formed and the hash parses, and neither would notice a pin that
    /// 404s or an archive whose layout moved.
    #[test]
    #[ignore = "downloads 39 MB from Deno's release; run with --ignored"]
    fn the_pinned_release_really_downloads_and_runs() {
        let dir = std::env::temp_dir().join(format!("cordial-deno-live-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let mut seen: u64 = 0;
        let mut progress: Box<dyn FnMut(u64, Option<u64>)> = Box::new(|done, _| seen = seen.max(done));
        let binary = install(&dir, &mut *progress).expect("the pinned release must install");

        assert!(binary.is_file(), "no interpreter at {}", binary.display());
        assert!(!dir.join(ASSET).exists(), "the archive should be cleaned up");

        let out = std::process::Command::new(&binary)
            .arg("--version")
            .output()
            .expect("the extracted interpreter must be executable");
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(text.contains(VERSION), "got: {text}");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// This printed the enum's `Debug` form, so a download that failed its
    /// checksum told Settings `HashMismatch { url: "...", ... }`.
    #[test]
    fn a_refusal_reaches_settings_as_a_sentence() {
        let url = "https://example.invalid/deno.zip".to_string();
        let refusals = [
            Refusal::HashMismatch { url: url.clone(), expected: "aa".into(), actual: "bb".into() },
            Refusal::TooLarge { url: url.clone(), limit: 1 },
            Refusal::NotHttps(url),
            Refusal::Io { path: "/x".into(), why: "No space left on device".into() },
        ];
        for refusal in refusals {
            let debug = format!("{refusal:?}");
            let shown = describe(refusal);
            assert!(shown.contains(' ') && !shown.contains('{') && shown != debug, "{shown}");
        }
    }
}
