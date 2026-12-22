use std::io::Write as _;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// Write a file in a profile at `0600`, atomically.
///
/// Temp file plus rename: an interrupted truncate-and-write would leave half a
/// cookie, which still parses as one and fails authentication on the next
/// launch. The mode is set on the temp file *before* anything is written to
/// it, so there is no `0644` window with a live session in it.
///
/// **One writer, for both stores and both kinds**, so the mode and the rename
/// cannot drift. It is the only thing in Cordial that writes a session to
/// disk.
pub(super) fn write_private(dir: &Path, name: &str, body: &str) -> std::io::Result<()> {
    let final_path = dir.join(name);
    let tmp = dir.join(format!("{name}.new"));

    let mut f = std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&tmp)?;
    // `mode` only applies when the call creates the file, so a leftover temp
    // from an interrupted run would keep whatever mode it had.
    f.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    f.write_all(body.as_bytes())?;
    f.sync_all()?;
    drop(f);

    std::fs::rename(&tmp, &final_path)
}

pub(super) fn read_file(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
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

/// Overwrite a file's bytes, then unlink it, because `remove_file` alone
/// leaves a live session token in unallocated blocks.
///
/// **A floor, not a guarantee**: a copy-on-write filesystem (btrfs) may write
/// new blocks and leave the originals, and no overwrite touches snapshots,
/// remapped SSD blocks or backups. Changing the password is still the honest
/// advice if the file was ever somewhere it should not have been.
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
