//! Named sets of flags: one JSON file each, the same format as `flags.json`, in a
//! folder beside `shell.json` that every profile shares.

use std::path::{Path, PathBuf};

use cordial_plugins::flag_document as fd;
use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;

use super::fastflags::{buffer_text, import_flags_file};
use super::{offer_destructive, plain_toast};

pub(super) fn folder(config_path: &Path) -> PathBuf {
    config_path.with_file_name("flag-presets")
}

/// `name` as a preset's file name, or why it cannot be one.
fn check_name(name: &str) -> Result<&str, &'static str> {
    let name = name.trim();
    if name.is_empty() {
        Err("Type a name.")
    } else if name.starts_with('.') {
        Err("A name cannot start with a dot.")
    } else if name.contains(['/', '\\']) || name.chars().any(char::is_control) {
        Err("A name cannot contain / or \\.")
    } else if name.len() > 100 {
        // Bytes: a file name has about 250 of them, and saving adds a suffix.
        Err("That name is too long.")
    } else {
        Ok(name)
    }
}

fn file(folder: &Path, name: &str) -> PathBuf {
    folder.join(format!("{name}.json"))
}

/// The presets in `folder`, by name.
fn list(folder: &Path) -> Vec<(String, PathBuf)> {
    let mut found: Vec<_> = std::fs::read_dir(folder)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "json") && path.is_file())
        .filter_map(|path| Some((path.file_stem()?.to_str()?.to_string(), path)))
        .filter(|(name, _)| !name.starts_with('.'))
        .collect();
    found.sort();
    found
}

/// What every step here needs: the Settings window, the editor in it and where to save.
#[derive(Clone)]
pub(super) struct Presets {
    pub(super) folder: PathBuf,
    pub(super) settings: adw::PreferencesDialog,
    pub(super) editor: gtk::TextView,
    pub(super) profile_dir: PathBuf,
}

/// The Presets dialog, built afresh each time it is opened.
pub(super) fn open(presets: Presets) {
    let group = adw::PreferencesGroup::builder()
        .description(glib::markup_escape_text(&format!(
            "Shared by every profile. To share one, send its file from {}. The other person reads it with Import.",
            // With the home directory as `~`, which is shorter.
            cordial_shell::doctor::private(&presets.folder.display().to_string())
        )))
        .build();
    let page = adw::PreferencesPage::new();
    page.add(&group);
    let save = gtk::Button::builder().label("Save current flags…").halign(gtk::Align::Center).build();
    save.add_css_class("pill");
    let save_group = adw::PreferencesGroup::new();
    save_group.add(&save);
    page.add(&save_group);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));
    let dialog = adw::Dialog::builder().title("Presets").content_width(440).content_height(480).child(&toolbar).build();

    let found = list(&presets.folder);
    if found.is_empty() {
        group.add(&adw::ActionRow::builder().title("No presets yet").build());
    }
    for (name, path) in found {
        let row = adw::ActionRow::builder().use_markup(false).build();
        row.set_title(&name);
        row.set_subtitle(
            &match std::fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|t| fd::import(&t)) {
                Ok(read) if read.flags.len() == 1 => "1 flag".to_string(),
                Ok(read) => format!("{} flags", read.flags.len()),
                Err(e) => e,
            },
        );
        let apply = super::suffix_button(&row, "Apply…");
        {
            let (presets, dialog, name, path) = (presets.clone(), dialog.clone(), name.clone(), path.clone());
            apply.connect_clicked(move |_| ask_apply(&presets, &dialog, &name, &path));
        }
        let delete = gtk::Button::builder()
            .icon_name("user-trash-symbolic")
            .tooltip_text("Delete")
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .build();
        row.add_suffix(&delete);
        {
            let (presets, group, row) = (presets.clone(), group.clone(), row.clone());
            delete.connect_clicked(move |button| ask_delete(&presets, &group, &row, &name, &path, button));
        }
        group.add(&row);
    }
    {
        let (presets, dialog) = (presets.clone(), dialog.clone());
        save.connect_clicked(move |_| ask_name(&presets, &dialog));
    }
    dialog.present(Some(&presets.settings));
}

fn ask_apply(presets: &Presets, dialog: &adw::Dialog, name: &str, path: &Path) {
    let alert = adw::AlertDialog::new(
        Some(&format!("Apply “{name}”?")),
        Some(
            "Merge keeps your flags and adds the preset's. The preset wins where both set one.\n\n\
             Replace removes your flags that are on and uses only the preset's.\n\n\
             Switched-off flags are kept either way.",
        ),
    );
    alert.add_responses(&[("cancel", "Cancel"), ("replace", "Replace"), ("merge", "Merge")]);
    alert.set_response_appearance("replace", adw::ResponseAppearance::Destructive);
    alert.set_response_appearance("merge", adw::ResponseAppearance::Suggested);
    alert.set_close_response("cancel");
    let over = presets.settings.clone();
    let (presets, dialog, name, path) = (presets.clone(), dialog.clone(), name.to_string(), path.to_path_buf());
    alert.connect_response(None, move |_, response| {
        if response != "cancel" {
            // Closed first, so the result is not said behind it.
            dialog.close();
            let preset = Some((name.as_str(), response == "replace"));
            import_flags_file(&presets.editor, &presets.settings, &presets.profile_dir, &path, preset);
        }
    });
    alert.present(Some(&over));
}

fn ask_delete(
    presets: &Presets,
    group: &adw::PreferencesGroup,
    row: &adw::ActionRow,
    name: &str,
    path: &Path,
    from: &gtk::Button,
) {
    let alert = adw::AlertDialog::new(Some(&format!("Delete “{name}”?")), Some("Your flags are not changed."));
    offer_destructive(&alert, "delete", "Delete");
    let (presets, group, row, path) = (presets.clone(), group.clone(), row.clone(), path.to_path_buf());
    alert.connect_response(Some("delete"), move |_, _| match std::fs::remove_file(&path) {
        Ok(()) => group.remove(&row),
        Err(e) => presets.settings.add_toast(plain_toast(&format!("Could not delete: {e}"))),
    });
    alert.present(Some(from));
}

fn ask_name(presets: &Presets, dialog: &adw::Dialog) {
    let values = match fd::parse(&buffer_text(&presets.editor.buffer())) {
        Ok(values) if !values.is_empty() => values,
        Ok(_) => {
            presets.settings.add_toast(adw::Toast::new("There are no flags to save."));
            dialog.close();
            return;
        }
        Err(e) => {
            presets.settings.add_toast(plain_toast(&format!("Fix the editor first: {e}")));
            dialog.close();
            return;
        }
    };
    let entry = gtk::Entry::builder().placeholder_text("Name").activates_default(true).build();
    let hint = gtk::Label::builder().wrap(true).xalign(0.0).css_classes(["caption", "dim-label"]).build();
    let body = gtk::Box::new(gtk::Orientation::Vertical, 6);
    body.append(&entry);
    body.append(&hint);
    let alert = adw::AlertDialog::builder()
        .heading("Save as preset")
        .body("Saves the flags in the box. Switched-off ones are left out.")
        .extra_child(&body)
        .build();
    alert.add_responses(&[("cancel", "Cancel"), ("save", "Save")]);
    alert.set_response_appearance("save", adw::ResponseAppearance::Suggested);
    alert.set_default_response(Some("save"));
    alert.set_close_response("cancel");
    alert.set_response_enabled("save", false);
    {
        let alert = alert.clone();
        entry.connect_changed(move |entry| {
            let checked = check_name(&entry.text()).map(drop);
            alert.set_response_enabled("save", checked.is_ok());
            // Nothing to complain of before anything is typed.
            hint.set_label(checked.err().filter(|_| !entry.text().is_empty()).unwrap_or_default());
        });
    }
    let over = presets.settings.clone();
    let (presets, dialog) = (presets.clone(), dialog.clone());
    alert.connect_response(Some("save"), move |_, _| {
        let text = entry.text();
        let Ok(name) = check_name(&text) else { return };
        let path = file(&presets.folder, name);
        let write = {
            let (settings, dialog, values, path, name) =
                (presets.settings.clone(), dialog.clone(), values.clone(), path.clone(), name.to_string());
            move || {
                dialog.close();
                settings.add_toast(plain_toast(&match fd::write(&path, &values) {
                    Ok(()) => format!("Saved preset “{name}”."),
                    Err(e) => format!("Could not save the preset: {e}"),
                }));
            }
        };
        if !path.exists() {
            write();
            return;
        }
        let again = adw::AlertDialog::new(Some(&format!("Replace “{name}”?")), Some("A preset has this name already."));
        offer_destructive(&again, "replace", "Replace");
        again.connect_response(Some("replace"), move |_, _| write());
        again.present(Some(&presets.settings));
    });
    alert.present(Some(&over));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_that_is_not_a_plain_file_name_is_refused() {
        for bad in ["", "   ", ".", "..", ".hidden", "a/b", "../flags", "a\\b", "a\nb", "a\0b", &"x".repeat(101)] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        assert_eq!(check_name("  PvP 2.0: low "), Ok("PvP 2.0: low"));
        assert!(check_name(&"x".repeat(100)).is_ok());
    }

    #[test]
    fn the_list_is_the_json_files_by_name() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["b.json", "a.v2.json", ".hidden.json", "c.json.new", "notes.txt"] {
            std::fs::write(dir.path().join(name), "{}").unwrap();
        }
        std::fs::create_dir(dir.path().join("d.json")).unwrap();
        let names: Vec<String> = list(dir.path()).into_iter().map(|(name, _)| name).collect();
        assert_eq!(names, ["a.v2", "b"]);
        assert_eq!(file(dir.path(), "a.v2"), dir.path().join("a.v2.json"));
        assert!(list(&dir.path().join("missing")).is_empty());
    }
}
