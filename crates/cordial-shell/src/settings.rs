//! The minimal settings fallback ADR-002 requires, so that with a broken UI
//! plugin a user can still see what is installed and turn it off without a
//! terminal. The Roblox page is configuration, here because the shell has to
//! work when nothing else does.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;

use crate::shell_config::{self, ShellConfig};
use cordial_shell::i18n::{fill, noop, tr, trn};
use cordial_shell::settings_table::{setting, Applies};

mod fastflags;
mod flag_list;
mod flag_presets;
mod frame_rate;
mod general;
mod graphics;
mod page_names;
mod plugins;
mod roblox;
mod version;

use fastflags::build_fastflags_page;
use general::build_general_page;
pub(crate) use general::send_logs_row;
use graphics::build_graphics_page;
use plugins::{add_developer_group, add_get_plugins_groups, build_plugins_page, PluginsPage};
pub(crate) use roblox::build_build_row;
use roblox::build_roblox_page;

/// Mark a row whose setting a running game does not pick up; live ones say
/// nothing (ADR-044). The key is checked against the table, so a row and the
/// table cannot disagree.
pub(crate) fn next_launch(row: &impl IsA<adw::ActionRow>) {
    let row = row.upcast_ref::<adw::ActionRow>();
    let key = row.widget_name();
    debug_assert_eq!(setting(&key).map(|s| s.applies), Some(Applies::NextLaunch), "{key} is not a next-launch setting");
    let base = row.subtitle().map(|s| s.to_string()).unwrap_or_default();
    row.set_subtitle(&if base.is_empty() { tr(NEXT_LAUNCH) } else { format!("{base} {}", tr(NEXT_LAUNCH)) });
}

const NEXT_LAUNCH: &str = noop("Applies at next launch.");

/// The small `i` button for what would make a subtitle too tall. Keep the
/// sentence that decides the choice on the row. Only for a sensitive row: GTK
/// insensitivity propagates to children, so a greyed row keeps a short reason
/// in its subtitle.
fn detail(text: &str) -> gtk::MenuButton {
    let label = gtk::Label::builder()
        .label(text)
        .wrap(true)
        // About the width of GNOME's help popovers; left-aligned because it is
        // prose.
        .max_width_chars(40)
        .xalign(0.0)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    let popover = gtk::Popover::builder().child(&label).build();
    gtk::MenuButton::builder()
        .icon_name("help-about-symbolic")
        .popover(&popover)
        .valign(gtk::Align::Center)
        // Flat, or every row grows a raised button and the page reads as a
        // toolbar. This is the styling GNOME's own inline help buttons use.
        .css_classes(["flat"])
        .tooltip_text(tr("Details"))
        .build()
}

/// The choices of a list. Each label is marked with [`noop`] where it is written.
pub(crate) fn translated(labels: &[&str]) -> gtk::StringList {
    let list = gtk::StringList::new(&[]);
    for label in labels {
        list.append(&tr(label));
    }
    list
}

/// Save, and report a failure rather than swallowing it, or the user finds out
/// one launch later.
pub fn persist(config: &Rc<RefCell<ShellConfig>>, path: &Rc<PathBuf>) {
    if let Err(e) = shell_config::save(path, &config.borrow()) {
        tracing::warn!(target: "settings", "could not save {}: {e}", path.display());
    }
}

/// The card's tint, in the user's accent colour.
pub(crate) const CARD_CSS: &str =
    "box.restart-card { background-color: alpha(@accent_bg_color, 0.2); padding: 4px 4px 4px 12px; }";

/// One line at the top of a page while a saved change waits for the running
/// game to restart (ADR-044). Hidden otherwise.
pub(crate) fn restart_card() -> adw::PreferencesGroup {
    let label = gtk::Label::builder().xalign(0.0).hexpand(true).wrap(true).build();
    let button = gtk::Button::builder()
        .label(tr("Restart"))
        .valign(gtk::Align::Center)
        .css_classes(["suggested-action"])
        .build();
    // A target before the name: the action takes a pid, and GTK warns about a
    // button that names it with none while nothing is pending.
    button.set_action_target_value(Some(&0u32.to_variant()));
    button.set_action_name(Some("win.restart-game"));
    let card = gtk::Box::builder().spacing(12).css_classes(["card", "restart-card"]).build();
    card.append(&label);
    card.append(&button);
    let group = adw::PreferencesGroup::builder().visible(false).build();
    group.add(&card);
    let weak = group.downgrade();
    let refresh = move || {
        let Some(group) = weak.upgrade() else { return glib::ControlFlow::Break };
        let pending = crate::live_settings::pending();
        group.set_visible(pending.is_some());
        if let Some(p) = pending {
            let n = p.count as u64;
            let text = trn("{n} change needs a restart", "{n} changes need a restart", n);
            label.set_label(&fill(&text, &[("n", &n)]));
            button.set_visible(p.restartable);
            button.set_action_target_value(Some(&p.pid.to_variant()));
        }
        glib::ControlFlow::Continue
    };
    refresh();
    glib::timeout_add_local(std::time::Duration::from_millis(500), refresh);
    group
}

/// Save `row`'s state into the config each time it is flipped.
fn save_switch(
    row: &adw::SwitchRow,
    config: &Rc<RefCell<ShellConfig>>,
    path: &Rc<PathBuf>,
    set: impl Fn(&mut ShellConfig, bool) + 'static,
) {
    let (config, path) = (config.clone(), path.clone());
    row.connect_active_notify(move |row| {
        set(&mut config.borrow_mut(), row.is_active());
        persist(&config, &path);
    });
}

/// [`save_switch`] for a list: `set` gets the chosen position.
fn save_combo(
    row: &adw::ComboRow,
    config: &Rc<RefCell<ShellConfig>>,
    path: &Rc<PathBuf>,
    set: impl Fn(&mut ShellConfig, u32) + 'static,
) {
    let (config, path) = (config.clone(), path.clone());
    row.connect_selected_notify(move |row| {
        set(&mut config.borrow_mut(), row.selected());
        persist(&config, &path);
    });
}

/// A toast quoting an error or a path: `AdwToast` reads markup unless told not to.
pub(crate) fn plain_toast(message: &str) -> adw::Toast {
    let toast = adw::Toast::new(message);
    toast.set_use_markup(false);
    toast
}

/// A button at the end of a row, centred so it does not stretch to the row's height.
pub(crate) fn suffix_button(row: &impl IsA<adw::ActionRow>, label: &str) -> gtk::Button {
    let button = gtk::Button::with_label(label);
    button.set_valign(gtk::Align::Center);
    row.as_ref().add_suffix(&button);
    button
}

/// Offer `cancel` or a destructive `id`. Cancel is the default and what Escape means.
pub(crate) fn offer_destructive(dialog: &adw::AlertDialog, id: &str, label: &str) {
    dialog.add_responses(&[("cancel", &tr("Cancel")), (id, label)]);
    dialog.set_response_appearance(id, adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
}

/// A dialog with nothing to decide.
fn notice(parent: &impl IsA<gtk::Widget>, heading: &str, body: &str) {
    let alert = adw::AlertDialog::new(Some(heading), Some(body));
    alert.add_response("ok", &tr("OK"));
    alert.present(Some(parent));
}

/// A file or folder picker, portal-backed under Flatpak.
pub(crate) fn choose_file(parent: &gtk::Window, title: &str, directory: bool, on_chosen: impl Fn(PathBuf) + 'static) {
    let dialog = gtk::FileDialog::builder().title(title).modal(true).build();
    let handle = move |result: Result<gtk::gio::File, glib::Error>| {
        // A dismissed dialog arrives here as an error, and it is the common
        // case rather than a fault — reporting it would mean an error message
        // every time somebody changes their mind.
        if let Ok(file) = result
            && let Some(path) = file.path()
        {
            on_chosen(path);
        }
    };
    if directory {
        dialog.select_folder(Some(parent), gtk::gio::Cancellable::NONE, handle);
    } else {
        dialog.open(Some(parent), gtk::gio::Cancellable::NONE, handle);
    }
}

/// The size this dialog asks for.
///
/// An `AdwDialog` cannot be larger than its parent window, so a smaller
/// launcher shrinks all of Settings. `window::DEFAULT_WIDTH` covers these two
/// numbers and a test there checks it.
pub(crate) const CONTENT_WIDTH: i32 = 640;
pub(crate) const CONTENT_HEIGHT: i32 = 720;

/// Why Cordial (rosemary) cannot honour the row called `name`, if it cannot.
fn rosemary_cannot(name: &str) -> Option<&'static str> {
    if name == frame_rate::NAME {
        return Some(frame_rate::ROSEMARY_CANNOT);
    }
    setting(name).and_then(|s| s.rosemary_cannot)
}

/// Grey out, or restore, the rows under `root` whose setting Cordial (rosemary)
/// cannot honour, according to the runtime stored in `game_runtime`. A row says
/// which setting it is by its widget name.
fn apply_runtime_support(root: &gtk::Widget, runtime: Option<&str>) {
    let rosemary = runtime == Some("rosemary");
    let mut next = root.first_child();
    while let Some(widget) = next {
        apply_runtime_support(&widget, runtime);
        if let Some(row) = widget.downcast_ref::<adw::ActionRow>()
            && let Some(reason) = rosemary_cannot(&row.widget_name())
        {
            // The row's own subtitle and sensitivity are kept on it while
            // it is greyed, so switching back restores both. A row can be
            // dead before this for a reason of its own.
            const KEY: &str = "cordial-original-row";
            if rosemary {
                // SAFETY: only this function sets or takes the data under `KEY`, always a
                // `(String, bool)`, and the reference is cloned before anything can drop it.
                let (original, _) = unsafe {
                    match row.data::<(String, bool)>(KEY) {
                        Some(p) => p.as_ref().clone(),
                        None => {
                            let subtitle = row.subtitle().map(|s| s.to_string()).unwrap_or_default();
                            let now = (subtitle, row.get_sensitive());
                            row.set_data(KEY, now.clone());
                            now
                        }
                    }
                };
                row.set_sensitive(false);
                row.set_subtitle(format!("{} {original}", tr(reason)).trim());
            // SAFETY: only this function sets the data under `KEY`, always a `(String, bool)`.
            } else if let Some((original, sensitive)) = unsafe { row.steal_data::<(String, bool)>(KEY) } {
                row.set_sensitive(sensitive);
                row.set_subtitle(&original);
            }
        }
        next = widget.next_sibling();
    }
}

/// Show the chosen value of every `AdwComboRow` under `root` whole.
fn show_whole_values(root: &gtk::Widget) {
    let mut next = root.first_child();
    while let Some(widget) = next {
        match widget.downcast_ref::<adw::ComboRow>() {
            Some(row) => cordial_shell::plugin_preferences::show_whole_value(row),
            None => show_whole_values(&widget),
        }
        next = widget.next_sibling();
    }
}

/// Builds the settings dialog, one `AdwPreferencesPage` each.
/// `AdwPreferencesDialog`, not the deprecated `AdwPreferencesWindow`: it is
/// presented against a parent, with no `transient_for` or `modal`.
pub fn build_preferences_window(
    parent: &impl IsA<gtk::Window>,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
) -> adw::PreferencesDialog {
    let window = adw::PreferencesDialog::builder()
        .title(tr("Settings"))
        .search_enabled(true)
        .content_width(CONTENT_WIDTH)
        .content_height(CONTENT_HEIGHT)
        .build();

    // General first, holding what people come to change. Groups share pages
    // rather than having a tab each.
    window.add(&build_general_page(config.clone(), config_path.clone()));
    window.add(&build_graphics_page(config.clone(), config_path.clone()));
    window.add(&build_roblox_page(parent, config.clone(), &config_path));
    // One page for which build runs, going back, and updating: somebody an
    // update just broke arrives with all three.
    window.add(&version::build_page(parent.as_ref(), config.clone(), config_path.clone()));
    // Only where the Quest build can run, after the pages about the phone
    // build: VR is a second way to play, not a setting of the first (ADR-053).
    if cordial_shell::vr::HOST_SUPPORTED {
        window.add(&crate::vr_settings::build_vr_page(
            &window,
            parent.upcast_ref(),
            config.clone(),
            config_path.clone(),
        ));
    }
    let config_for_flags = config.clone();
    let config_path_for_flags = config_path.clone();
    let config_for_map = config.clone();
    let PluginsPage { page: plugins, installed, master } =
        build_plugins_page(&window, config.clone(), config_path.clone());
    add_get_plugins_groups(parent, &window, config.clone(), config_path.clone(), &installed, &plugins, &master);
    add_developer_group(parent, &window, config, config_path, &plugins, &installed, &master);
    window.add(&plugins);
    window.add(&build_fastflags_page(config_for_flags, &config_path_for_flags, &window));
    // Rows the chosen runtime cannot honour are greyed with a reason (ADR-071).
    // On map, because an `AdwPreferencesDialog` has no children to walk until
    // shown.
    window.connect_map(move |dialog| {
        show_whole_values(dialog.upcast_ref());
        page_names::keep_whole(dialog.upcast_ref());
        let config = config_for_map.borrow();
        apply_runtime_support(dialog.upcast_ref(), crate::launch::effective_runtime(config.game_runtime.as_deref()));
    });

    window
}

#[cfg(test)]
mod tests;
