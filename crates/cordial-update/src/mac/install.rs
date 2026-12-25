//! Fetch, unpack, verify and keep one macOS Player build.
//!
//! Nothing reaches the build directory until the main executable's pages hash as recorded **and**
//! its signature chains to Apple's root for Roblox's team ([`super::codesign::verify_slice`]), so
//! [`installed_app`] can trust the marker written last.
//!
//! "Verified" covers the main executable only. Nested apps and dylibs are not checked (ADR-066),
//! so tampering outside `Contents/MacOS/RobloxPlayer` would pass, and only TLS to Roblox's own
//! hosts stands between that and a user.

use super::chain::Trust;
use super::codesign::{self, Report, VerifyError};
use super::extract::{self, ExtractError};
use super::{archive_url, fetch, ClientVersion};
use crate::provider::Cancel;
use crate::Unreachable;
use std::path::{Path, PathBuf};

/// Where the Player's executable is inside its bundle. Fixed, not read from
/// `Info.plist`: a different name is a different build layout and should fail
/// loudly rather than be followed.
const EXECUTABLE: &str = "Contents/MacOS/RobloxPlayer";
const APP_NAME: &str = "RobloxPlayer.app";
/// Roblox's own updater, relative to the bundle.
const UPDATER: &str = "Contents/MacOS/RobloxPlayerInstaller.app";
const MARKER: &str = "verified";
/// Beside [`MARKER`] in a build an automatic update downloaded.
const AUTOMATIC: &str = "automatic";
const CPU_X86_64: u32 = 0x0100_0007;
const CPU_ARM64: u32 = 0x0100_000c;

#[derive(Debug)]
pub enum InstallError {
    /// Not a `version-<hex>` key; never joined to a path.
    BadUpload,
    Fetch(Unreachable),
    Unpack(ExtractError),
    NoExecutable,
    Verify(VerifyError),
    Io(std::io::Error),
}

impl std::fmt::Display for InstallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            InstallError::BadUpload => write!(f, "the build key is not a version-<hex> name"),
            InstallError::Fetch(e) => write!(f, "download failed: {e}"),
            InstallError::Unpack(e) => write!(f, "the archive could not be unpacked: {e}"),
            InstallError::NoExecutable => write!(f, "the bundle has no {EXECUTABLE}"),
            InstallError::Verify(e) => write!(f, "the client's signature was refused: {e}"),
            InstallError::Io(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for InstallError {}

impl From<std::io::Error> for InstallError {
    fn from(e: std::io::Error) -> Self {
        InstallError::Io(e)
    }
}

#[derive(Debug)]
pub struct Installed {
    pub upload: String,
    pub app: PathBuf,
    pub report: Report,
}

fn build_dir(root: &Path, upload: &str) -> Result<PathBuf, InstallError> {
    archive_url(upload).ok_or(InstallError::BadUpload)?;
    Ok(root.join(upload))
}

/// The kept bundle for `upload`, if a build that passed verification is there.
pub fn installed_app(root: &Path, upload: &str) -> Option<PathBuf> {
    let dir = build_dir(root, upload).ok()?;
    (dir.join(MARKER).is_file() && dir.join(APP_NAME).join(EXECUTABLE).is_file()).then(|| dir.join(APP_NAME))
}

/// Marks the kept build `app` belongs to as in use until every copy of the returned file is
/// closed. Hand one to the client: with nothing to stage it runs out of this directory, which
/// [`remove`] would delete under it.
///
/// The directory itself is locked, because a lock file made in it would change the mtime [`kept`]
/// sorts by. A bare file and not [`crate::store::Held`], whose unlock on drop would release the
/// client's copy too.
pub fn hold_in_use(app: &Path) -> std::io::Result<std::fs::File> {
    let dir = std::fs::File::open(app.parent().unwrap_or(app))?;
    rustix::fs::flock(&dir, rustix::fs::FlockOperation::NonBlockingLockShared)?;
    Ok(dir)
}

/// The other side of [`hold_in_use`]: succeeds only when no client holds the
/// build in `dir`, and keeps one from starting while the answer is held.
fn claim_unused(dir: &Path) -> std::io::Result<std::fs::File> {
    let lock = std::fs::File::open(dir)?;
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::NonBlockingLockExclusive).map_err(|e| match e {
        rustix::io::Errno::WOULDBLOCK => {
            std::io::Error::new(std::io::ErrorKind::WouldBlock, "It is running in a client. Close it first.")
        }
        e => e.into(),
    })?;
    Ok(lock)
}

/// Deletes one kept build. Refuses a name that is not a valid upload key, so a
/// crafted id cannot point this outside `root`, and a build a client is running.
pub fn remove(root: &Path, upload: &str) -> std::io::Result<()> {
    let dir = build_dir(root, upload)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a kept macOS build"))?;
    let _unused = claim_unused(&dir)?;
    std::fs::remove_dir_all(dir)
}

/// Takes Roblox's own updater out of the kept bundle `app`, so that Cordial is
/// the only thing that updates it. With it there, an old client downloads the
/// new build into the profile, and the next start hands over to the updater and
/// exits. Without it the client logs "Updater not found. Skipping update" and
/// plays. Not part of what [`verify_app`] checks.
pub fn remove_updater(app: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(app.join(UPDATER)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Files `upload` as downloaded by an automatic update, then removes older
/// builds that were too, at about 300 MB each. Keeps the newest, the pinned, any
/// a client is running and one spare, as [`crate::store`] does for Android. A
/// build somebody downloaded by hand is never removed: Roblox no longer serves
/// it, so this may be the only copy.
pub fn filed_automatically(root: &Path, upload: &str, pinned: Option<&str>) {
    if let Err(e) = std::fs::write(root.join(upload).join(AUTOMATIC), "") {
        tracing::warn!(target: "update", "could not mark {upload} as an automatic download: {e}");
    }
    let kept = kept(root);
    let old = &kept[..kept.len().saturating_sub(2)];
    for upload in old.iter().filter(|k| Some(k.as_str()) != pinned && root.join(k).join(AUTOMATIC).is_file()) {
        match remove(root, upload) {
            Ok(()) => tracing::info!(target: "update", "removed the old macOS build {upload}"),
            Err(e) => tracing::info!(target: "update", "the old macOS build {upload} stays: {e}"),
        }
    }
}

/// Every upload key kept under `root`, newest filed last. Lists only builds with
/// a marker, so a half-moved build never shows as installed.
pub fn kept(root: &Path) -> Vec<String> {
    let mut out: Vec<String> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| installed_app(root, n).is_some())
        .collect();
    // By filing time, oldest first, because the keys (version and hash text) do not sort by age.
    // Name breaks a tie, and an unreadable time sorts first.
    out.sort_by_key(|n| (std::fs::metadata(root.join(n)).and_then(|m| m.modified()).ok(), n.clone()));
    out
}

/// The build Play should run: `pinned` if it is kept, else the newest kept.
/// A pin whose build was deleted by hand falls back rather than refusing, since
/// the only thing left to refuse over is a file nobody can restore from here.
pub fn playable(root: &Path, pinned: Option<&str>) -> Option<String> {
    let kept = kept(root);
    pinned.filter(|p| kept.iter().any(|k| k == p)).map(str::to_string).or_else(|| kept.last().cloned())
}

fn verify_app(app: &Path, trust: &Trust<'_>) -> Result<Report, InstallError> {
    let exe = app.join(EXECUTABLE);
    let bytes = std::fs::read(&exe).map_err(|_| InstallError::NoExecutable)?;
    let slice = codesign::slice_for(&bytes, CPU_X86_64)
        .or_else(|_| codesign::slice_for(&bytes, CPU_ARM64))
        .map_err(|e| InstallError::Verify(VerifyError::Layout(e)))?;
    codesign::verify_slice(slice, trust).map_err(InstallError::Verify)
}

/// Unpack `zip`, verify it against `trust`, and keep it as `upload`.
pub(crate) fn install_archive(
    root: &Path,
    upload: &str,
    zip: &Path,
    trust: &Trust<'_>,
) -> Result<Installed, InstallError> {
    let dest = build_dir(root, upload)?;
    // First, because the way out below takes the marker away, and a build that a
    // client started on during the download has to stay listed.
    let _unused = if dest.exists() { Some(claim_unused(&dest)?) } else { None };
    let staging = root.join(format!(".staging-{upload}"));
    let _ = std::fs::remove_dir_all(&staging);
    let result = (|| {
        let unpacked = extract::extract_app(zip, &staging).map_err(InstallError::Unpack)?;
        let report = verify_app(&unpacked, trust)?;
        if dest.exists() {
            std::fs::remove_dir_all(&dest)?;
        }
        std::fs::create_dir_all(&dest)?;
        let app = dest.join(APP_NAME);
        std::fs::rename(&unpacked, &app)?;
        std::fs::write(
            dest.join(MARKER),
            format!("{}\n{}\n", report.identifier, report.team_id.clone().unwrap_or_default()),
        )?;
        Ok(Installed { upload: upload.to_string(), app, report })
    })();
    let _ = std::fs::remove_dir_all(&staging);
    if result.is_err() {
        // A build that failed verification must not be left looking installed.
        let _ = std::fs::remove_file(dest.join(MARKER));
    }
    result
}

/// Download `version`, verify it as Roblox's and keep it under `root`. A kept build is returned
/// without a download unless its executable no longer passes, or Download could only repeat the
/// refusal.
pub fn install_player(
    root: &Path,
    version: &ClientVersion,
    cancel: &Cancel,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Installed, InstallError> {
    build_dir(root, &version.upload)?;
    // Two downloads of one build write one `.partial` and unpack into one
    // staging directory. Taken before the look at what is kept, so the second
    // does not fetch again what the first has just finished.
    let _lock = crate::provider::exclusive(
        &root.join(".downloading"),
        "another Cordial window is already downloading a macOS build. Wait for it to finish.",
    )
    .map_err(InstallError::Fetch)?;
    if let Some(app) = installed_app(root, &version.upload) {
        match verify_app(&app, &Trust::ROBLOX) {
            Ok(report) => return Ok(Installed { upload: version.upload.clone(), app, report }),
            Err(why) => {
                // Asked before 166 MB that could not replace it.
                drop(claim_unused(&root.join(&version.upload))?);
                tracing::warn!(target: "update", "the kept macOS build {} is damaged, downloading it again: {why}", version.upload);
            }
        }
    }
    let downloads = root.join(".downloads");
    let zip = fetch::fetch_archive(version, &downloads, cancel, progress).map_err(InstallError::Fetch)?;
    let installed = install_archive(root, &version.upload, &zip, &Trust::ROBLOX);
    // The archive is 166 MB and served again on demand. A failed one goes too,
    // because resuming a partial of a bad file would only repeat the failure.
    let _ = std::fs::remove_file(&zip);
    installed
}

#[cfg(test)]
mod tests;
