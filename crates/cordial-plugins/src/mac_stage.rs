//! What Cordial writes for Roblox's macOS client before it starts: the flags
//! document the client reads, and the user's asset overlay.
//!
//! The Android runtime answers these in-process (`flags.rs`, `asset.rs`). The
//! macOS client is a separate program run by Rosemary, so the only way to reach
//! it is the files it reads itself, which is why this exists and why it writes
//! nothing else: no executable, library or resource Roblox shipped is changed.
//!
//! **The installed build is never written to.** Builds are shared by every
//! profile, so a flags file put into one would leak into the next profile's
//! launch and two launches would race. Instead a per-profile tree of hard
//! links to the build is made, and the few files that differ are *replaced*
//! (unlink, then create) so the link back to the shared copy is never written
//! through. A hard link needs the same filesystem; when it fails the launch
//! carries on with the unstaged build and says so, since copying hundreds of
//! megabytes on every Play would be a worse default.
//!
//! **INFERRED, not observed on a Mac client:** that the client reads
//! `Contents/MacOS/ClientSettings/ClientAppSettings.json` (the layout
//! Bloxstrap-style launchers use beside the executable), that it keeps honouring
//! the flags in it, and that `Contents/Resources/content` is where its loose
//! assets are read from. No macOS build could be downloaded where this was
//! written.

use crate::flag_document::{self, Kind};
use crate::{enablement, manifest};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

/// The flags document, relative to the `.app`.
pub const SETTINGS_FILE: &str = "Contents/MacOS/ClientSettings/ClientAppSettings.json";
/// Where the client's loose assets live, relative to the `.app`.
pub const CONTENT_DIR: &str = "Contents/Resources/content";
/// The first component of an overlay path that is mapped, so the overlay keeps
/// the layout of the Android one (`content/...`).
const OVERLAY_PREFIX: &str = "content";

/// One flag and the layer it came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub key: String,
    pub value: String,
    pub source: String,
}

/// Plugin layers (system plugins first, a user plugin cannot shadow one), then
/// the user's own `flags.json`, later winning. Shared with the session's
/// `resolved_flags` so a flag reads the same wherever it is asked about.
pub fn resolve_flags(profile: &Path) -> Vec<Resolved> {
    let mut out: BTreeMap<String, Resolved> = BTreeMap::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut layers: Vec<(String, PathBuf)> = Vec::new();
    for root in [manifest::system_plugin_root(), manifest::plugin_root()] {
        for plugin in manifest::discover(&root) {
            let id = plugin.manifest.id.clone();
            if !seen.insert(id.clone()) || !enablement::is_enabled(profile, &id) {
                continue;
            }
            layers.push((format!("plugin:{id}"), plugin.dir.join("flags.json")));
        }
    }
    layers.push(("user".into(), flag_document::path_in(profile)));
    for (source, path) in layers {
        let Ok(text) = fs::read_to_string(&path) else { continue };
        let Ok(values) = flag_document::parse(&text) else { continue };
        for (key, value) in values {
            out.insert(key.clone(), Resolved { key, value, source: source.clone() });
        }
    }
    out.into_values().collect()
}

/// The user's overlay root, the same one the Android runtime reads:
/// `CORDIAL_OVERLAY`, else `$XDG_CONFIG_HOME/cordial/overlay`.
pub fn overlay_root() -> PathBuf {
    std::env::var_os("CORDIAL_OVERLAY").map(PathBuf::from).unwrap_or_else(|| {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .unwrap_or_else(std::env::temp_dir)
            .join("cordial/overlay")
    })
}

/// The flags as the JSON the client reads: booleans and whole numbers typed,
/// everything else text, as a Bloxstrap export is.
pub fn settings_json(flags: &[Resolved]) -> String {
    let mut map = serde_json::Map::new();
    for f in flags {
        let v = match flag_document::kind_of(&f.key) {
            Kind::Bool => serde_json::Value::Bool(f.value.eq_ignore_ascii_case("true")),
            Kind::Int => f.value.parse::<i64>().map(Into::into).unwrap_or_else(|_| f.value.clone().into()),
            _ => f.value.clone().into(),
        };
        map.insert(f.key.clone(), v);
    }
    serde_json::to_string_pretty(&serde_json::Value::Object(map)).unwrap_or_else(|_| "{}".into())
}

/// Overlay files that map into the app: `(path under the overlay root, path
/// under the .app)`. Only regular files, only under `content/`, nothing with a
/// `..` or a symlink in the way. The second number is how many files were
/// skipped, so the launch can say so rather than let an overlay silently do
/// nothing.
pub fn overlay_files(root: &Path) -> (Vec<(PathBuf, PathBuf)>, usize) {
    let mut found = Vec::new();
    let mut skipped = 0;
    let mut stack = vec![PathBuf::new()];
    while let Some(rel) = stack.pop() {
        let Ok(entries) = fs::read_dir(root.join(&rel)) else { continue };
        for entry in entries.flatten() {
            let rel_path = rel.join(entry.file_name());
            let Ok(kind) = entry.file_type() else { continue };
            if kind.is_dir() {
                stack.push(rel_path);
            } else if kind.is_file() {
                let mut parts = rel_path.components();
                let mapped = match (parts.next(), parts.as_path()) {
                    (Some(Component::Normal(first)), rest)
                        if first == OVERLAY_PREFIX && !rest.as_os_str().is_empty() =>
                    {
                        Some(Path::new(CONTENT_DIR).join(rest))
                    }
                    _ => None,
                };
                match mapped {
                    Some(dest) => found.push((rel_path, dest)),
                    None => skipped += 1,
                }
            } else {
                skipped += 1;
            }
        }
    }
    found.sort();
    (found, skipped)
}

/// What [`stage`] did.
#[derive(Debug)]
pub struct Staged {
    /// The `.app` to run: the staged tree, or the original when nothing needed
    /// staging.
    pub app: PathBuf,
    pub flags: usize,
    pub overlaid: usize,
    pub overlay_skipped: usize,
}

/// Prepare the `.app` to run for `profile`. Returns the original unchanged when
/// the profile has no flags and no overlay, so a user who uses neither pays
/// nothing and runs exactly the build that was installed.
pub fn stage(app: &Path, profile: &Path, stage_root: &Path, flags: &[Resolved], overlay: &Path) -> io::Result<Staged> {
    let (files, overlay_skipped) = overlay_files(overlay);
    if flags.is_empty() && files.is_empty() {
        return Ok(Staged { app: app.to_path_buf(), flags: 0, overlaid: 0, overlay_skipped });
    }
    let name = app.file_name().ok_or_else(|| io::Error::other("the app has no name"))?;
    let dest = stage_root.join(name);
    if dest.exists() {
        fs::remove_dir_all(&dest)?;
    }
    fs::create_dir_all(stage_root)?;
    link_tree(app, &dest)?;
    if !flags.is_empty() {
        write_replacing(&dest.join(SETTINGS_FILE), settings_json(flags).as_bytes())?;
    }
    for (from, to) in &files {
        let bytes = fs::read(overlay.join(from))?;
        write_replacing(&dest.join(to), &bytes)?;
    }
    let _ = profile;
    Ok(Staged { app: dest, flags: flags.len(), overlaid: files.len(), overlay_skipped })
}

/// Unlink first, so a hard link to the shared build is replaced and never
/// written through.
fn write_replacing(path: &Path, bytes: &[u8]) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    match fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    fs::write(path, bytes)
}

/// Mirror `src` at `dest`: directories made, symlinks recreated, files hard
/// linked.
fn link_tree(src: &Path, dest: &Path) -> io::Result<()> {
    fs::create_dir_all(dest)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let (from, to) = (entry.path(), dest.join(entry.file_name()));
        let kind = entry.file_type()?;
        if kind.is_dir() {
            link_tree(&from, &to)?;
        } else if kind.is_symlink() {
            std::os::unix::fs::symlink(fs::read_link(&from)?, &to)?;
        } else {
            fs::hard_link(&from, &to)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("cordial-mac-stage-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn app_in(root: &Path) -> PathBuf {
        let app = root.join("builds/RobloxPlayer.app");
        fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        fs::create_dir_all(app.join("Contents/Resources/content/textures")).unwrap();
        fs::write(app.join("Contents/MacOS/RobloxPlayer"), b"exe").unwrap();
        fs::write(app.join("Contents/Resources/content/textures/a.png"), b"original").unwrap();
        std::os::unix::fs::symlink("MacOS", app.join("Contents/Link")).unwrap();
        app
    }

    fn flag(k: &str, v: &str) -> Resolved {
        Resolved { key: k.into(), value: v.into(), source: "user".into() }
    }

    #[test]
    fn nothing_to_stage_runs_the_installed_build_itself() {
        let root = scratch("none");
        let app = app_in(&root);
        let s = stage(&app, &root, &root.join("stage"), &[], &root.join("no-overlay")).unwrap();
        assert_eq!(s.app, app);
        assert!(!root.join("stage").exists());
    }

    #[test]
    fn flags_reach_the_staged_copy_and_never_the_installed_build() {
        let root = scratch("flags");
        let app = app_in(&root);
        let flags = [flag("DFIntTaskSchedulerTargetFps", "144"), flag("FFlagDebugX", "True"), flag("FStringY", "v")];
        let s = stage(&app, &root, &root.join("stage"), &flags, &root.join("no-overlay")).unwrap();
        assert_ne!(s.app, app);
        let doc: serde_json::Value =
            serde_json::from_str(&fs::read_to_string(s.app.join(SETTINGS_FILE)).unwrap()).unwrap();
        assert_eq!(doc["DFIntTaskSchedulerTargetFps"], 144);
        assert_eq!(doc["FFlagDebugX"], true);
        assert_eq!(doc["FStringY"], "v");
        assert!(!app.join(SETTINGS_FILE).exists(), "the shared build must stay as installed");
        assert_eq!(fs::read(s.app.join("Contents/MacOS/RobloxPlayer")).unwrap(), b"exe");
        assert!(fs::symlink_metadata(s.app.join("Contents/Link")).unwrap().file_type().is_symlink());
    }

    #[test]
    fn an_overlay_file_replaces_one_asset_without_writing_through_the_link() {
        let root = scratch("overlay");
        let app = app_in(&root);
        let overlay = root.join("overlay");
        fs::create_dir_all(overlay.join("content/textures")).unwrap();
        fs::write(overlay.join("content/textures/a.png"), b"mine").unwrap();
        fs::write(overlay.join("stray.txt"), b"x").unwrap();
        let s = stage(&app, &root, &root.join("stage"), &[], &overlay).unwrap();
        assert_eq!((s.overlaid, s.overlay_skipped), (1, 1));
        assert_eq!(fs::read(s.app.join(CONTENT_DIR).join("textures/a.png")).unwrap(), b"mine");
        assert_eq!(fs::read(app.join(CONTENT_DIR).join("textures/a.png")).unwrap(), b"original");
    }

    #[test]
    fn restaging_replaces_the_previous_tree() {
        let root = scratch("again");
        let app = app_in(&root);
        let stage_root = root.join("stage");
        stage(&app, &root, &stage_root, &[flag("FFlagA", "True")], &root.join("none")).unwrap();
        let s = stage(&app, &root, &stage_root, &[flag("FFlagB", "False")], &root.join("none")).unwrap();
        let text = fs::read_to_string(s.app.join(SETTINGS_FILE)).unwrap();
        assert!(text.contains("FFlagB") && !text.contains("FFlagA"));
    }
}
