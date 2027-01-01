//! The Frame rate row: one flag of the profile's `flags.json`, chosen from a
//! list. A view of the FastFlags file, not a setting of its own (ADR-051): the
//! user's file already beats every plugin and `flag_reapply` keeps it in force.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use cordial_plugins::flag_document as fd;
use cordial_shell::i18n::{fill, noop, tr};
use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::prelude::*;

pub(super) const FLAG: &str = "DFIntTaskSchedulerTargetFps";

/// The row's widget name. It is not a `shell.json` key, so `settings_table` has
/// no entry for it and the reason below is looked up by this name instead.
pub(super) const NAME: &str = "frame_rate";
/// Why Cordial (rosemary) cannot honour it (ADR-071).
pub(super) const ROSEMARY_CANNOT: &str = noop("Roblox's macOS client ignores it.");

/// Above 240 the client goes through Roblox's own setting instead of the flag (ADR-095).
const RATES: [&str; 11] = ["30", "60", "90", "120", "144", "165", "180", "240", "360", "480", MOST];

/// The most the client sets, the highest limit seen working (ADR-095).
const MOST: &str = "1000";

/// Automatic follows the display, unless Roblox's own setting saved a limit (ADR-095).
const SUBTITLE: &str = noop("Automatic follows your display, or the limit set in Roblox.");

/// The rate the user's file asks for, `None` when it leaves it to Cordial.
fn read(path: &Path) -> Result<Option<String>, String> {
    Ok(fd::read(path)?.remove(FLAG).map(|raw| fd::check(FLAG, &raw).unwrap_or(raw)))
}

/// Set or remove the one flag, keeping every other. A file that does not parse is
/// refused rather than replaced: it is somebody's flag list with a typo in it.
fn save(path: &Path, rate: Option<&str>) -> Result<(), String> {
    let mut values = fd::read(path)?;
    match rate {
        Some(rate) => values.insert(FLAG.to_string(), rate.to_string()),
        None => values.remove(FLAG),
    };
    fd::save(path, &values)
}

/// The limit that keeps a variable refresh rate screen of `hz` inside its range:
/// `hz - hz²/3600`, 171 on 180 Hz. Offered rather than made part of Automatic,
/// because Wayland does not say whether VRR is on (ADR-051). `None` at 60 Hz and
/// below, where Automatic sets nothing.
fn vrr_rate(hz: f64) -> Option<String> {
    let whole = hz.round();
    (whole > 60.0 && whole <= 1000.0).then(|| (whole - whole * whole / 3600.0).round().to_string())
}

/// [`vrr_rate`] for the screen `row` is on.
fn screen_vrr_rate(row: &adw::ComboRow) -> Option<String> {
    let surface = row.native()?.surface()?;
    let monitor = row.display().monitor_at_surface(&surface)?;
    vrr_rate(f64::from(monitor.refresh_rate()) / 1000.0)
}

/// The rates to offer. A number typed on the FastFlags page joins the list, so the
/// row never shows a value that is not the one in force.
fn choices(current: Option<&str>, vrr: Option<&str>) -> Vec<String> {
    let mut rates: Vec<String> = RATES.map(String::from).to_vec();
    for extra in [vrr, current].into_iter().flatten() {
        if !rates.iter().any(|r| r == extra) {
            rates.push(extra.to_string());
        }
    }
    // A value that is no number goes last.
    rates.sort_by_key(|rate| rate.parse::<u32>().unwrap_or(u32::MAX));
    rates
}

/// Save `rate`, or say on the Settings window why not.
fn store(row: &adw::ComboRow, path: &Path, rate: Option<&str>) -> bool {
    let Err(e) = save(path, rate) else { return true };
    tracing::warn!(target: "settings", "could not save the frame rate to {}: {e}", path.display());
    if let Some(dialog) = row.ancestor(adw::PreferencesDialog::static_type()).and_downcast::<adw::PreferencesDialog>() {
        dialog.add_toast(crate::settings::plain_toast(&fill(&tr("Could not save: {why}"), &[("why", &e)])));
    }
    false
}

/// Ask for a number, starting from `current`. `None` is a no.
async fn ask(parent: &adw::ComboRow, current: Option<&str>) -> Option<String> {
    let most: f64 = MOST.parse().unwrap_or_default();
    let spin = gtk::SpinButton::with_range(10.0, most, 1.0);
    spin.set_value(current.and_then(|c| c.parse().ok()).unwrap_or(240.0));
    // The spin button's own switch for this needs a newer GTK than the oldest Cordial builds with.
    if let Some(text) = spin.delegate().and_downcast::<gtk::Text>() {
        text.set_activates_default(true);
    }
    spin.update_property(&[gtk::accessible::Property::Label(&tr("Frames a second"))]);
    let dialog = adw::AlertDialog::builder()
        .heading(tr("Custom frame rate"))
        .body(fill(&tr("The most frames a second Roblox draws, from 10 to {most}."), &[("most", &MOST)]))
        .extra_child(&spin)
        .default_response("set")
        .close_response("cancel")
        .build();
    dialog.add_responses(&[("cancel", &tr("Cancel")), ("set", &tr("Set"))]);
    dialog.set_response_appearance("set", adw::ResponseAppearance::Suggested);
    let answer = dialog.choose_future(Some(parent)).await;
    // A number still being typed is taken in only once the box is told to.
    spin.update();
    (answer == "set").then(|| spin.value_as_int().to_string())
}

/// `greyed` answers whether the row is greyed out for the runtime right now.
pub(super) fn build_row(profile_dir: Option<PathBuf>, greyed: impl Fn() -> bool + Clone + 'static) -> adw::ComboRow {
    let row = adw::ComboRow::builder().name(NAME).title(tr("Frame rate")).subtitle(tr(SUBTITLE)).build();
    let Some(path) = profile_dir.map(|dir| fd::path_in(&dir)) else {
        row.set_sensitive(false);
        return row;
    };
    row.add_suffix(&super::detail(
        &tr("The most frames a second Roblox draws. A running game follows a change within seconds. A limit above 240 applies at the \
         next launch.\n\nAbove your display's refresh rate you see no extra frames; the mouse may feel slightly quicker, for more heat and power.\n\nWith variable refresh rate (FreeSync, G-Sync) turned on, pick the \
         entry marked \"for VRR\", just under your screen's rate. It is listed for screens above 60 Hz.\n\nOn Automatic, \
         a limit set in Roblox's own settings is used instead of your display's rate, and a plugin such as FPS Flex \
         can set a cap. Saved for this profile as the FastFlag DFIntTaskSchedulerTargetFps."),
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
                row.set_subtitle(&tr(match &current {
                    Ok(_) => SUBTITLE,
                    Err(_) => noop("The flag list has an error. Fix it on the FastFlags page first."),
                }));
            }
            let current = current.unwrap_or_default();
            let vrr = screen_vrr_rate(row);
            let offered = choices(current.as_deref(), vrr.as_deref());
            let selected = current.and_then(|c| offered.iter().position(|r| *r == c)).map_or(0, |i| i as u32 + 1);
            let model = super::translated(&[noop("Automatic")]);
            for rate in &offered {
                let line = if vrr.as_ref() == Some(rate) { tr("{rate} fps (for VRR)") } else { tr("{rate} fps") };
                model.append(&fill(&line, &[("rate", rate)]));
            }
            model.append(&tr("Custom…"));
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
        let chosen = row.selected() as usize;
        if chosen > rates.borrow().len() {
            let (path, fill, row) = (path.clone(), fill.clone(), row.clone());
            gtk::glib::spawn_future_local(async move {
                let current = read(&path).unwrap_or_default();
                if let Some(rate) = ask(&row, current.as_deref()).await {
                    store(&row, &path, Some(&rate));
                }
                // Also after a no: the row still says "Custom…".
                fill(&row);
            });
            return;
        }
        let rate = chosen.checked_sub(1).and_then(|i| rates.borrow().get(i).cloned());
        if !store(row, &path, rate.as_deref()) {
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
        assert_eq!(fd::read(&path).unwrap()["FFlagMine"], "True");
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
        assert_eq!(choices(None, None).len(), RATES.len());
        assert_eq!(choices(Some("240"), None).len(), RATES.len());
        assert_eq!(choices(Some("75"), None)[2], "75", "between 60 and 90");
        // The VRR limit saved and on offer is one entry, not two.
        assert_eq!(choices(Some("171"), Some("171")).len(), RATES.len() + 1);
    }

    #[test]
    fn the_vrr_limit_sits_just_under_the_screens_rate() {
        for (hz, limit) in [(75.0, "73"), (144.0, "138"), (179.999, "171"), (240.0, "224")] {
            assert_eq!(vrr_rate(hz).as_deref(), Some(limit), "{hz}");
        }
        assert_eq!([0.0, 59.94, 60.0].map(vrr_rate), [None, None, None]);
    }

    #[test]
    #[ignore = "needs a display"]
    fn a_custom_rate_is_asked_for_and_saved() {
        adw::init().unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("flags.json");
        save(&path, Some("60")).unwrap();
        let row = build_row(Some(dir.path().into()), || false);
        let group = adw::PreferencesGroup::new();
        group.add(&row);
        let window = adw::Window::builder().content(&group).default_width(500).default_height(500).build();
        window.present();
        let pump = || {
            let until = std::time::Instant::now() + std::time::Duration::from_millis(500);
            while std::time::Instant::now() < until {
                gtk::glib::MainContext::default().iteration(false);
            }
        };
        pump();
        let shown = || row.selected_item().and_downcast::<gtk::StringObject>().unwrap().string();
        assert_eq!(shown(), "60 fps");
        for (answer, saved) in [("cancel", "60"), ("set", "777")] {
            row.set_selected(row.model().unwrap().n_items() - 1);
            pump();
            let dialog = window.visible_dialog().and_downcast::<adw::AlertDialog>().expect("the question");
            let spin = dialog.extra_child().and_downcast::<gtk::SpinButton>().unwrap();
            assert_eq!(spin.value_as_int(), 60, "starts from the rate in force");
            // Typed and not yet taken in, as when Enter is pressed at once.
            spin.set_text("777");
            if answer == "set" {
                spin.delegate().unwrap().emit_by_name::<()>("activate", &[]);
            } else {
                dialog.force_close();
            }
            pump();
            assert_eq!((read(&path), shown()), (Ok(Some(saved.into())), format!("{saved} fps").into()), "{answer}");
        }
    }
}
