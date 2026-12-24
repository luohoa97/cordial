//! Fetch, unpack, verify and keep one macOS Player build.
//!
//! The order is the point: nothing reaches the build directory until the main
//! executable's pages hash as recorded *and* its signature chains to Apple's
//! root for Roblox's team ([`super::codesign::verify_slice`]). What is kept
//! under `<root>/<upload>/` is therefore only ever a build that passed, and
//! [`installed_app`] can say so from the marker it writes last.
//!
//! **Scope of "verified".** The main executable only. The nested apps and
//! dylibs in the bundle are not checked here (ADR-066), so a bundle that was
//! tampered with outside `Contents/MacOS/RobloxPlayer` would pass. The download
//! is TLS to Roblox's own hosts, which is what stands between that and a user.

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
const MARKER: &str = "verified";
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

/// Deletes one kept build. Refuses a name that is not a valid upload key, so a
/// crafted id cannot point this outside `root`.
pub fn remove(root: &Path, upload: &str) -> std::io::Result<()> {
    let dir = build_dir(root, upload)
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "not a kept macOS build"))?;
    std::fs::remove_dir_all(dir)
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
    // By when each build was filed, oldest first, because the keys are version
    // and hash text and do not sort by age: with two kept, the name sort could
    // call the older one the newest. Name breaks a tie, and a build whose time
    // cannot be read sorts first.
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
    let staging = root.join(format!(".staging-{upload}"));
    let _ = std::fs::remove_dir_all(&staging);
    let result = (|| {
        let unpacked = extract::extract_app(zip, &staging).map_err(InstallError::Unpack)?;
        let report = verify_app(&unpacked, trust)?;
        let _ = std::fs::remove_dir_all(&dest);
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

/// Download `version`, verify it as Roblox's, and keep it under `root`. A build
/// that is already kept is returned without a download.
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
        let report = verify_app(&app, &Trust::ROBLOX)?;
        return Ok(Installed { upload: version.upload.clone(), app, report });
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
