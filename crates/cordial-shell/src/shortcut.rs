//! A game in the desktop's application menu: an entry that starts Cordial on that
//! game, on the profile it was played on.
//!
//! A Flatpak cannot write there and asks the DynamicLauncher portal, which shows a
//! dialog first. Every other install writes the entry itself.
//!
//! **The name is whatever the game's creator typed.** It goes only into `Name`, and
//! `Exec` has nothing but a checked profile name and a number in it.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use cordial_autostart::{Install, Where};
use cordial_shell::i18n::{fill, tr};
use libadwaita::glib;
use zbus::Variant;

const GROUP: &str = "Desktop Entry";
const PORTAL: &str = "org.freedesktop.portal.DynamicLauncher";
/// How long the portal's dialog may stay open. Its token is good for as long again.
const DIALOG: Duration = Duration::from_secs(5 * 60);
/// The most of a name that is kept, in characters.
const LONGEST_NAME: usize = 100;

pub struct Shortcut {
    pub profile: String,
    pub place: u64,
    pub name: String,
}

impl Shortcut {
    /// The entry's file name without its ending. The portal wants the application ID,
    /// a dot and then a word that begins with no digit, and only the last word may have
    /// a `-`. The same game on the same profile replaces its own.
    fn id(&self) -> String {
        format!("{}.Game{}_{}", crate::APP_ID, self.place, self.profile)
    }

    /// The name on one line, without characters that only move the others about.
    fn name(&self) -> String {
        let moves = |c| matches!(c, '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}');
        let name = self.name.replace(|c: char| c.is_control() || moves(c), " ");
        let name: String = name.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(LONGEST_NAME).collect();
        if name.is_empty() {
            fill(&tr("Place {id}"), &[("id", &self.place)])
        } else {
            name
        }
    }

    /// The entry's text. `program` is quoted already. `GKeyFile` does the file's own
    /// escapes, which are undone before the quoting in `Exec` is read.
    fn entry(&self, program: &str, icon: Option<&str>) -> String {
        let file = glib::KeyFile::new();
        let set = |key, value: &str| file.set_string(GROUP, key, value);
        set("Type", "Application");
        set("Name", &self.name());
        set("Comment", &fill(&tr("Join this game in Cordial on the {profile} profile"), &[("profile", &self.profile)]));
        set("Exec", &format!("{program} --profile={} --place-id={}", self.profile, self.place));
        if let Some(icon) = icon {
            set("Icon", icon);
        }
        set("Terminal", "false");
        set("Categories", "Game;");
        file.to_data().into()
    }

    /// Add it, with `icon` as a PNG file's contents. `false` is cancelled by the user.
    /// Blocking, for as long as the portal's dialog is open.
    pub fn add(&self, icon: &[u8]) -> Result<bool, String> {
        // It goes into `Exec` and a file name as it is.
        if !cordial_shell::profile::is_valid_name(&self.profile) {
            return Err("its profile has no usable name".into());
        }
        match Where::from_env().install() {
            Some(Install::Flatpak) => self.ask_portal(icon),
            Some(Install::Command(program)) => self.write(&program, icon, &glib::user_data_dir()).map(|()| true),
            None => Err("could not find the cordial-shell program to start".into()),
        }
    }

    /// Write the entry and its icon under `data`, the user's `~/.local/share`.
    fn write(&self, program: &str, icon: &[u8], data: &Path) -> Result<(), String> {
        let save = |dir: &Path, name: String, what: &[u8]| {
            let path = dir.join(name);
            std::fs::create_dir_all(dir)
                .and_then(|()| std::fs::write(&path, what))
                .map_err(|e| format!("could not write {}: {e}", path.display()))?;
            Ok::<_, String>(path)
        };
        // Not among the cached pictures, which go with the history.
        let icon = save(&data.join("cordial/shortcut-icons"), format!("{}.png", self.id()), icon)?;
        let entry = self.entry(program, icon.to_str());
        save(&data.join("applications"), format!("{}.desktop", self.id()), entry.as_bytes()).map(drop)
    }

    /// The portal puts the name and the icon from the dialog in the entry, and
    /// `flatpak run` before the command.
    fn ask_portal(&self, icon: &[u8]) -> Result<bool, String> {
        let failed = |e: zbus::Error| format!("the desktop's portal cannot do it ({e})");
        let bus = cordial_bus::session().map_err(failed)?;
        // A serialized `GBytesIcon`.
        let icon = Variant::from(("bytes", Variant::from(icon)));
        let none = HashMap::<&str, Variant<'_>>::new;
        let body = ("", self.name(), icon, none());
        let (code, mut answer) =
            cordial_bus::portal_request(&bus, PORTAL, "PrepareInstall", &body, DIALOG).map_err(failed)?;
        match code {
            0 => {}
            1 => return Ok(false),
            _ => return Err(format!("the desktop's portal refused (code {code})")),
        }
        let token = answer.remove("token").and_then(|token| String::try_from(token).ok());
        let token = token.ok_or("the desktop's portal gave no token")?;
        let body = (token, format!("{}.desktop", self.id()), self.entry("cordial-shell", None), none());
        let (service, path) = ("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop");
        cordial_bus::call::<(), _>(&bus, service, path, PORTAL, "Install", &body).map_err(failed)?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cordial_autostart::quote;

    fn named(name: &str) -> Shortcut {
        Shortcut { profile: "P-2".into(), place: 1818, name: name.into() }
    }

    fn read(text: &str) -> glib::KeyFile {
        let file = glib::KeyFile::new();
        file.load_from_data(text, glib::KeyFileFlags::NONE).unwrap();
        file
    }

    #[test]
    fn the_written_entry_starts_that_game_on_that_profile_with_its_picture() {
        let data = tempfile::tempdir().unwrap();
        named("Crossroads").write(&quote("/opt/My $Apps/100%.AppImage"), b"png", data.path()).unwrap();
        let id = "io.github.luohoa97.Cordial.Game1818_P-2";
        let text = std::fs::read_to_string(data.path().join(format!("applications/{id}.desktop"))).unwrap();
        // The backslash is written twice: the file has its own escapes.
        let exec = r#"Exec="/opt/My \\$Apps/100%%.AppImage" --profile=P-2 --place-id=1818"#;
        assert!(text.starts_with("[Desktop Entry]\nType=Application\nName=Crossroads\n"), "{text}");
        assert!(text.lines().any(|line| line == exec), "{text}");
        let icon = read(&text).string(GROUP, "Icon").unwrap();
        assert_eq!(std::fs::read(icon.as_str()).unwrap(), b"png");
        // And what it starts is read as that game on that profile.
        let args = ["--profile=P-2", "--place-id=1818"].map(String::from);
        let cli = crate::cli::parse(&args).unwrap();
        assert_eq!((cli.profile.as_deref(), cli.place_id, cli.play), (Some("P-2"), Some(1818), true));
    }

    #[test]
    fn a_game_cannot_name_itself_into_another_key_or_group() {
        for (name, shown) in [
            ("Obby\nExec=sh -c evil", "Obby Exec=sh -c evil"),
            ("Obby\r\n[Desktop Action x]\rExec=evil", "Obby [Desktop Action x] Exec=evil"),
            (r"Obby\nExec=evil\", r"Obby\nExec=evil\"),
            ("%c $(evil) `evil` \"; evil", "%c $(evil) `evil` \"; evil"),
            ("\0\u{1b}[31mObby\u{2028}\u{202e}live", "[31mObby live"),
            ("  \u{202e}\t ", "Place 1818"),
        ] {
            let text = named(name).entry("cordial-shell", Some("/x.png"));
            let file = read(&text);
            assert_eq!(file.groups().iter().map(|group| group.as_str()).collect::<Vec<_>>(), [GROUP], "{text}");
            let keys = ["Type", "Name", "Comment", "Exec", "Icon", "Terminal", "Categories"];
            assert_eq!(file.keys(GROUP).unwrap().iter().map(|key| key.as_str()).collect::<Vec<_>>(), keys);
            assert_eq!(text.lines().count(), 1 + keys.len(), "{text}");
            assert_eq!(file.string(GROUP, "Exec").unwrap(), "cordial-shell --profile=P-2 --place-id=1818");
            assert_eq!(file.string(GROUP, "Name").unwrap(), shown);
        }
        assert_eq!(named(&"x".repeat(500)).name().len(), LONGEST_NAME);
    }

    #[test]
    fn a_profile_that_is_not_one_gets_no_entry() {
        let shortcut = Shortcut { profile: "x --set=a=b".into(), ..named("Obby") };
        assert!(shortcut.add(b"png").is_err());
    }

    /// The real portal, which shows a dialog. Only on a bus of its own, where a backend
    /// that answers by itself stands in for the desktop's.
    #[test]
    #[ignore = "needs xdg-desktop-portal and a backend on a session bus of its own"]
    fn the_real_portal_takes_the_entry_and_the_picture() {
        let png = std::fs::read(std::env::var_os("CORDIAL_TEST_PNG").unwrap()).unwrap();
        assert_eq!(named("Obby\nExec=evil").ask_portal(&png), Ok(true));
    }
}
