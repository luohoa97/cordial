//! Plugins loaded from the folder they are being written in: adding, listing and forgetting one.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::prelude::*;

use std::collections::BTreeSet;

use cordial_plugins::manifest;

use crate::settings::persist;
use crate::shell_config::{self, ShellConfig};

use super::{build_plugin_row, discover_tiers, display_name, govern, Tier};

/// "Developing a plugin" — load one from where it is being written.
///
/// **There is no separate "developer mode" switch, and that is deliberate.** A
/// switch that was on with no folders loaded would be a setting that does
/// nothing, which is the shape AGENTS.md rules out; adding a folder *is*
/// turning it on, and removing the last one turns it off. The group says so
/// rather than leaving somebody hunting for the toggle.
///
/// Each entry is one plugin's own folder -- the one with `plugin.json` in it --
/// not a folder that plugins are kept in. That is the distinction "load
/// unpacked" turns on elsewhere too, and getting it backwards would mean
/// making a containing directory to hold your one plugin, which is the
/// packaging step this removes.
pub(in crate::settings) fn add_developer_group(
    parent: &impl IsA<gtk::Window>,
    dialog: &adw::PreferencesDialog,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
    page: &adw::PreferencesPage,
    installed_group: &adw::PreferencesGroup,
    master: &adw::SwitchRow,
) {
    let group = adw::PreferencesGroup::builder()
        .title("Developing a plugin")
        .description(
            "Load a plugin from the folder you are writing it in. It is listed under Installed, \
             marked Development, and reloads as you edit. It is granted nothing until you \
             grant it, like any other. Adding or removing a folder takes effect the next time \
             you press Roblox.",
        )
        .build();
    govern(master, &group);

    const PROMPT: &str = "Choose the folder containing that plugin's plugin.json";
    let add = adw::ActionRow::builder().title("Add a plugin folder…").subtitle(PROMPT).activatable(true).build();
    {
        let config = config.clone();
        let config_path = config_path.clone();
        let parent = parent.as_ref().clone();
        let dialog = dialog.clone();
        let installed_group = installed_group.clone();
        let add_row = add.clone();
        add.connect_activated(move |_| {
            add_row.set_subtitle(PROMPT);
            let picker = gtk::FileDialog::builder().title("Plugin folder").build();
            let config = config.clone();
            let config_path = config_path.clone();
            let dialog = dialog.clone();
            let installed_group = installed_group.clone();
            let add_row = add_row.clone();
            picker.select_folder(Some(&parent), gtk::gio::Cancellable::NONE, move |result| {
                let Ok(file) = result else { return };
                let Some(path) = file.path() else { return };
                // Refused here rather than at launch, because a folder with no
                // manifest is a mistake somebody can fix while the picker is
                // still in mind -- and `discover_unpacked` would otherwise
                // report it to a log nobody is reading.
                if !path.join("plugin.json").is_file() {
                    add_row.set_subtitle(&format!(
                        "{} has no plugin.json in it. Choose the plugin's own folder.",
                        path.display()
                    ));
                    add_row.set_subtitle_lines(3);
                    return;
                }
                let text = path.display().to_string();
                {
                    let mut cfg = config.borrow_mut();
                    if cfg.unpacked_plugins.contains(&text) {
                        add_row.set_subtitle(&format!("{text} is already in the list."));
                        add_row.set_subtitle_lines(3);
                        return;
                    }
                    cfg.unpacked_plugins.push(text.clone());
                }
                persist(&config, &config_path);

                // The same row the page builds for it at startup, so a folder
                // added now can be switched, granted and removed without
                // closing the window. The first version of this added a bare
                // row with no way to remove it until the next time Settings
                // was opened.
                let profile_dir = cordial_shell::profile::dir(&config.borrow().profile).ok();
                let entries =
                    cordial_shell::plugin_listing::dev_entries(&config.borrow().unpacked_plugins, &installed_ids());
                if let Some(entry) = entries.iter().find(|e| e.dir == text) {
                    let row = build_development_row(
                        &dialog,
                        &config,
                        &config_path,
                        profile_dir.as_ref(),
                        entry,
                        &installed_group,
                    );
                    installed_group.add(&row);
                }
                add_row.set_subtitle(&format!(
                    "Added {text}. It is under Installed now and loads the next time you press Roblox."
                ));
                add_row.set_subtitle_lines(3);
            });
        });
    }
    group.add(&add);
    page.add(&group);
}

/// The ids the built-in and installed plugins hold, which a development folder
/// cannot share.
fn installed_ids() -> BTreeSet<String> {
    let (system, user, _) = discover_tiers(&manifest::system_plugin_root(), &manifest::plugin_root());
    system.iter().chain(user.iter()).map(|p| p.manifest.id.clone()).collect()
}

/// One development folder's row on the Installed list.
///
/// A folder that loads gets the full plugin row, marked Development. One that
/// does not -- deleted since it was added, a manifest that no longer parses,
/// an id somebody else already holds -- still gets a row, with the reason,
/// because the alternative is a list entry that vanishes from the page while
/// staying in `shell.json`, which is a thing nobody can remove. Either way it
/// carries the remove control, and no update or uninstall, because neither
/// exists for a folder.
pub(super) fn build_development_row(
    dialog: &adw::PreferencesDialog,
    config: &Rc<RefCell<ShellConfig>>,
    config_path: &Rc<PathBuf>,
    profile_dir: Option<&PathBuf>,
    entry: &cordial_shell::plugin_listing::DevEntry,
    group: &adw::PreferencesGroup,
) -> adw::PreferencesRow {
    use cordial_shell::plugin_listing::{DevState, Shadowing};

    let (row, name): (adw::PreferencesRow, String) = match &entry.state {
        DevState::Loaded(plugin) => {
            let expander = build_plugin_row(dialog, plugin, profile_dir, &plugin.dir, group, Tier::Development, None);
            let name = display_name(plugin);
            (expander.clone().upcast(), name)
        }
        DevState::Unusable(_) | DevState::Shadowed { .. } => {
            let reason = match &entry.state {
                DevState::Unusable(why) => format!("Not loaded: {why}"),
                DevState::Shadowed { id, by: Shadowing::Installed } => format!(
                    "Not used: a built-in or installed plugin already has the id {id}. Remove \
                     that one, or change the id here."
                ),
                DevState::Shadowed { id, by: Shadowing::EarlierFolder } => {
                    format!("Not used: an earlier folder in this list already has the id {id}.")
                }
                DevState::Loaded(_) => unreachable!(),
            };
            let name = Path::new(&entry.dir)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| entry.dir.clone());
            let action = adw::ActionRow::builder()
                .title(&name)
                .subtitle(cordial_shell::plugin_listing::dev_subtitle(&entry.dir, &reason))
                .build();
            action.set_subtitle_lines(4);
            let tag = gtk::Label::new(Some("Development"));
            tag.add_css_class("accent");
            tag.add_css_class("caption");
            tag.set_valign(gtk::Align::Center);
            action.add_suffix(&tag);
            (action.clone().upcast(), name)
        }
    };

    let remove = gtk::Button::from_icon_name("list-remove-symbolic");
    remove.set_valign(gtk::Align::Center);
    remove.add_css_class("flat");
    remove.set_tooltip_text(Some("Stop loading this folder. The folder is kept."));
    remove.update_property(&[gtk::accessible::Property::Label("Stop loading this plugin folder")]);
    if let Some(expander) = row.downcast_ref::<adw::ExpanderRow>() {
        expander.add_suffix(&remove);
    } else if let Some(action) = row.downcast_ref::<adw::ActionRow>() {
        action.add_suffix(&remove);
    }
    {
        let dialog = dialog.clone();
        let config = config.clone();
        let config_path = config_path.clone();
        let group = group.clone();
        let row = row.clone();
        let dir = entry.dir.clone();
        remove.connect_clicked(move |_| {
            confirm_remove_dev_folder(&dialog, &config, &config_path, &group, &row, &name, &dir);
        });
    }
    row
}

/// Ask, then take the folder out of Cordial's list. Never touches the folder.
///
/// **Applies at the next launch, and the dialog says so.** `unpacked_plugins`
/// is classified next-launch in `live.rs` (ADR-044): the folder list is an
/// environment variable of the client, and the hot-swap reconciler is built
/// never to see unpacked plugins (ADR-038). A client already running keeps the
/// plugin until it exits; saying "removed" without that would be the stub that
/// reports success.
fn confirm_remove_dev_folder(
    window: &adw::PreferencesDialog,
    config: &Rc<RefCell<ShellConfig>>,
    config_path: &Rc<PathBuf>,
    group: &adw::PreferencesGroup,
    row: &adw::PreferencesRow,
    name: &str,
    dir: &str,
) {
    let alert = adw::AlertDialog::builder()
        .heading(format!("Stop loading {name}?"))
        .body(format!(
            "Cordial forgets this folder. The folder itself and everything in it is kept:\n\n{dir}\n\n\
             What you allowed the plugin to do stays on this profile. A game that is already \
             running keeps the plugin until you quit it; it is gone the next time you press Roblox."
        ))
        .build();
    alert.add_response("cancel", "Cancel");
    alert.add_response("remove", "Stop Loading");
    alert.set_default_response(Some("cancel"));
    alert.set_close_response("cancel");

    let window_for_error = window.clone();
    let config = config.clone();
    let config_path = config_path.clone();
    let group = group.clone();
    let row = row.clone();
    let dir = dir.to_string();
    alert.connect_response(None, move |alert, response| {
        if response == "remove" {
            let mut next = config.borrow().unpacked_plugins.clone();
            // Already gone from the list (removed from a second window, or the
            // file edited by hand): the row has nothing left to represent.
            if !cordial_shell::plugin_listing::remove_folder(&mut next, &dir) {
                group.remove(&row);
            } else {
                let previous = std::mem::replace(&mut config.borrow_mut().unpacked_plugins, next);
                match shell_config::save(&config_path, &config.borrow()) {
                    Ok(()) => group.remove(&row),
                    Err(e) => {
                        // Put back what is on disk, and say so: a row that
                        // disappears while `shell.json` still lists the folder
                        // would come back next launch with no explanation.
                        config.borrow_mut().unpacked_plugins = previous;
                        tracing::warn!(target: "settings", "could not save {}: {e}", config_path.display());
                        let failed = adw::AlertDialog::builder()
                            .heading("Could not remove it")
                            .body(format!("Cordial could not save its settings: {e}"))
                            .build();
                        failed.add_response("ok", "OK");
                        failed.present(Some(&window_for_error));
                    }
                }
            }
        }
        alert.close();
    });
    alert.present(Some(window));
}
