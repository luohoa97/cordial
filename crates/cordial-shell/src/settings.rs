//! The minimal settings fallback ADR-002 requires, so that with a broken UI
//! plugin a user can still see what is installed and turn it off, without a
//! terminal.
//!
//! An `AdwPreferencesDialog`, one `AdwPreferencesPage` per tab. The Roblox page
//! is configuration rather than fallback, and is in the shell because the shell
//! has to work when nothing else does.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;

use crate::shell_config::{self, ShellConfig};
use cordial_shell::settings_table::{setting, Applies};

mod fastflags;
mod frame_rate;
mod general;
mod page_names;
mod plugins;
mod roblox;

use fastflags::build_fastflags_page;
use general::{add_appearance_groups, build_general_page};
use plugins::{add_developer_group, add_get_plugins_groups, build_plugins_page, PluginsPage};
pub(crate) use roblox::build_build_row;
use roblox::build_roblox_page;

/// Mark a row whose setting a running game does not pick up.
///
/// Live settings say nothing (ADR-044); a row that changes nothing until the
/// client restarts has to say so, or it is a control that appears to do nothing.
/// The row's key is checked against the table so a row cannot claim to be
/// next-launch while the table says it is live, or the reverse.
fn next_launch(row: &impl IsA<adw::ActionRow>) {
    let row = row.upcast_ref::<adw::ActionRow>();
    let key = row.widget_name();
    debug_assert_eq!(setting(&key).map(|s| s.applies), Some(Applies::NextLaunch), "{key} is not a next-launch setting");
    let base = row.subtitle().map(|s| s.to_string()).unwrap_or_default();
    row.set_subtitle(&if base.is_empty() { NEXT_LAUNCH.to_string() } else { format!("{base} {NEXT_LAUNCH}") });
}

const NEXT_LAUNCH: &str = "Applies at next launch.";

/// The small `i` button for what a row cannot afford to say in its subtitle.
///
/// A subtitle is shown whole however long it is, so a long one makes a tall
/// row, twice as tall at twice the text size. Keep the sentence that changes what you pick on the
/// row and put the explanation here.
///
/// **Only for a sensitive row.** GTK insensitivity propagates to children, so
/// the button cannot be pressed on a greyed-out one; such a row keeps a short
/// reason in its subtitle.
fn detail(text: &str) -> gtk::MenuButton {
    let label = gtk::Label::builder()
        .label(text)
        .wrap(true)
        // Roughly the width of the popover GNOME's own help buttons produce.
        // Left-aligned rather than centred: this is prose, and centred prose
        // in a tooltip-sized box is harder to read than the same words in a
        // ragged-right block.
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
        .tooltip_text("Details")
        .build()
}

/// Save, and say so on stderr rather than swallowing the error.
///
/// A settings window that accepts a choice and silently fails to keep it is the
/// worst of the three possible behaviours, because the user finds out one
/// launch later and blames the launch.
pub fn persist(config: &Rc<RefCell<ShellConfig>>, path: &Rc<PathBuf>) {
    if let Err(e) = shell_config::save(path, &config.borrow()) {
        tracing::warn!(target: "settings", "could not save {}: {e}", path.display());
    }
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

/// A button at the end of a row, centred so it does not stretch to the row's height.
pub(crate) fn suffix_button(row: &impl IsA<adw::ActionRow>, label: &str) -> gtk::Button {
    let button = gtk::Button::with_label(label);
    button.set_valign(gtk::Align::Center);
    row.as_ref().add_suffix(&button);
    button
}

/// Offer `cancel` or a destructive `id`. Cancel is the default and what Escape means.
fn offer_destructive(dialog: &adw::AlertDialog, id: &str, label: &str) {
    dialog.add_responses(&[("cancel", "Cancel"), (id, label)]);
    dialog.set_response_appearance(id, adw::ResponseAppearance::Destructive);
    dialog.set_default_response(Some("cancel"));
    dialog.set_close_response("cancel");
}

/// A dialog with nothing to decide.
fn notice(parent: &impl IsA<gtk::Widget>, heading: &str, body: &str) {
    let alert = adw::AlertDialog::new(Some(heading), Some(body));
    alert.add_response("ok", "OK");
    alert.present(Some(parent));
}

/// A file or folder picker, portal-backed under Flatpak.
///
/// `GtkFileDialog` rather than `GtkFileChooserNative`: the latter is deprecated
/// as of GTK 4.10, which is this project's floor anyway.
pub(crate) fn choose_file(parent: &gtk::Window, title: &str, directory: bool, on_chosen: impl Fn(PathBuf) + 'static) {
    let dialog = gtk::FileDialog::builder().title(title).modal(true).build();
    let handle = move |result: Result<gtk::gio::File, glib::Error>| {
        // A dismissed dialog arrives here as an error, and it is the common
        // case rather than a fault — reporting it would mean an error message
        // every time somebody changes their mind.
        if let Ok(file) = result {
            if let Some(path) = file.path() {
                on_chosen(path);
            }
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
/// Taller than libadwaita's default, which was chosen for the Roblox page's two
/// rows and cut the Updates page off mid-switch: its warning row appears
/// exactly when both download switches are off, and a warning below the fold is
/// a warning nobody is shown.
///
/// **A request, and one the launcher has to be big enough to grant.** An
/// `AdwDialog` is presented inside its parent window and cannot be larger than
/// it, so a launcher smaller than this silently shrinks the whole of Settings
/// instead -- which is how every page of it came to be reported as cramped.
/// `window::DEFAULT_WIDTH` is set from these two numbers and a test in that
/// module fails if it stops covering them.
pub(crate) const CONTENT_WIDTH: i32 = 640;
pub(crate) const CONTENT_HEIGHT: i32 = 720;

/// Grey out, or restore, the rows under `root` whose setting Cordial (rosemary)
/// cannot honour, according to the runtime stored in `game_runtime`. A row says
/// which setting it is by its widget name.
fn apply_runtime_support(root: &gtk::Widget, runtime: Option<&str>) {
    let rosemary = runtime == Some("rosemary");
    let mut next = root.first_child();
    while let Some(widget) = next {
        apply_runtime_support(&widget, runtime);
        if let Some(row) = widget.downcast_ref::<adw::ActionRow>() {
            if let Some(reason) = setting(&row.widget_name()).and_then(|s| s.rosemary_cannot) {
                // The row's own subtitle and sensitivity are kept on it while
                // it is greyed, so switching back restores both. A row can be
                // dead before this, such as MangoHud's without its layer.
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
                    row.set_subtitle(format!("{reason} {original}").trim());
                // SAFETY: only this function sets the data under `KEY`, always a `(String, bool)`.
                } else if let Some((original, sensitive)) = unsafe { row.steal_data::<(String, bool)>(KEY) } {
                    row.set_sensitive(sensitive);
                    row.set_subtitle(&original);
                }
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

/// Builds the settings dialog: General, Roblox, Updates, Version, Plugins, FastFlags, one
/// `AdwPreferencesPage` each.
///
/// **`AdwPreferencesDialog`, not `AdwPreferencesWindow`.** The window form has
/// been deprecated since libadwaita 1.6 and the compiler had been saying so on
/// every build -- eleven warnings across this module and
/// `plugin_preferences.rs`, read past all session.
///
/// The difference is not cosmetic. An `AdwDialog` is adaptive: it floats over
/// the parent on a wide screen and becomes a bottom sheet on a narrow one,
/// which is what the platform now expects of transient in-app content. It also
/// takes no `transient_for` and no `modal` -- it is presented *against* a
/// parent widget instead, so those builder calls go away rather than moving.
pub fn build_preferences_window(
    parent: &impl IsA<gtk::Window>,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
) -> adw::PreferencesDialog {
    let window = adw::PreferencesDialog::builder()
        .title("Settings")
        .search_enabled(false)
        .content_width(CONTENT_WIDTH)
        .content_height(CONTENT_HEIGHT)
        .build();

    // First, because it holds what people come here to change. The Roblox page
    // was, while it held the build; that is on the Version page now.
    //
    // **Five pages where there were seven**, reported as "why are there so many
    // tabs". Appearance held two groups and Get Plugins three; neither was a
    // destination, and a tab per group makes somebody hunt through seven pages
    // for the one row they came to change.
    let general = build_general_page(config.clone(), config_path.clone());
    add_appearance_groups(&general, config.clone(), config_path.clone());
    window.add(&general);
    window.add(&build_roblox_page(parent, config.clone()));
    window.add(&crate::updater::build_update_page(config.clone(), config_path.clone()));
    // Beside Updates, because the question it answers -- which build, and can I
    // go back -- is the one somebody an update just broke arrives with.
    window.add(&crate::roblox_versions::build_version_page(parent.as_ref(), config.clone(), (*config_path).clone()));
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
    let config_for_map = config.clone();
    let PluginsPage { page: plugins, installed, master } =
        build_plugins_page(&window, config.clone(), config_path.clone());
    add_get_plugins_groups(parent, &window, config.clone(), config_path.clone(), &installed, &plugins, &master);
    add_developer_group(parent, &window, config, config_path, &plugins, &installed, &master);
    window.add(&plugins);
    window.add(&build_fastflags_page(config_for_flags, &window));
    // Rows the chosen runtime cannot honour are greyed with a reason, never
    // left to save a value that changes nothing (ADR-071). On map and not
    // here: an `AdwPreferencesDialog` has no children to walk until it is
    // shown, so a walk now found none and greyed nothing.
    window.connect_map(move |dialog| {
        show_whole_values(dialog.upcast_ref());
        page_names::keep_whole(dialog.upcast_ref());
        let config = config_for_map.borrow();
        apply_runtime_support(dialog.upcast_ref(), crate::launch::effective_runtime(config.game_runtime.as_deref()));
    });

    window
}

#[cfg(test)]
mod tests {
    use super::*;
    use cordial_shell::settings_table::SETTINGS;

    fn rows(under: &gtk::Widget, found: &mut Vec<adw::PreferencesRow>) {
        let mut next = under.first_child();
        while let Some(widget) = next {
            found.extend(widget.downcast_ref::<adw::PreferencesRow>().cloned());
            rows(&widget, found);
            next = widget.next_sibling();
        }
    }

    fn all_of<T: IsA<gtk::Widget>>(under: &gtk::Widget) -> Vec<T> {
        let mut found = Vec::new();
        let mut next = under.first_child();
        while let Some(widget) = next {
            found.extend(widget.downcast_ref::<T>().cloned());
            found.extend(all_of::<T>(&widget));
            next = widget.next_sibling();
        }
        found
    }

    fn pump(ms: u64) {
        let until = std::time::Instant::now() + std::time::Duration::from_millis(ms);
        while std::time::Instant::now() < until {
            glib::MainContext::default().iteration(false);
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    /// At the usual text size and at twice it, on every page: the dialog fits
    /// its window and every row says which value is chosen.
    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn settings_open_on_general_fit_and_show_every_value_whole() {
        adw::init().unwrap();
        for text in [96, 192] {
            gtk::Settings::default().unwrap().set_gtk_xft_dpi(text * 1024);
            let parent = adw::Window::builder().default_width(1024).default_height(800).build();
            let config = Rc::new(RefCell::new(ShellConfig::default()));
            let dialog = build_preferences_window(&parent, config, Rc::new("/nonexistent/shell.json".into()));
            parent.present();
            dialog.present(Some(&parent));
            pump(600);
            assert_eq!(dialog.visible_page_name().as_deref(), Some("general"));
            for page in ["general", "roblox", "updates", "version", "vr", "plugins", "fastflags"] {
                dialog.set_visible_page_name(page);
                if dialog.visible_page_name().as_deref() != Some(page) {
                    assert_eq!(page, "vr", "every other page is always there");
                    continue;
                }
                pump(400);
                let shown = dialog.visible_page().unwrap();
                for row in all_of::<adw::ComboRow>(shown.upcast_ref()) {
                    let chosen = row.selected_item().and_downcast::<gtk::StringObject>().unwrap().string();
                    let labels = all_of::<gtk::Label>(row.upcast_ref());
                    let value = labels.iter().find(|l| l.is_mapped() && l.label() == chosen);
                    let value = value.unwrap_or_else(|| panic!("{} does not show {chosen}", row.title()));
                    assert!(!value.layout().is_ellipsized(), "{}: {chosen} is cut", row.title());
                }
                for row in all_of::<adw::ActionRow>(shown.upcast_ref()) {
                    for label in all_of::<gtk::Label>(row.upcast_ref()) {
                        let cut = label.is_mapped() && label.layout().is_ellipsized();
                        assert!(!cut, "{page} at {text}: \"{}\" is cut", label.label());
                    }
                }
                // Not what the dialog says it needs: it hides that it is too small.
                let sheet = dialog.child().unwrap();
                let mut content: Vec<gtk::Widget> =
                    all_of::<gtk::Label>(sheet.upcast_ref()).into_iter().map(Cast::upcast).collect();
                content.extend(all_of::<gtk::Button>(sheet.upcast_ref()).into_iter().map(Cast::upcast));
                // An entry row also places the title it is not showing.
                content.retain(|w| w.is_mapped() && w.ancestor(adw::EntryRow::static_type()).is_none());
                for widget in &content {
                    let at = widget.compute_bounds(&sheet).unwrap();
                    let fits = at.x() + at.width() <= sheet.width() as f32 + 1.0;
                    assert!(fits, "{page} at {text}: {widget:?} {:?} goes past the edge: {at:?}", widget.css_classes());
                }
            }

            // A pasted list is the whole document: there is nothing before it.
            let page = dialog.visible_page().unwrap();
            let editor = all_of::<gtk::TextView>(page.upcast_ref()).remove(0);
            editor.buffer().insert_at_cursor(r#"{"FFlagA": "True"}"#);
            assert!(all_of::<gtk::Label>(page.upcast_ref()).iter().any(|l| l.label() == "1 override."));
            dialog.force_close();
            parent.destroy();
        }
    }

    /// The page names at the bottom stay whole at large text and in a narrow
    /// window, and keep to one equal-width row wherever that row holds them.
    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn page_names_are_whole_at_every_text_size() {
        adw::init().unwrap();
        for (text, width) in [(96, 1024), (96, 360), (144, 1024), (144, 360), (192, 1024), (192, 360)] {
            gtk::Settings::default().unwrap().set_gtk_xft_dpi(text * 1024);
            let parent = adw::Window::builder().default_width(width).default_height(800).build();
            let config = Rc::new(RefCell::new(ShellConfig::default()));
            let dialog = build_preferences_window(&parent, config, Rc::new("/nonexistent/shell.json".into()));
            parent.present();
            dialog.present(Some(&parent));
            pump(600);
            let bar = all_of::<adw::ViewSwitcherBar>(dialog.upcast_ref()).remove(0);
            let switcher = all_of::<adw::ViewSwitcher>(bar.upcast_ref()).remove(0);
            let names: Vec<gtk::Label> =
                all_of::<gtk::Label>(switcher.upcast_ref()).into_iter().filter(|l| l.is_mapped()).collect();
            assert!(names.len() >= 6, "{} page names at {text}", names.len());
            let mut rows: Vec<i32> = Vec::new();
            for name in &names {
                assert!(!name.layout().is_ellipsized(), "{} is cut at {text} in {width}", name.label());
                let at = name.compute_bounds(&switcher).unwrap();
                assert!(at.x() >= 0.0 && at.x() + at.width() <= switcher.width() as f32, "{} {at:?}", name.label());
                assert!(at.y() + at.height() <= switcher.height() as f32, "{} is below the bar", name.label());
                if !rows.iter().any(|y| (y - at.y() as i32).abs() < 8) {
                    rows.push(at.y() as i32);
                }
            }
            if text == 96 && width == 1024 {
                assert_eq!(rows.len(), 1, "a second row where one does");
            }
            dialog.force_close();
            parent.destroy();
        }
    }

    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn a_setting_rosemary_cannot_honour_has_a_row_that_greys_out_and_comes_back() {
        adw::init().unwrap();
        let parent = gtk::Window::new();
        let config = Rc::new(RefCell::new(ShellConfig::default()));
        let dialog = build_preferences_window(&parent, config, Rc::new("/nonexistent/shell.json".into()));
        // A dialog has no children to find until it is shown.
        parent.present();
        dialog.present(Some(&parent));
        let mut all = Vec::new();
        rows(dialog.upcast_ref(), &mut all);

        // A row with no name of its own answers with its type's, `AdwSwitchRow`.
        for name in all.iter().map(|r| r.widget_name()).filter(|n| !n.starts_with("Adw")) {
            assert!(setting(&name).is_some(), "a row is named {name}, which is not a setting");
        }
        // As on a PC without MangoHud's layer, whatever this one has.
        let dead = all.iter().find(|r| r.widget_name() == "mangohud").unwrap();
        dead.set_sensitive(false);
        for s in SETTINGS {
            let Some(reason) = s.rosemary_cannot else { continue };
            let row = all.iter().find(|r| r.widget_name() == s.key);
            let row = row.unwrap_or_else(|| panic!("{} has no row to grey out", s.key));
            let row = row.downcast_ref::<adw::ActionRow>().expect("only an ActionRow has a subtitle for the reason");
            // Not always sensitive: MangoHud's is not without its layer.
            let before = (row.subtitle(), row.get_sensitive());
            apply_runtime_support(dialog.upcast_ref(), Some("rosemary"));
            assert!(!row.get_sensitive() && row.subtitle().unwrap().starts_with(reason), "{}", s.key);
            apply_runtime_support(dialog.upcast_ref(), None);
            assert_eq!((row.subtitle(), row.get_sensitive()), before, "{}", s.key);
        }

        assert!(!dead.get_sensitive(), "switching runtimes brought a dead switch to life");

        // Already chosen when Settings opens: nothing here touches the runtime,
        // so the dialog has to grey the rows itself. In this test because GTK
        // may only be used from the thread that initialised it.
        dialog.force_close();
        let config = ShellConfig { game_runtime: Some("rosemary".into()), ..Default::default() };
        let config = Rc::new(RefCell::new(config));
        let dialog = build_preferences_window(&parent, config, Rc::new("/nonexistent/shell.json".into()));
        dialog.present(Some(&parent));
        let mut all = Vec::new();
        rows(dialog.upcast_ref(), &mut all);
        for s in SETTINGS {
            let Some(reason) = s.rosemary_cannot else { continue };
            let row = all.iter().find(|r| r.widget_name() == s.key).and_then(|r| r.downcast_ref::<adw::ActionRow>());
            let row = row.unwrap_or_else(|| panic!("{} has no row to grey out", s.key));
            assert!(!row.get_sensitive() && row.subtitle().unwrap().starts_with(reason), "{} at open", s.key);
        }
    }
}
