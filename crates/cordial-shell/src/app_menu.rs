//! An app menu entry for the AppImage, which installs nothing by itself: without
//! one the desktop has no program to give `roblox:` links to, so Play on the
//! website does nothing.
//!
//! The entry is the packaged desktop file with `Exec` pointed at the AppImage,
//! so its link types are the packages'. Only an entry carrying [`MARKER`] is
//! ever replaced or removed.

use std::path::{Path, PathBuf};
use std::process::Command;

const ID: &str = "io.github.luohoa97.Cordial";
const MARKER: &str = "X-Cordial-AppImage=true";
const ICON: &str = "icons/hicolor/scalable/apps/io.github.luohoa97.Cordial.svg";

/// The running AppImage, and where its entry goes.
pub struct Menu {
    image: PathBuf,
    appdir: PathBuf,
    data_home: PathBuf,
}

/// What is under the entry's name in the user's applications folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Entry {
    None,
    Ours,
    /// Somebody else's: an AppImage manager's, or one written by hand.
    Other,
}

impl Menu {
    /// `None` unless this is an AppImage.
    pub fn here() -> Option<Self> {
        let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let (image, appdir) = crate::diagnostics::appimage().filter(|(image, _)| image.is_file())?;
        let data_home =
            var("XDG_DATA_HOME").filter(|p| p.is_absolute()).or_else(|| Some(var("HOME")?.join(".local/share")))?;
        Some(Menu { image, appdir, data_home })
    }

    fn path(&self) -> PathBuf {
        self.data_home.join("applications").join(format!("{ID}.desktop"))
    }

    pub fn entry(&self) -> Entry {
        match std::fs::read_to_string(self.path()) {
            Ok(text) if text.lines().any(|line| line == MARKER) => Entry::Ours,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Entry::None,
            _ => Entry::Other,
        }
    }

    /// Whether a package or a Flatpak already has a Cordial in the menu, which
    /// an entry of ours would hide.
    pub fn packaged_too(&self) -> bool {
        ["/usr/share", "/usr/local/share", "/var/lib/flatpak/exports/share"]
            .map(PathBuf::from)
            .into_iter()
            .chain([self.data_home.join("flatpak/exports/share")])
            .any(|dir| dir.join(format!("applications/{ID}.desktop")).exists())
    }

    /// The entry's text, from the packaged one.
    fn text(&self) -> Result<String, String> {
        let template = self.appdir.join(format!("usr/share/applications/{ID}.desktop"));
        let template =
            std::fs::read_to_string(&template).map_err(|e| format!("could not read {}: {e}", template.display()))?;
        render(&template, &self.image)
    }

    /// Write the entry and the icon, and make it what opens `roblox:` links.
    pub fn add(&self) -> Result<(), String> {
        self.write()?;
        // Without the AppImage's own libraries, which the host's tool was not built against.
        let status = Command::new("xdg-mime")
            .args(["default", &format!("{ID}.desktop")])
            .args(crate::deep_link::SCHEMES.map(|scheme| format!("x-scheme-handler/{scheme}")))
            .env_remove("LD_LIBRARY_PATH")
            .status();
        match status {
            Ok(status) if status.success() => Ok(()),
            Ok(status) => Err(format!("xdg-mime could not make Cordial open Roblox links ({status})")),
            Err(e) => Err(format!("xdg-mime could not be run: {e}")),
        }
    }

    fn write(&self) -> Result<(), String> {
        if self.entry() == Entry::Other {
            return Err(format!("{} is not Cordial's to replace", self.path().display()));
        }
        let text = self.text()?;
        put(&self.path(), text.as_bytes())?;
        let icon = self.appdir.join("usr/share").join(ICON);
        let icon = std::fs::read(&icon).map_err(|e| format!("could not read {}: {e}", icon.display()))?;
        put(&self.data_home.join(ICON), &icon)
    }

    /// Take out the entry and the icon, if they are ours. The desktop ignores a
    /// link default that names no entry, so that needs no undoing.
    pub fn remove(&self) -> Result<(), String> {
        if self.entry() != Entry::Ours {
            return Ok(());
        }
        let _ = std::fs::remove_file(self.data_home.join(ICON));
        std::fs::remove_file(self.path()).map_err(|e| format!("could not remove {}: {e}", self.path().display()))
    }

    /// Point our entry at where the AppImage is now: it was moved, or a newer
    /// one was run. Leaves the link default alone, which the user may have
    /// changed since. True if it was rewritten.
    pub fn follow(&self) -> Result<bool, String> {
        if self.entry() != Entry::Ours || std::fs::read_to_string(self.path()).ok() == Some(self.text()?) {
            return Ok(false);
        }
        self.write()?;
        Ok(true)
    }
}

/// Beside it and renamed over it: a full disk would cut the entry short, and
/// without its marker it is no longer ours to repair or remove.
fn put(path: &Path, body: &[u8]) -> Result<(), String> {
    let dir = path.parent().ok_or("no folder")?;
    let new = path.with_extension("new");
    std::fs::create_dir_all(dir)
        .and_then(|()| std::fs::write(&new, body))
        .and_then(|()| std::fs::rename(&new, path))
        .inspect_err(|_| drop(std::fs::remove_file(&new)))
        .map_err(|e| format!("could not write {}: {e}", path.display()))
}

/// `template` with its `Exec` line starting `image`, hidden by `TryExec` once
/// the file is gone, and marked as ours.
fn render(template: &str, image: &Path) -> Result<String, String> {
    let image = image.to_str().filter(|p| !p.contains(['\n', '\r'])).ok_or("the AppImage's path cannot be written")?;
    // The file's string escapes are undone before `Exec`'s quoting is read.
    let quoted = cordial_autostart::quote(image);
    // GLib looks for a program named with the `%%` still doubled, and xdg-utils for one
    // named up to the first space; neither then counts the entry as a handler. Not with
    // a `=`, which `env` would take for a variable.
    let env = if quoted != image && !image.contains('=') { "env " } else { "" };
    let exec = format!("{env}{}", quoted.replace('\\', "\\\\"));
    let image = image.replace('\\', "\\\\");
    let mut out = String::new();
    for line in template.lines().filter(|line| !line.starts_with('#')) {
        if line.starts_with("Exec=") {
            out += &format!("Exec={exec} %u\nTryExec={image}\n{MARKER}\n");
        } else {
            out += line;
            out.push('\n');
        }
    }
    if !out.contains(MARKER) {
        return Err("the packaged desktop file has no Exec line".into());
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const PACKAGED: &str = include_str!("../../../packaging/io.github.luohoa97.Cordial.desktop");

    fn menu(dir: &Path, image: &str) -> Menu {
        let share = dir.join("AppDir/usr/share");
        put(&share.join(format!("applications/{ID}.desktop")), PACKAGED.as_bytes()).unwrap();
        put(&share.join(ICON), b"<svg/>").unwrap();
        let image = dir.join(image);
        std::fs::write(&image, b"").unwrap();
        Menu { image, appdir: dir.join("AppDir"), data_home: dir.join("data") }
    }

    #[test]
    fn the_entry_starts_the_appimage_and_takes_the_packages_links() {
        let text = render(PACKAGED, Path::new("/home/x/My Apps/Cordial 100%.AppImage")).unwrap();
        assert!(text.contains("\nExec=env \"/home/x/My Apps/Cordial 100%%.AppImage\" %u\n"), "{text}");
        assert!(text.contains("\nTryExec=/home/x/My Apps/Cordial 100%.AppImage\n"), "{text}");
        for scheme in crate::deep_link::SCHEMES {
            assert!(text.contains(&format!("x-scheme-handler/{scheme};")), "{text}");
        }
        let exec = |image: &str| {
            let text = render(PACKAGED, Path::new(image)).unwrap();
            text.lines().find_map(|line| line.strip_prefix("Exec=")).unwrap().to_string()
        };
        assert_eq!(exec("/x/Cordial.AppImage"), "/x/Cordial.AppImage %u");
        assert_eq!(exec("/x/a=b c.AppImage"), "\"/x/a=b c.AppImage\" %u");
        assert_eq!(exec(r#"/x/$a"b.AppImage"#), r#"env "/x/\\$a\\"b.AppImage" %u"#);
        assert!(render(PACKAGED, Path::new("/a\nExec=sh")).is_err());
    }

    #[test]
    fn an_entry_is_written_follows_a_moved_appimage_and_is_removed() {
        let dir = tempfile::tempdir().unwrap();
        let mut menu = menu(dir.path(), "a.AppImage");
        assert_eq!(menu.entry(), Entry::None);
        assert_eq!(menu.follow(), Ok(false), "nothing is added by itself");

        menu.write().unwrap();
        assert_eq!(menu.entry(), Entry::Ours);
        assert_eq!(menu.follow(), Ok(false));

        menu.image = dir.path().join("b.AppImage");
        assert_eq!(menu.follow(), Ok(true));
        assert!(std::fs::read_to_string(menu.path()).unwrap().contains("b.AppImage"));

        menu.remove().unwrap();
        assert_eq!(menu.entry(), Entry::None);
        assert!(!menu.data_home.join(ICON).exists());
    }

    #[test]
    fn somebody_elses_entry_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let menu = menu(dir.path(), "a.AppImage");
        put(&menu.path(), b"[Desktop Entry]\nExec=mine\n").unwrap();
        assert_eq!(menu.entry(), Entry::Other);
        assert!(menu.write().is_err());
        menu.remove().unwrap();
        assert_eq!(menu.follow(), Ok(false));
        assert!(std::fs::read_to_string(menu.path()).unwrap().contains("Exec=mine"));
    }
}
