//! Unpacking Roblox's macOS archive without letting it write outside the
//! directory it is given.
//!
//! The archive came over the network and its signature has not been checked yet
//! when it is unpacked, so the entry names are treated as hostile: absolute
//! paths, `..`, a symlink that points out of the tree and a name that passes
//! through a symlink the archive already made are refused, not normalised. A
//! `.app` may contain symlinks (framework versions), so they are created, but
//! only when their target stays inside the bundle. Roblox's own Player archive
//! had none when this was checked (2026-12-21, 2,978 files).

use std::fmt;
use std::io;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Component, Path, PathBuf};

#[derive(Debug)]
pub enum ExtractError {
    Zip(String),
    Io(io::Error),
    /// An entry that would land outside `into`, by name or by symlink target.
    Escapes(String),
    /// More than one `.app` at the top, or none.
    NoApp,
}

impl fmt::Display for ExtractError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ExtractError::Zip(e) => write!(f, "unreadable archive: {e}"),
            ExtractError::Io(e) => write!(f, "{e}"),
            ExtractError::Escapes(n) => write!(f, "archive entry {n:?} would leave the target directory"),
            ExtractError::NoApp => write!(f, "the archive does not hold exactly one .app bundle"),
        }
    }
}

impl std::error::Error for ExtractError {}

impl From<io::Error> for ExtractError {
    fn from(e: io::Error) -> Self {
        ExtractError::Io(e)
    }
}

/// A relative path with no `..`, no root and no prefix.
fn contained(p: &Path) -> bool {
    p.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

/// Whether a symlink at `link` (relative to the extraction root) pointing at
/// `target` resolves inside the root, lexically.
fn link_stays_inside(link: &Path, target: &Path) -> bool {
    if target.is_absolute() {
        return false;
    }
    let mut depth = link.parent().map_or(0, |p| p.components().count()) as i64;
    for c in target.components() {
        match c {
            Component::Normal(_) => depth += 1,
            Component::ParentDir => depth -= 1,
            Component::CurDir => {}
            _ => return false,
        }
        if depth < 0 {
            return false;
        }
    }
    true
}

/// Whether any part of `rel` under `root` is already a symlink.
///
/// [`link_stays_inside`] counts depth by name, and that is only true while
/// every directory on the way is a real one. Once the archive has made a link
/// (`A.app/d -> .`), a later name can walk through it (`A.app/d/esc -> ../..`
/// lands at `A.app/esc`, one level shallower than it counted) and a file under
/// that lands outside `into`. A real bundle stores its files under their real
/// directories and its links as links, so nothing legitimate is written through
/// one.
fn through_symlink(root: &Path, rel: &Path) -> bool {
    let mut at = root.to_path_buf();
    rel.components().any(|c| {
        at.push(c);
        at.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink())
    })
}

/// Unpack `zip` into `into` and return the path of the single `.app` at its top.
pub fn extract_app(zip: &Path, into: &Path) -> Result<PathBuf, ExtractError> {
    let mut archive = zip::ZipArchive::new(std::fs::File::open(zip)?).map_err(|e| ExtractError::Zip(e.to_string()))?;
    std::fs::create_dir_all(into)?;
    let mut apps = std::collections::BTreeSet::new();
    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| ExtractError::Zip(e.to_string()))?;
        let name = entry.name().to_string();
        let rel = PathBuf::from(&name);
        if !contained(&rel) || through_symlink(into, &rel) {
            return Err(ExtractError::Escapes(name));
        }
        if let Some(Component::Normal(top)) = rel.components().next() {
            if top.to_string_lossy().ends_with(".app") {
                apps.insert(top.to_os_string());
            }
        }
        let dest = into.join(&rel);
        let mode = entry.unix_mode().unwrap_or(0o644);
        if entry.is_dir() {
            std::fs::create_dir_all(&dest)?;
            continue;
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        if mode & 0o170000 == 0o120000 {
            let mut target = String::new();
            io::Read::read_to_string(&mut entry, &mut target)?;
            if !link_stays_inside(&rel, Path::new(&target)) {
                return Err(ExtractError::Escapes(name));
            }
            symlink(&target, &dest)?;
            continue;
        }
        let mut out = std::fs::File::create(&dest)?;
        io::copy(&mut entry, &mut out)?;
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(mode & 0o777))?;
    }
    match apps.len() {
        1 => Ok(into.join(apps.into_iter().next().expect("one"))),
        _ => Err(ExtractError::NoApp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn zip_of(entries: &[(&str, &[u8], u32)]) -> PathBuf {
        // Tests run in parallel, so each archive gets a name no other has.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let path = std::env::temp_dir().join(format!("cordial-mac-{}-{n}.zip", std::process::id()));
        let mut w = zip::ZipWriter::new(std::fs::File::create(&path).unwrap());
        for (name, data, mode) in entries {
            let o = zip::write::SimpleFileOptions::default().unix_permissions(*mode);
            // `unix_permissions` keeps only the permission bits, so a symlink
            // has to be added as one or it becomes a regular file.
            match mode & 0o170000 == 0o120000 {
                true => w.add_symlink(*name, std::str::from_utf8(data).unwrap(), o).unwrap(),
                false => {
                    w.start_file(*name, o).unwrap();
                    w.write_all(data).unwrap();
                }
            }
        }
        w.finish().unwrap();
        path
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cordial-mac-x-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn a_bundle_unpacks_with_its_executable_bit_and_returns_the_app() {
        let z = zip_of(&[
            ("RobloxPlayer.app/Contents/MacOS/RobloxPlayer", b"x", 0o100755),
            ("RobloxPlayer.app/Contents/Info.plist", b"p", 0o100644),
        ]);
        let d = scratch("ok");
        let app = extract_app(&z, &d).unwrap();
        assert_eq!(app, d.join("RobloxPlayer.app"));
        let mode = std::fs::metadata(app.join("Contents/MacOS/RobloxPlayer")).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_file(z);
    }

    #[test]
    fn a_name_that_climbs_out_is_refused_before_anything_is_written_there() {
        let z = zip_of(&[("../evil", b"x", 0o100644)]);
        let d = scratch("slip");
        assert!(matches!(extract_app(&z, &d), Err(ExtractError::Escapes(_))));
        assert!(!d.parent().unwrap().join("evil").exists());
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_file(z);
    }

    #[test]
    fn a_symlink_out_of_the_tree_is_refused_and_one_inside_is_made() {
        let z = zip_of(&[("A.app/x", b"../../etc/passwd", 0o120777)]);
        let d = scratch("ln");
        assert!(matches!(extract_app(&z, &d), Err(ExtractError::Escapes(_))));
        let _ = std::fs::remove_file(z);
        let z = zip_of(&[("A.app/Versions/Current", b"A", 0o120755)]);
        let d2 = scratch("ln2");
        extract_app(&z, &d2).unwrap();
        assert_eq!(std::fs::read_link(d2.join("A.app/Versions/Current")).unwrap(), Path::new("A"));
        for p in [d, d2] {
            let _ = std::fs::remove_dir_all(p);
        }
        let _ = std::fs::remove_file(z);
    }

    #[test]
    fn a_file_cannot_be_written_through_a_symlink_the_archive_made() {
        // Each link passes the lexical check on its own: `d` points at its own
        // directory, so `A.app/d/esc -> ../..` counts as depth 2 minus 2. On
        // disk `A.app/d` is `A.app`, the link lands at `A.app/esc`, and `../..`
        // from there is the parent of the extraction root.
        let z = zip_of(&[
            ("A.app/d", b".", 0o120755),
            ("A.app/d/esc", b"../..", 0o120755),
            ("A.app/esc/pwned", b"written outside", 0o100644),
        ]);
        let d = scratch("through-link");
        let outside = d.parent().unwrap().join("pwned");
        let _ = std::fs::remove_file(&outside);
        let result = extract_app(&z, &d);
        let escaped = outside.exists();
        let _ = std::fs::remove_file(&outside);
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_file(z);
        assert!(!escaped, "an entry was written to {}", outside.display());
        assert!(matches!(result, Err(ExtractError::Escapes(_))), "{result:?}");
    }

    #[test]
    fn an_archive_with_no_app_is_refused() {
        let z = zip_of(&[("readme.txt", b"x", 0o100644)]);
        let d = scratch("noapp");
        assert!(matches!(extract_app(&z, &d), Err(ExtractError::NoApp)));
        let _ = std::fs::remove_dir_all(&d);
        let _ = std::fs::remove_file(z);
    }
}
