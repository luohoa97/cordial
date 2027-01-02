//! Replacing the AppImage Cordial runs from with a newer release, when the user asks
//! ([ADR-111](../../../docs/adr/ADR-111-an-appimage-replaces-itself-on-request.md)).
//!
//! The new file is downloaded beside the old one under a hidden name, checked against a list that
//! [`crate::sigstore`] says this repository's release workflow signed at that version's tag, and
//! renamed over the old one. Every failure before the rename leaves the old file as it was, and a
//! Cordial that is running keeps the old file open until it exits.

use crate::provider::{free_bytes, Cancel};
use crate::rosemary::{asset_url, check_elf, hash_file, parse_sums, Arch, Net, Version, MAX_SMALL};
use crate::sigstore::{self, Signer};
use crate::store::Held;
use crate::{Sha256Hash, Unreachable};
use std::fs::{File, Metadata, OpenOptions, Permissions};
use std::io::ErrorKind;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

const REPO: &str = "luohoa97/cordial";
/// `gh api repos/luohoa97/cordial --jq .id`
const REPO_ID: &str = "1318877553";
const WORKFLOW: &str = "https://github.com/luohoa97/cordial/.github/workflows/attach-to-release.yml";
/// Releases are under 90 MB.
const MAX_APPIMAGE: u64 = 512 * 1024 * 1024;

/// Why the AppImage is still the old one.
#[derive(Debug)]
pub enum Failure {
    Cancelled,
    /// It is not the file Cordial was started from: moved, renamed, deleted or already replaced.
    Moved,
    /// The folder or the file cannot be written, or belongs to somebody else.
    NotWritable(String),
    NoSpace,
    /// Another Cordial is replacing it.
    Busy,
    Net(Unreachable),
    /// The release is ours and has no AppImage for this machine. A release's files are attached in
    /// two goes, the AppImage in the second (ADR-105).
    NotYet,
    /// What arrived is not what this project's release workflow signed for this version.
    Refused(String),
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Failure::Cancelled => f.write_str("stopped"),
            Failure::Moved => f.write_str("the AppImage was moved or replaced after Cordial started"),
            Failure::NotWritable(why) => write!(f, "the AppImage cannot be replaced where it is: {why}"),
            Failure::NoSpace => f.write_str("not enough free space beside the AppImage"),
            Failure::Busy => f.write_str("another Cordial is updating this AppImage"),
            Failure::Net(why) => write!(f, "{why}"),
            Failure::NotYet => f.write_str("the release has no AppImage for this machine, or not yet"),
            Failure::Refused(why) => write!(f, "the download was refused: {why}"),
        }
    }
}

impl From<Unreachable> for Failure {
    fn from(e: Unreachable) -> Self {
        match e {
            Unreachable::Cancelled => Failure::Cancelled,
            e => Failure::Net(e),
        }
    }
}

/// The AppImage this process runs from, as it was when this was made. Make it early: a file moved
/// before then is not noticed.
#[derive(Debug, Clone)]
pub struct Running {
    path: PathBuf,
    file: (u64, u64),
}

fn identity(file: &Metadata) -> (u64, u64) {
    (file.dev(), file.ino())
}

impl Running {
    pub fn find() -> Option<Running> {
        let var = |name| std::env::var_os(name).map(PathBuf::from);
        Running::of(&var("APPIMAGE")?, &var("APPDIR")?, &std::env::current_exe().ok()?, Arch::host()?)
    }

    /// Both variables are inherited, so a packaged Cordial started from some other program's
    /// AppImage has that program's. `exe` being inside `appdir` is what makes them this one's.
    fn of(appimage: &Path, appdir: &Path, exe: &Path, arch: Arch) -> Option<Running> {
        let appdir = appdir.canonicalize().ok()?;
        if appdir.parent().is_none() || !exe.starts_with(appdir) {
            return None;
        }
        // Through a symlink, so that the file is replaced and not the link.
        let path = appimage.canonicalize().ok()?;
        check_elf(&path, arch).ok()?;
        let file = identity(&path.metadata().ok()?);
        Some(Running { path, file })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Where the new file is until it is checked. Hidden, and never executable.
    fn stage(&self) -> PathBuf {
        let mut name = std::ffi::OsString::from(".");
        name.push(self.path.file_name().unwrap_or_default());
        name.push(".cordial-update");
        self.path.with_file_name(name)
    }

    /// The AppImage, held so that no other Cordial replaces it. The lock is on the file itself:
    /// whoever waits for it then finds another file at the path.
    fn hold(&self) -> Result<Held, Failure> {
        let held = Held(File::open(&self.path).map_err(|_| Failure::Moved)?);
        match held.0.try_lock() {
            Ok(()) => {}
            Err(std::fs::TryLockError::WouldBlock) => return Err(Failure::Busy),
            Err(std::fs::TryLockError::Error(e)) => return Err(Failure::NotWritable(e.to_string())),
        }
        self.check_unmoved()?;
        Ok(held)
    }

    fn check_unmoved(&self) -> Result<(), Failure> {
        let now = self.path.symlink_metadata().map_err(|_| Failure::Moved)?;
        if identity(&now) == self.file {
            Ok(())
        } else {
            Err(Failure::Moved)
        }
    }

    /// Delete what an update that was killed left behind.
    pub fn clean(&self) {
        if let Ok(_held) = self.hold() {
            let _ = std::fs::remove_file(self.stage());
        }
    }

    /// Put release `to` in this file's place. `from` is the running version. Blocking.
    pub fn update(
        &self,
        from: &str,
        to: &str,
        net: &dyn Net,
        cancel: &Cancel,
        progress: &mut dyn FnMut(u64, Option<u64>),
    ) -> Result<(), Failure> {
        let arch = Arch::host().ok_or_else(|| Failure::Refused("no release is for this architecture".into()))?;
        // `to` becomes part of an address, so it is parsed even where the order is not in doubt.
        match (Version::parse(from), Version::parse(to)) {
            (Some(from), Some(to)) if to > from => {}
            _ => return Err(Failure::Refused(format!("{to:?} is not newer than {from:?}"))),
        }
        let name = format!("Cordial-{to}-{}.AppImage", arch.name());
        let tag = format!("v{to}");
        self.replace(&asset_url(REPO, &tag, &name), arch, net, cancel, progress, || signed_digest(net, &tag, &name))
    }

    fn replace(
        &self,
        url: &str,
        arch: Arch,
        net: &dyn Net,
        cancel: &Cancel,
        progress: &mut dyn FnMut(u64, Option<u64>),
        expected: impl FnOnce() -> Result<Sha256Hash, Failure>,
    ) -> Result<(), Failure> {
        let held = self.hold()?;
        let old = held.0.metadata().map_err(|e| Failure::NotWritable(e.to_string()))?;
        // A folder can be writable where the file is not, and a rename would not ask the file.
        rustix::fs::access(&self.path, rustix::fs::Access::WRITE_OK)
            .map_err(|e| Failure::NotWritable(e.to_string()))?;
        let stage = Stage::new(self.stage())?;
        if stage.file.metadata().is_ok_and(|new| new.uid() != old.uid()) {
            return Err(Failure::NotWritable("the file belongs to another user".into()));
        }
        let folder = self.path.parent().unwrap_or(Path::new("/"));
        // The new one is about as large as the old one.
        if free_bytes(folder).is_some_and(|free| free < old.len()) {
            return Err(Failure::NoSpace);
        }

        let expected = expected()?;
        cancel.check()?;
        if let Err(e) = net.download(url, &stage.path, MAX_APPIMAGE, cancel, progress) {
            // The client reports a failed write as it does a failed read. Asked before the
            // partial file goes.
            return Err(match free_bytes(folder) {
                Some(free) if free < 1024 * 1024 && !cancel.stopped() => Failure::NoSpace,
                _ => e.into(),
            });
        }
        let refused = |why: String| Failure::Refused(format!("{url}: {why}"));
        let actual = hash_file(&stage.path).map_err(|e| refused(e.to_string()))?;
        if actual != expected {
            return Err(refused(format!("it is {actual}, and the signed list says {expected}")));
        }
        check_elf(&stage.path, arch).map_err(refused)?;

        // On the disk before the name is, or a power cut can leave an empty file under it.
        let io = |e: std::io::Error| Failure::NotWritable(e.to_string());
        stage.file.set_permissions(Permissions::from_mode(old.mode() & 0o777)).map_err(io)?;
        stage.file.sync_all().map_err(io)?;
        cancel.check()?;
        self.check_unmoved()?;
        std::fs::rename(&stage.path, &self.path).map_err(io)?;
        let _ = File::open(folder).and_then(|folder| folder.sync_all());
        tracing::info!(target: "update", "replaced the AppImage with {url}");
        Ok(())
    }
}

/// The unchecked download. Deleted when dropped; after the rename there is nothing to delete.
struct Stage {
    path: PathBuf,
    file: File,
}

impl Stage {
    fn new(path: PathBuf) -> Result<Stage, Failure> {
        let _ = std::fs::remove_file(&path);
        match OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path) {
            Ok(file) => Ok(Stage { path, file }),
            Err(e) if e.kind() == ErrorKind::StorageFull => Err(Failure::NoSpace),
            Err(e) => Err(Failure::NotWritable(e.to_string())),
        }
    }
}

impl Drop for Stage {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// What the release at `tag` says `name` hashes to, once its list is known to be signed.
fn signed_digest(net: &dyn Net, tag: &str, name: &str) -> Result<Sha256Hash, Failure> {
    let sums = net.get_text(&asset_url(REPO, tag, "SHA256SUMS"), MAX_SMALL)?;
    let bundle = net.get_text(&asset_url(REPO, tag, "SHA256SUMS.cosign.bundle"), MAX_SMALL)?;
    // The tag is in the signature, so an older release's list cannot be passed off as this one's.
    let git_ref = format!("refs/tags/{tag}");
    let workflow = format!("{WORKFLOW}@{git_ref}");
    sigstore::verify(
        &bundle,
        sums.as_bytes(),
        &Signer { workflow: &workflow, repository_id: REPO_ID, git_ref: &git_ref },
    )
    .map_err(|why| Failure::Refused(format!("SHA256SUMS of {tag}: {why}")))?;
    let listed = parse_sums(&sums).map_err(|why| Failure::Refused(format!("SHA256SUMS of {tag}: {why}")))?;
    let mut ours = listed.iter().filter(|(_, listed)| listed == name).map(|(hash, _)| *hash);
    match (ours.next(), ours.next()) {
        (Some(hash), None) => Ok(hash),
        (None, _) => Err(Failure::NotYet),
        _ => Err(Failure::Refused(format!("SHA256SUMS of {tag} lists {name} twice"))),
    }
}

#[cfg(test)]
mod tests;
