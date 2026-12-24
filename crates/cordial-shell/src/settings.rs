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
    // A row limited to N lines is limited to N+1 now; without this the note is
    // the first thing ellipsised.
    let lines = row.subtitle_lines();
    if lines > 0 {
        row.set_subtitle_lines(lines + 1);
    }
}

const NEXT_LAUNCH: &str = "Applies at next launch.";

/// The small `i` button for what a row cannot afford to say in its subtitle.
///
/// A subtitle is a fixed number of lines: past it the text is cut off and the
/// row's control squeezed. Keep the sentence that changes what you pick on the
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
                // The original subtitle is kept on the row so switching back
                // restores it exactly.
                const KEY: &str = "cordial-original-subtitle";
                let original: String = unsafe {
                    match row.data::<String>(KEY) {
                        Some(p) => p.as_ref().clone(),
                        None => {
                            let now = row.subtitle().map(|s| s.to_string()).unwrap_or_default();
                            row.set_data(KEY, now.clone());
                            now
                        }
                    }
                };
                if rosemary {
                    row.set_sensitive(false);
                    row.set_subtitle_lines(0);
                    row.set_subtitle(format!("{reason} {original}").trim());
                } else {
                    row.set_sensitive(true);
                    row.set_subtitle(&original);
                }
            }
        }
        next = widget.next_sibling();
    }
}

/// Builds the settings dialog: Roblox, Updates, Version, General, Plugins, FastFlags, one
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

    // First, because it is the one that has to be right before anything else
    // in this window matters: without a build there is nothing to launch, and
    // a renderer preference for a client that cannot start is decoration.
    window.add(&build_roblox_page(parent, config.clone()));
    // Second, next to the page about the build it is about.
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
    // **Five pages where there were seven**, reported as "why are there so many
    // tabs". Appearance held two groups and Get Plugins three; neither was a
    // destination, and a tab per group makes somebody hunt through seven pages
    // for the one row they came to change.
    let general = build_general_page(config.clone(), config_path.clone());
    add_appearance_groups(&general, config.clone(), config_path.clone());
    window.add(&general);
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
        for s in SETTINGS {
            let Some(reason) = s.rosemary_cannot else { continue };
            let row = all.iter().find(|r| r.widget_name() == s.key);
            let row = row.unwrap_or_else(|| panic!("{} has no row to grey out", s.key));
            let row = row.downcast_ref::<adw::ActionRow>().expect("only an ActionRow has a subtitle for the reason");
            let before = row.subtitle();
            apply_runtime_support(dialog.upcast_ref(), Some("rosemary"));
            assert!(!row.get_sensitive() && row.subtitle().unwrap().starts_with(reason), "{}", s.key);
            apply_runtime_support(dialog.upcast_ref(), None);
            assert!(row.get_sensitive() && row.subtitle() == before, "{}", s.key);
        }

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
