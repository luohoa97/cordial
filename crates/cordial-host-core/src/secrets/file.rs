use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// Write a file in a profile at `0600`, atomically. A truncate-and-write that
/// was interrupted would leave half a cookie, which still parses and then fails
/// authentication. The mode is set before anything is written, so a live session
/// is never readable by others. Everything this module writes goes through here.
pub(super) fn write_private(dir: &Path, name: &str, body: impl AsRef<[u8]>) -> std::io::Result<()> {
    let final_path = dir.join(name);
    let tmp = dir.join(format!("{name}.new"));

    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    // `mode` only applies when the call creates the file, so a leftover temp
    // from an interrupted run would keep whatever mode it had.
    f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    f.write_all(body.as_ref())?;
    f.sync_all()?;
    drop(f);

    std::fs::rename(&tmp, &final_path)
}

/// A file that is there and cannot be read is said, as it is otherwise a sign-out
/// with no reason. In fixed words, for log reports (ADR-101).
pub(super) fn read_file(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .inspect_err(|e| {
            if e.kind() != std::io::ErrorKind::NotFound {
                let why = crate::cause::of(&e.to_string());
                tracing::warn!(target: "secrets", "a saved session file could not be read ({why})");
            }
        })
        .ok()
}

pub(super) enum BoundedRead {
    Present(Vec<u8>),
    Unavailable,
    TooLarge,
}

pub(super) fn read_bounded(path: &Path, max_bytes: usize) -> BoundedRead {
    use std::io::Read as _;

    let Ok(file) = std::fs::File::open(path) else {
        return BoundedRead::Unavailable;
    };
    let mut bytes = Vec::new();
    let limit = u64::try_from(max_bytes).unwrap_or(u64::MAX);
    if file.take(limit.saturating_add(1)).read_to_end(&mut bytes).is_err() {
        return BoundedRead::Unavailable;
    }
    if bytes.len() > max_bytes {
        BoundedRead::TooLarge
    } else if std::str::from_utf8(&bytes).is_err() {
        BoundedRead::Unavailable
    } else {
        BoundedRead::Present(bytes)
    }
}

/// Overwrite a file's bytes, then unlink it, because `remove_file` alone leaves
/// a live session token in unallocated blocks. A floor, not a guarantee: a
/// copy-on-write filesystem may leave the originals, and snapshots, remapped SSD
/// blocks and backups are out of reach.
pub(super) fn shred(path: &Path) -> std::io::Result<()> {
    let len = std::fs::metadata(path)?.len();
    {
        let mut f = std::fs::OpenOptions::new().write(true).open(path)?;
        let zeros = [0u8; 4096];
        let mut left = len;
        while left > 0 {
            let n = std::cmp::min(left, zeros.len() as u64) as usize;
            f.write_all(&zeros[..n])?;
            left -= n as u64;
        }
        f.sync_all()?;
    }
    std::fs::remove_file(path)
}
