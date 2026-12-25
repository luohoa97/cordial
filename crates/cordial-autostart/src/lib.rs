//! Starting Cordial at login, for any runtime that wants it.
//!
//! The switch belongs to Cordial and not to a runtime: what a runtime knows is
//! that its game asked for a login item, and what Cordial knows is how this
//! install starts, which differs between a Flatpak (the Background portal, the
//! only way a sandbox may start itself), an AppImage (the file it was run
//! from, which moves) and a packaged install (`cordial-shell` on `PATH`). The
//! entry always starts Cordial, never a runtime, so the user's settings,
//! plugins and session wrapper apply to whatever they play next.
//!
//! Nothing here opens a window or joins a game; the entry is the launcher.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The autostart file's name: the application id, which is also what the
/// desktop matches the entry to the installed application by.
pub const ENTRY_NAME: &str = "io.github.luohoa97.Cordial.desktop";

const PORTAL_REASON: &str = "Start Cordial when you log in, because a game asked for it";

/// How this process was installed, as far as starting it again goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Install {
    /// Inside a Flatpak, which starts itself through the portal.
    Flatpak,
    /// Anything else, started by this command line.
    Command(String),
}

/// What [`set`] reads from the environment, passed in so a test can say.
#[derive(Debug, Default, Clone)]
pub struct Where {
    pub in_flatpak: bool,
    pub appimage: Option<PathBuf>,
    /// The directory the running program is in, which holds `cordial-shell`
    /// in a packaged or a source install.
    pub program_dir: Option<PathBuf>,
    pub path: Option<OsString>,
    pub config_home: Option<PathBuf>,
    pub home: Option<PathBuf>,
}

impl Where {
    pub fn from_env() -> Self {
        let var = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty());
        Where {
            // By the file, as `diagnostics` does: the variable is not set in
            // every sandboxed process.
            in_flatpak: Path::new("/.flatpak-info").exists(),
            appimage: var("APPIMAGE").map(PathBuf::from),
            program_dir: std::env::current_exe().ok().and_then(|p| p.parent().map(Path::to_path_buf)),
            path: var("PATH"),
            config_home: var("XDG_CONFIG_HOME").map(PathBuf::from),
            home: var("HOME").map(PathBuf::from),
        }
    }

    /// Which install this is, and the command that starts it.
    pub fn install(&self) -> Option<Install> {
        if self.in_flatpak {
            return Some(Install::Flatpak);
        }
        if let Some(image) = self.appimage.as_ref().filter(|p| p.is_file()) {
            return Some(Install::Command(quote(&image.to_string_lossy())));
        }
        let beside = self.program_dir.as_ref().map(|d| d.join("cordial-shell")).filter(|p| p.is_file());
        let on_path =
            || std::env::split_paths(self.path.as_deref()?).map(|d| d.join("cordial-shell")).find(|p| p.is_file());
        beside.or_else(on_path).map(|p| Install::Command(quote(&p.to_string_lossy())))
    }

    /// `$XDG_CONFIG_HOME/autostart`, falling back to `~/.config/autostart` as
    /// the spec does for an unset or relative value.
    pub fn autostart_dir(&self) -> Option<PathBuf> {
        let base = self
            .config_home
            .clone()
            .filter(|p| p.is_absolute())
            .or_else(|| self.home.as_ref().map(|h| h.join(".config")))?;
        Some(base.join("autostart"))
    }
}

/// A command line word as the Desktop Entry spec wants it in `Exec`: quoted
/// when it holds anything the spec reserves, with the four characters that
/// are special inside quotes escaped. `%` is doubled because a lone one is a
/// field code and the path is not.
pub fn quote(word: &str) -> String {
    let reserved = |c: char| " \t\n\"'\\><~|&;$*?#()`%".contains(c);
    if !word.chars().any(reserved) {
        return word.to_string();
    }
    let mut out = String::from("\"");
    for c in word.chars() {
        match c {
            '"' | '`' | '$' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '%' => out.push_str("%%"),
            _ => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The autostart file's text. `exec` is a command line as [`quote`] makes it;
/// its backslashes are doubled here because the file's string escapes are undone
/// before the quoting is read.
pub fn entry_text(exec: &str) -> String {
    let exec = exec.replace('\\', "\\\\");
    format!(
        "[Desktop Entry]\nType=Application\nName=Cordial\nComment=Opens Cordial when you log in\n\
         Exec={exec}\nIcon=io.github.luohoa97.Cordial\nTerminal=false\nNoDisplay=true\n\
         X-GNOME-Autostart-enabled=true\n"
    )
}

/// Make or remove the file in `dir`. Removing one that is not there is success,
/// because the state asked for is the one that holds.
pub fn write_entry(dir: &Path, exec: Option<&str>) -> Result<(), String> {
    let path = dir.join(ENTRY_NAME);
    match exec {
        Some(exec) => {
            std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
            std::fs::write(&path, entry_text(exec)).map_err(|e| format!("could not write {}: {e}", path.display()))
        }
        None => match std::fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(format!("could not remove {}: {e}", path.display())),
        },
    }
}

/// Whether the autostart file is there (native installs only; the portal keeps
/// a Flatpak's state where the sandbox cannot see it).
pub fn entry_present(dir: &Path) -> bool {
    dir.join(ENTRY_NAME).is_file()
}

/// Ask the Background portal to start (or stop starting) this Flatpak at login.
///
/// INFERRED: not run against a real portal from here. The call is the
/// documented `RequestBackground`; the reply arrives on a `Response` signal
/// that is not waited for, because the entry is made by the portal service
/// whatever happens to the request object, and a first request may put up a
/// permission dialog that nobody is there to answer in the next second.
pub fn portal(enabled: bool) -> Result<(), String> {
    use std::collections::HashMap;
    use zbus::zvariant::Value;
    let bus = zbus::blocking::Connection::session().map_err(|e| format!("no session bus: {e}"))?;
    let mut options: HashMap<&str, Value> = HashMap::new();
    options.insert("reason", Value::from(PORTAL_REASON));
    options.insert("autostart", Value::from(enabled));
    options.insert("background", Value::from(enabled));
    bus.call_method(
        Some("org.freedesktop.portal.Desktop"),
        "/org/freedesktop/portal/desktop",
        Some("org.freedesktop.portal.Background"),
        "RequestBackground",
        &("", options),
    )
    .map(|_| ())
    .map_err(|e| format!("the Background portal refused RequestBackground: {e}"))
}

/// Turn starting Cordial at login on or off for this install. The message says
/// what was done, for a log line.
pub fn set(enabled: bool) -> Result<String, String> {
    set_in(&Where::from_env(), enabled, portal)
}

/// [`set`] with the environment and the portal given.
pub fn set_in(at: &Where, enabled: bool, portal: impl Fn(bool) -> Result<(), String>) -> Result<String, String> {
    let install = at.install();
    match install {
        Some(Install::Flatpak) => {
            portal(enabled)?;
            Ok(format!(
                "asked the Background portal to {} Cordial at login",
                if enabled { "start" } else { "stop starting" }
            ))
        }
        Some(Install::Command(exec)) => {
            let dir = at.autostart_dir().ok_or("no XDG_CONFIG_HOME or HOME to put an autostart entry under")?;
            write_entry(&dir, enabled.then_some(exec.as_str()))?;
            Ok(format!("{} {}", if enabled { "wrote" } else { "removed" }, dir.join(ENTRY_NAME).display()))
        }
        // Removing needs no command, and refusing to would leave an entry the
        // user cannot turn off from the game.
        None if !enabled => {
            if let Some(dir) = at.autostart_dir() {
                write_entry(&dir, None)?;
            }
            Ok("removed any autostart entry".to_string())
        }
        None => Err("could not find cordial-shell, beside this program or on PATH, to start at login".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("autostart-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn native(dir: &Path) -> Where {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::write(bin.join("cordial-shell"), b"").unwrap();
        Where { program_dir: Some(bin), config_home: Some(dir.join("config")), ..Where::default() }
    }

    #[test]
    fn enabling_writes_an_entry_that_starts_the_shell_and_disabling_removes_it() {
        let d = scratch("native");
        let at = native(&d);
        let never = |_| -> Result<(), String> { panic!("no portal outside a Flatpak") };
        set_in(&at, true, never).unwrap();
        let text = std::fs::read_to_string(d.join("config/autostart").join(ENTRY_NAME)).unwrap();
        assert!(text.contains(&format!("Exec={}\n", d.join("bin/cordial-shell").display())), "{text}");
        assert!(text.contains("X-GNOME-Autostart-enabled=true"));
        assert!(entry_present(&d.join("config/autostart")));
        set_in(&at, false, never).unwrap();
        assert!(!entry_present(&d.join("config/autostart")));
        // Again: already off is still off.
        set_in(&at, false, never).unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn an_appimage_starts_itself_and_wins_over_a_shell_beside_the_program() {
        let d = scratch("appimage");
        let image = d.join("My Cordial.AppImage");
        std::fs::write(&image, b"").unwrap();
        let at = Where { appimage: Some(image), ..native(&d) };
        assert_eq!(at.install(), Some(Install::Command(format!("\"{}\"", d.join("My Cordial.AppImage").display()))));
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_flatpak_goes_through_the_portal_and_writes_no_file() {
        let d = scratch("flatpak");
        let at = Where { in_flatpak: true, ..native(&d) };
        let asked = std::cell::RefCell::new(Vec::new());
        set_in(&at, true, |on| {
            asked.borrow_mut().push(on);
            Ok(())
        })
        .unwrap();
        set_in(&at, false, |on| {
            asked.borrow_mut().push(on);
            Ok(())
        })
        .unwrap();
        assert_eq!(*asked.borrow(), vec![true, false]);
        assert!(!d.join("config").exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn enabling_without_a_shell_to_start_is_an_error_but_disabling_is_not() {
        let d = scratch("none");
        let at = Where { config_home: Some(d.join("config")), ..Where::default() };
        let never = |_| -> Result<(), String> { panic!("no portal") };
        assert!(set_in(&at, true, never).is_err());
        assert!(set_in(&at, false, never).is_ok());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_path_with_reserved_characters_is_quoted_and_a_plain_one_is_not() {
        assert_eq!(quote("/usr/bin/cordial-shell"), "/usr/bin/cordial-shell");
        assert_eq!(quote("/a b/c$d%e"), "\"/a b/c\\$d%%e\"");
    }

    /// The file has its own escape rule, read before the quoting: a lone `\$` is
    /// not a valid escape in a desktop file, so the backslash is written twice.
    #[test]
    fn a_quoted_backslash_is_escaped_again_in_the_file() {
        let text = entry_text(&quote("/a b/c$d"));
        assert!(text.contains(r#"Exec="/a b/c\\$d""#), "{text}");
        assert!(entry_text(&quote(r"/a\b")).contains(r#"Exec="/a\\\\b""#));
    }
}
