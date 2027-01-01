//! The Lower CPU use switch: one flag of the profile's `flags.json`, as the
//! Frame rate row is (`frame_rate`). Off removes it, leaving Roblox's live value.

use std::cell::Cell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordial_plugins::flag_document as fd;
use libadwaita as adw;
use libadwaita::prelude::*;

/// On in Roblox's live flags; picks a busier task scheduler mode at engine start (#727).
const FLAG: &str = "FFlagTaskSchedulerDetachArbiters4";
/// The row's widget name; like the Frame rate row's, not a `shell.json` key.
pub(super) const NAME: &str = "lower_cpu";
pub(super) const ROSEMARY_CANNOT: &str = "Only tried with Cordial (android).";
const SUBTITLE: &str = "Saves CPU. Takes effect on the second start.";

fn read(path: &Path) -> Result<bool, String> {
    Ok(fd::read(path)?.get(FLAG).is_some_and(|v| v.eq_ignore_ascii_case("false")))
}

/// Set or remove the one flag, keeping every other. A file that does not parse is refused.
fn save(path: &Path, on: bool) -> Result<(), String> {
    let mut values = fd::read(path)?;
    if on {
        values.insert(FLAG.to_string(), "False".to_string());
    } else if read(path)? {
        values.remove(FLAG);
    }
    fd::save(path, &values)
}

/// `greyed` answers whether the row is greyed out for the runtime right now.
pub(super) fn build_row(profile_dir: Option<PathBuf>, greyed: impl Fn() -> bool + Clone + 'static) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder().name(NAME).title("Lower CPU use").subtitle(SUBTITLE).build();
    let Some(path) = profile_dir.map(|dir| fd::path_in(&dir)) else {
        row.set_sensitive(false);
        return row;
    };
    row.add_suffix(&super::detail(
        "Used about 12% less CPU in one test on one computer. A higher frame rate has not been shown. A change, on or off, \
         takes effect the second time you start the game.\n\nOff, the default, leaves Roblox's own choice. Saved for \
         this profile as the FastFlag FFlagTaskSchedulerDetachArbiters4 set to False.",
    ));
    // Showing the file's value must not count as a choice.
    let filling = Rc::new(Cell::new(false));
    let fill = {
        let (path, filling) = (path.clone(), filling.clone());
        move |row: &adw::SwitchRow| {
            let on = read(&path);
            if !greyed() {
                row.set_sensitive(on.is_ok());
                row.set_subtitle(match &on {
                    Ok(_) => SUBTITLE,
                    Err(_) => "The flag list has an error. Fix it on the FastFlags page first.",
                });
            }
            filling.set(true);
            row.set_active(on.unwrap_or(false));
            filling.set(false);
        }
    };
    // Each time the page is shown, since the FastFlags page edits the same file.
    row.connect_map(fill.clone());
    row.connect_active_notify(move |row| {
        if filling.get() {
            return;
        }
        if let Err(e) = save(&path, row.is_active()) {
            tracing::warn!(target: "settings", "could not save Lower CPU use to {}: {e}", path.display());
            if let Some(dialog) =
                row.ancestor(adw::PreferencesDialog::static_type()).and_downcast::<adw::PreferencesDialog>()
            {
                dialog.add_toast(crate::settings::plain_toast(&format!("Could not save: {e}")));
            }
            fill(row);
        }
    });
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_switch_touches_only_its_own_flag_and_off_leaves_robloxs_value() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flags.json");
        assert_eq!(read(&path), Ok(false), "off by default");
        std::fs::write(&path, r#"{"FFlagMine": "True"}"#).unwrap();
        save(&path, true).unwrap();
        assert_eq!(read(&path), Ok(true));
        assert_eq!(fd::read(&path).unwrap()[FLAG], "False");
        save(&path, false).unwrap();
        assert_eq!(fd::read(&path).unwrap().keys().collect::<Vec<_>>(), ["FFlagMine"]);
        // A True typed by hand reads as off, and off does not delete it.
        std::fs::write(&path, format!(r#"{{"{FLAG}": "True"}}"#)).unwrap();
        save(&path, false).unwrap();
        assert_eq!(fd::read(&path).unwrap()[FLAG], "True");

        std::fs::write(&path, "{oops").unwrap();
        assert!(read(&path).is_err() && save(&path, true).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{oops");
    }
}
