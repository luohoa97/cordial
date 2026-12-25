//! The Frame rate row: one flag of the profile's `flags.json`, chosen from a
//! list. A view of the FastFlags file, not a setting of its own (ADR-051): the
//! user's file already beats every plugin and `flag_reapply` keeps it in force.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordial_plugins::flag_document as fd;
use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::prelude::*;

const FLAG: &str = "DFIntTaskSchedulerTargetFps";

/// The row's widget name. It is not a `shell.json` key, so `settings_table` has
/// no entry for it and the reason below is looked up by this name instead.
pub(super) const NAME: &str = "frame_rate";
/// Why Cordial (rosemary) cannot honour it (ADR-071).
pub(super) const ROSEMARY_CANNOT: &str = "Roblox's macOS client ignores it.";

/// Stops at 240 because the engine is reported to (#101).
const RATES: [&str; 8] = ["30", "60", "90", "120", "144", "165", "180", "240"];

/// Short, or the row squeezes the chosen value into "Autom...".
const SUBTITLE: &str = "Automatic matches your display.";

fn load(path: &Path) -> Result<std::collections::BTreeMap<String, String>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => fd::parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
        Err(e) => Err(e.to_string()),
    }
}

/// The rate the user's file asks for, `None` when it leaves it to Cordial.
fn read(path: &Path) -> Result<Option<String>, String> {
    Ok(load(path)?.remove(FLAG).map(|raw| fd::check(FLAG, &raw).unwrap_or(raw)))
}

/// Set or remove the one flag, keeping every other. A file that does not parse is
/// refused rather than replaced: it is somebody's flag list with a typo in it.
fn save(path: &Path, rate: Option<&str>) -> Result<(), String> {
    let mut values = load(path)?;
    match rate {
        Some(rate) => values.insert(FLAG.to_string(), rate.to_string()),
        None => values.remove(FLAG),
    };
    fd::write(path, &values)
}

/// The rates to offer. A number typed on the FastFlags page joins the list, so the
/// row never shows a value that is not the one in force.
fn choices(current: Option<&str>) -> Vec<String> {
    let mut rates: Vec<String> = RATES.map(String::from).to_vec();
    rates.extend(current.filter(|c| !RATES.contains(c)).map(String::from));
    rates
}

/// `greyed` answers whether the row is greyed out for the runtime right now.
pub(super) fn build_row(profile_dir: Option<PathBuf>, greyed: impl Fn() -> bool + Clone + 'static) -> adw::ComboRow {
    let row = adw::ComboRow::builder().name(NAME).title("Frame rate").subtitle(SUBTITLE).build();
    let Some(path) = profile_dir.map(|dir| fd::path_in(&dir)) else {
        row.set_sensitive(false);
        return row;
    };
    row.add_suffix(&super::detail(
        "The most frames a second Roblox draws. A running game follows a change within seconds. Above your display's refresh rate you see no extra \
         frames; the mouse may feel slightly quicker, for more heat and power.\n\nOn Automatic, a plugin such as FPS Flex can set a cap instead. Roblox is reported \
         to stop at 240. Saved for this profile as the FastFlag DFIntTaskSchedulerTargetFps.",
    ));

    let rates = Rc::new(RefCell::new(Vec::new()));
    // Replacing the model moves the selection, which must not count as a choice:
    // it would delete the flag the row is about to show.
    let filling = Rc::new(Cell::new(false));
    let fill = {
        let (path, rates, filling) = (path.clone(), rates.clone(), filling.clone());
        move |row: &adw::ComboRow| {
            let current = read(&path);
            // This runs each time the page is shown, and would undo the greying.
            if !greyed() {
                row.set_sensitive(current.is_ok());
                row.set_subtitle(match &current {
                    Ok(_) => SUBTITLE,
                    Err(_) => "The flag list has an error. Fix it on the FastFlags page first.",
                });
            }
            let current = current.unwrap_or_default();
            let offered = choices(current.as_deref());
            let selected = current.and_then(|c| offered.iter().position(|r| *r == c)).map_or(0, |i| i as u32 + 1);
            let model = gtk::StringList::new(&["Automatic"]);
            offered.iter().for_each(|rate| model.append(&format!("{rate} fps")));
            filling.set(true);
            *rates.borrow_mut() = offered;
            row.set_model(Some(&model));
            row.set_selected(selected);
            filling.set(false);
        }
    };
    // Each time the page is shown, since the FastFlags page edits the same file.
    row.connect_map(fill.clone());
    row.connect_selected_notify(move |row| {
        if filling.get() {
            return;
        }
        let rate = (row.selected() as usize).checked_sub(1).and_then(|i| rates.borrow().get(i).cloned());
        if let Err(e) = save(&path, rate.as_deref()) {
            tracing::warn!(target: "settings", "could not save the frame rate to {}: {e}", path.display());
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
    fn choosing_a_rate_touches_only_its_own_flag() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flags.json");
        assert_eq!(read(&path), Ok(None), "no file yet is Automatic");

        std::fs::write(&path, r#"{"FFlagMine": "True", "DFIntTaskSchedulerTargetFps": 75.0}"#).unwrap();
        assert_eq!(read(&path), Ok(Some("75".into())));
        save(&path, Some("240")).unwrap();
        assert_eq!(read(&path), Ok(Some("240".into())));
        save(&path, None).unwrap();
        assert_eq!(read(&path), Ok(None));
        assert_eq!(load(&path).unwrap()["FFlagMine"], "True");
    }

    #[test]
    fn a_flag_list_with_a_typo_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flags.json");
        let broken = r#"{"FFlagMine": "True",}"#;
        std::fs::write(&path, broken).unwrap();
        assert!(read(&path).is_err() && save(&path, Some("240")).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), broken);
    }

    #[test]
    fn a_rate_typed_by_hand_is_offered_once() {
        assert_eq!(choices(None).len(), RATES.len());
        assert_eq!(choices(Some("240")).len(), RATES.len());
        assert_eq!(choices(Some("75")).last().unwrap(), "75");
    }
}
