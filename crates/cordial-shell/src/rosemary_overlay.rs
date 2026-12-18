//! The user's asset overlay, laid over a copy of the macOS client's bundle.
//!
//! Android's overlay (ADR-010) is consulted by Cordial's own asset lookups. The
//! macOS client looks files up itself, in the bundle it was started from
//! (`setAssetFolder <bundle>/Contents/Resources/content` in its log), so the
//! overlay is applied by starting it from a second bundle: every file of the
//! real one hard-linked (a copy where the filesystem refuses), with the
//! overlay's files written over `content/` and `ExtraContent/`. The real bundle
//! is never touched, and removing the overlay restores the original on the next
//! launch because the staged bundle is rebuilt each time.
//!
//! The overlay's layout is the one Android's `assets/` has, and the macOS
//! `Resources/` has the same `content/` and `ExtraContent/` directories. Other
//! top-level entries (Android's `android/`) have no macOS counterpart and are
//! ignored.
//!
//! Only the user's own overlay directory is applied. A plugin's overlay is
//! registered after the game has started, which is too late for a bundle that
//! the engine reads at startup, so plugin overlays are not applied under
//! Rosemary.
//!
//! INFERRED: that the engine uses an overlaid file in place of the original.
//! What is measured is the folder it was told to read, which the log names.

use std::path::{Component, Path, PathBuf};

/// Directories under the overlay that map onto `Contents/Resources/`.
const MAPPED: [&str; 2] = ["content", "ExtraContent"];

/// The user's overlay root: `CORDIAL_OVERLAY`, else `<config>/cordial/overlay`.
pub fn user_root() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("CORDIAL_OVERLAY") {
        return Some(PathBuf::from(p));
    }
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("cordial").join("overlay"))
}

/// Whether the overlay has anything that would land in the bundle.
pub fn has_files(root: &Path) -> bool {
    MAPPED.iter().any(|d| first_file(&root.join(d)).is_some())
}

fn first_file(dir: &Path) -> Option<PathBuf> {
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let ft = entry.file_type().ok()?;
        if ft.is_file() {
            return Some(entry.path());
        }
        if ft.is_dir() {
            if let Some(p) = first_file(&entry.path()) {
                return Some(p);
            }
        }
    }
    None
}

/// Build the staged bundle under `<profile>/rosemary/bundle` and return its path,
/// or `None` when there is no overlay to apply.
pub fn stage(app: &Path, profile_dir: &Path, root: &Path) -> Result<Option<PathBuf>, String> {
    if !has_files(root) {
        return Ok(None);
    }
    let name = app.file_name().ok_or("the bundle has no name")?;
    let parent = profile_dir.join("rosemary").join("bundle");
    let staged = parent.join(name);
    if parent.exists() {
        std::fs::remove_dir_all(&parent).map_err(|e| format!("could not clear {}: {e}", parent.display()))?;
    }
    mirror(app, &staged)?;
    let resources = staged.join("Contents").join("Resources");
    let mut laid = 0usize;
    for dir in MAPPED {
        laid += lay(&root.join(dir), &resources.join(dir), &resources.join(dir))?;
    }
    println!("  shell: {laid} overlay file(s) laid over a staged copy of the macOS bundle");
    Ok(Some(staged))
}

fn mirror(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| format!("{}: {e}", to.display()))?;
    for entry in std::fs::read_dir(from).map_err(|e| format!("{}: {e}", from.display()))?.flatten() {
        let src = entry.path();
        let dst = to.join(entry.file_name());
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        if ft.is_symlink() {
            let target = std::fs::read_link(&src).map_err(|e| format!("{}: {e}", src.display()))?;
            std::os::unix::fs::symlink(target, &dst).map_err(|e| format!("{}: {e}", dst.display()))?;
        } else if ft.is_dir() {
            mirror(&src, &dst)?;
        } else if std::fs::hard_link(&src, &dst).is_err() {
            std::fs::copy(&src, &dst).map_err(|e| format!("{}: {e}", src.display()))?;
        }
    }
    Ok(())
}

/// Copy the overlay's files over the staged ones. The staged file is a hard link
/// to the original, so it is removed first: writing through it would change the
/// real bundle.
fn lay(from: &Path, to: &Path, fence: &Path) -> Result<usize, String> {
    let Ok(read) = std::fs::read_dir(from) else { return Ok(0) };
    let mut n = 0;
    for entry in read.flatten() {
        let name = entry.file_name();
        if Path::new(&name).components().any(|c| !matches!(c, Component::Normal(_))) {
            continue;
        }
        let src = entry.path();
        let dst = to.join(&name);
        let ft = entry.file_type().map_err(|e| e.to_string())?;
        // A symlink in the overlay could point outside it; it is skipped, as
        // ADR-010 requires of the Android side.
        if ft.is_symlink() {
            continue;
        }
        if !dst.starts_with(fence) {
            continue;
        }
        if ft.is_dir() {
            std::fs::create_dir_all(&dst).map_err(|e| format!("{}: {e}", dst.display()))?;
            n += lay(&src, &dst, fence)?;
        } else if ft.is_file() {
            let _ = std::fs::remove_file(&dst);
            std::fs::copy(&src, &dst).map_err(|e| format!("{}: {e}", src.display()))?;
            n += 1;
        }
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn tree(root: &Path) -> (PathBuf, PathBuf, PathBuf) {
        let _ = fs::remove_dir_all(root);
        let app = root.join("R.app");
        fs::create_dir_all(app.join("Contents/Resources/content/fonts")).unwrap();
        fs::write(app.join("Contents/Resources/content/fonts/a.ttf"), "original").unwrap();
        fs::write(app.join("Contents/Resources/content/keep.txt"), "keep").unwrap();
        let overlay = root.join("overlay");
        fs::create_dir_all(overlay.join("content/fonts")).unwrap();
        fs::write(overlay.join("content/fonts/a.ttf"), "replaced").unwrap();
        fs::create_dir_all(overlay.join("android/textures")).unwrap();
        fs::write(overlay.join("android/textures/x.png"), "no").unwrap();
        let profile = root.join("profile");
        fs::create_dir_all(&profile).unwrap();
        (app, overlay, profile)
    }

    #[test]
    fn an_overlay_file_replaces_the_staged_copy_and_never_the_original() {
        let root = std::env::temp_dir().join(format!("cordial-overlay-{}", std::process::id()));
        let (app, overlay, profile) = tree(&root);
        let staged = stage(&app, &profile, &overlay).unwrap().unwrap();
        let fonts = |b: &Path| fs::read_to_string(b.join("Contents/Resources/content/fonts/a.ttf")).unwrap();
        assert_eq!(fonts(&staged), "replaced");
        assert_eq!(fonts(&app), "original", "the real bundle was written through a hard link");
        assert_eq!(fs::read_to_string(staged.join("Contents/Resources/content/keep.txt")).unwrap(), "keep");
        assert!(!staged.join("Contents/Resources/android").exists());
        let _ = fs::remove_dir_all(&root);
    }

    #[test]
    fn no_overlay_means_the_real_bundle_is_used() {
        let root = std::env::temp_dir().join(format!("cordial-overlay-none-{}", std::process::id()));
        let (app, overlay, profile) = tree(&root);
        fs::remove_dir_all(overlay.join("content")).unwrap();
        assert!(stage(&app, &profile, &overlay).unwrap().is_none());
        let _ = fs::remove_dir_all(&root);
    }
}
