//! The window's menu, its actions and their shortcuts.

use libadwaita as adw;
use libadwaita::{glib, gtk};
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use crate::settings;
use crate::shell_config::{ServerChoice, ShellConfig};
use cordial_shell::profile;
use super::browser_join::PendingJoin;
use super::{DEFAULT_HEIGHT, Mode, build};
use super::start_game::{LaunchLifecycle, activate_roblox};

pub(super) fn primary_menu_button() -> gtk::MenuButton {
    // The primary menu holds Settings (GNOME HIG), not a gear button.
    let primary_menu = gtk::gio::Menu::new();
    // The trailing `::` gives the action an empty string target, meaning the
    // first page. Naming it with no target logs a type mismatch and does
    // nothing.
    primary_menu.append(Some("_Settings"), Some("win.settings::"));
    // The one report screen. The About dialog and the launcher's X11 notice
    // open the same thing; see `report.rs`.
    primary_menu.append(Some("_Report a Problem"), Some(crate::x11_notice::REPORT_ACTION));
    primary_menu.append(Some("_About Cordial"), Some("win.about"));
    gtk::MenuButton::builder()
        .child(&crate::landing::glyph(crate::landing::Glyph::Menu))
        .css_classes(["flat"])
        .tooltip_text("Main Menu")
        .menu_model(&primary_menu)
        .primary(true)
        .build()
}

/// Ask once whether to fetch the newest build; the caller says when.
pub(super) fn offer_newest_build(window: &adw::Window, update_button: &gtk::Button) {
    let window = window.clone();
    let update_button = update_button.clone();
    glib::idle_add_local_once(move || {
        let dialog = adw::AlertDialog::builder()
            .heading("Cordial now keeps its own copy of Roblox")
            .body(
                "Cordial copied the Roblox build Sober had. From now on it changes when you \
                     update it here, not when Sober does. Roblox refuses builds that are too \
                     old, so check now whether there is a newer one.",
            )
            .build();
        dialog.add_response("later", "Not Now");
        dialog.add_response("check", "Check for Updates");
        dialog.set_response_appearance("check", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("check"));
        dialog.set_close_response("later");
        dialog.connect_response(None, move |_, response| {
            if response == "check" {
                update_button.emit_clicked();
            }
        });
        dialog.present(Some(&window));
    });
}

pub(super) fn settings_action(
    window: &adw::Window,
    config: &Rc<RefCell<ShellConfig>>,
    config_path: &Rc<PathBuf>,
    refresh_profile_row: Rc<dyn Fn()>,
) -> gtk::gio::SimpleAction {
    // An action, because a busy-profile refusal also offers Settings;
    // `AdwWindow` has no action map, hence the group. The string is the page to
    // open on.
    let settings_action = gtk::gio::SimpleAction::new("settings", Some(glib::VariantTy::STRING));
    let window_for_settings = window.clone();
    let (config, config_path) = (config.clone(), config_path.clone());
    settings_action.connect_activate(move |_, page| {
        let settings = settings::build_preferences_window(&window_for_settings, config.clone(), config_path.clone());
        if let Some(name) = page.and_then(|p| p.str()).filter(|n| !n.is_empty()) {
            // `updates` was a page of its own until it moved onto Version.
            settings.set_visible_page_name(if name == "updates" { "version" } else { name });
        }
        // The Version page can pin the profile the launcher row describes.
        let refresh = refresh_profile_row.clone();
        settings.connect_closed(move |_| refresh());
        // Make room first: an `AdwDialog` cannot be larger than its parent and
        // a saved small size would crush Settings. Not while maximised or
        // fullscreen, where the size is the compositor's.
        if !window_for_settings.is_maximized() && !window_for_settings.is_fullscreen() {
            let (w, h) = (window_for_settings.default_width(), window_for_settings.default_height());
            if w < settings::CONTENT_WIDTH || h < settings::CONTENT_HEIGHT {
                window_for_settings.set_default_size(w.max(SETTINGS_WIDTH), h.max(DEFAULT_HEIGHT));
            }
        }
        // An `AdwDialog` is presented against a parent *widget*, not shown as
        // a window of its own. That is what lets it become a bottom sheet on a
        // narrow screen instead of a floating box too wide to fit.
        settings.present(Some(&window_for_settings));
    });
    settings_action
}

pub(super) fn profile_action(profile_button: gtk::MenuButton) -> gtk::gio::SimpleAction {
    // The busy-profile dialog reaches the profile switcher through this.
    let profile_action = gtk::gio::SimpleAction::new("profile", None);
    // Open the menu, not merely focus the button, which looks like nothing
    // happened. Deferred to idle because the caller is usually a dialog still
    // tearing down, and a popover does not open under a closing modal.
    profile_action.connect_activate(move |_, _| {
        let button = profile_button.clone();
        button.grab_focus();
        glib::idle_add_local_once(move || button.popup());
    });
    profile_action
}

pub(super) fn fullscreen_action(window: &adw::Window) -> gtk::gio::SimpleAction {
    // F11 rather than a header button, which would vanish in fullscreen when
    // needed to come back.
    let fullscreen_action = gtk::gio::SimpleAction::new("fullscreen", None);
    let window_for_fullscreen = window.clone();
    fullscreen_action.connect_activate(move |_, _| {
        let on = !window_for_fullscreen.is_fullscreen();
        if on {
            window_for_fullscreen.fullscreen();
        } else {
            window_for_fullscreen.unfullscreen();
        }
    });
    fullscreen_action
}

/// Play, Home and "Play in VR": the three actions that start a game.
pub(super) fn launch_actions(
    window: &adw::Window,
    toasts: &adw::ToastOverlay,
    config: &Rc<RefCell<ShellConfig>>,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
) -> (gtk::gio::SimpleAction, gtk::gio::SimpleAction, gtk::gio::SimpleAction) {
    // Play as an action, also activated by the button, so tests can press it
    // without synthesising input (AGENTS.md). Not a second launch path.
    let launch_action = gtk::gio::SimpleAction::new("launch", None);
    {
        let window = window.clone();
        let toasts = toasts.clone();
        let config = config.clone();
        let join = join.clone();
        let lifecycle = lifecycle.clone();
        launch_action.connect_activate(move |_, _| {
            // Re-queueing gives the entry a new `Rc`, by which a late account
            // lookup is rejected; before anything can return, keeping the URL
            // for a retry.
            join.invalidate_lookup(&config.borrow().profile);
            activate_roblox(&window.clone().upcast(), &toasts, &config, &join, &lifecycle, Mode::Phone);
        });
    }

    // Home, where Play is for a game: Roblox by itself, with a `PendingJoin` of
    // its own so a waiting link is neither carried nor used up. A running
    // lookup is told as for Play, or it would start a second client.
    let home_action = gtk::gio::SimpleAction::new("home", None);
    {
        let window = window.clone();
        let toasts = toasts.clone();
        let config = config.clone();
        let join = join.clone();
        let lifecycle = lifecycle.clone();
        home_action.connect_activate(move |_, _| {
            join.invalidate_lookup(&config.borrow().profile);
            let none = PendingJoin::new();
            activate_roblox(&window.clone().upcast(), &toasts, &config, &none, &lifecycle, Mode::Phone);
        });
    }

    // "Play in VR", as an action: the same call Settings → VR's button makes,
    // reachable by name, so the page does not hold the window's internals and
    // there is still one launch path.
    let launch_vr_action = gtk::gio::SimpleAction::new("launch-vr", None);
    {
        let window = window.clone();
        let toasts = toasts.clone();
        let config = config.clone();
        let join = join.clone();
        let lifecycle = lifecycle.clone();
        launch_vr_action.connect_activate(move |_, _| {
            // As Play: a lookup answering later would start a second game.
            join.invalidate_lookup(&config.borrow().profile);
            activate_roblox(&window.clone().upcast(), &toasts, &config, &join, &lifecycle, Mode::Vr);
        });
    }
    (launch_action, home_action, launch_vr_action)
}

pub(super) fn join_action(
    window: &adw::Window,
    toasts: &adw::ToastOverlay,
    config: &Rc<RefCell<ShellConfig>>,
    join: &PendingJoin,
) -> gtk::gio::SimpleAction {
    // Join what was pasted into the bar: parsed by `deep_link::from_pasted`,
    // queued and started through `win.launch`, the same path as a desktop link.
    // The log names the place and whether a server code rode along, never the
    // code or the pasted text. A named action so that
    // `CORDIAL_SHELL_PRESENT=join=...` can drive it; plugins cannot reach
    // window actions (ADR-003, ADR-007).
    let join_action = gtk::gio::SimpleAction::new("join", Some(glib::VariantTy::STRING));
    {
        let window = window.clone();
        let toasts = toasts.clone();
        let config = config.clone();
        let join = join.clone();
        join_action.connect_activate(move |_, text| {
            let text = text.and_then(|t| t.str()).unwrap_or_default();
            match crate::deep_link::from_pasted(text) {
                Ok(pasted) => {
                    match pasted.place_id {
                        Some(place) => tracing::debug!(
                            target: "launch",
                            "join box: place {place}{}",
                            if pasted.private_server { " with a private server code" } else { "" }
                        ),
                        None => tracing::debug!(target: "launch", "join box: a Roblox link"),
                    }
                    join.queue(pasted.url);
                    // A private server is the only one of its kind, and a `roblox:`
                    // link may name its server.
                    let place = pasted
                        .place_id
                        .filter(|_| !pasted.private_server && config.borrow().server == ServerChoice::FewestPlayers);
                    match place {
                        Some(place) => join.find_emptiest(&window, &config, place),
                        None => {
                            let _ = WidgetExt::activate_action(&window, "win.launch", None);
                        }
                    }
                }
                Err(why) => {
                    tracing::warn!(target: "launch", "join box refused: {why}");
                    let toast = adw::Toast::new(&format!("Not joined: {why}."));
                    toast.set_use_markup(false);
                    toasts.add_toast(toast);
                }
            }
        });
    }
    join_action
}

pub(super) fn report_action(window: &adw::Window, config: &Rc<RefCell<ShellConfig>>) -> gtk::gio::SimpleAction {
    // The report screen, the only place the diagnostics block lives. The
    // primary menu, X11 notice and About's issue row all open it, under a name
    // for what the user is trying to do.
    let report_action = gtk::gio::SimpleAction::new("report", None);
    {
        let window = window.clone();
        let config = config.clone();
        report_action.connect_activate(move |_, _| crate::report::present(&window, &config));
    }
    report_action
}

pub(super) fn about_action(window: &adw::Window, config: &Rc<RefCell<ShellConfig>>) -> gtk::gio::SimpleAction {
    // About's issue row opens the report screen, not the web form, as the form
    // asks for the block copied there.
    let about_action = gtk::gio::SimpleAction::new("about", None);
    {
        let window = window.clone();
        let config = config.clone();
        about_action.connect_activate(move |_, _| {
            let dialog = adw::AboutDialog::builder()
                .application_name(cordial_shell::branding::current().name())
                .application_icon(cordial_shell::branding::current().icon())
                .version(cordial_shell::version::full())
                .developer_name("The Cordial contributors")
                .website("https://github.com/luohoa97/cordial")
                .issue_url(ABOUT_REPORT_LINK)
                // The Discord, where support happens, under "Support Questions"
                // rather than the developer line.
                .support_url("https://discord.gg/qJzU3Xfr9b")
                // `Gpl30`, not `Gpl30Only`: the manifest says
                // `GPL-3.0-or-later`.
                .license_type(gtk::License::Gpl30)
                .build();
            // Stacked over the About dialog rather than the launcher, so closing
            // it lands back on About.
            let config = config.clone();
            dialog.connect_activate_link(move |about, uri| {
                if uri != ABOUT_REPORT_LINK {
                    // Not ours: let libadwaita open it as it always did.
                    return false;
                }
                crate::report::present(about, &config);
                true
            });
            dialog.present(Some(&window));
        });
    }
    about_action
}

pub(super) fn bind_accels(window: &adw::Window, fullscreen_accel: &str) {
    // F11 unless configured otherwise (`ShellConfig::fullscreen_accel`); an
    // empty string leaves the action unbound.
    let Some(app) = window.application() else { return };
    use gtk::prelude::GtkApplicationExt;
    // Ctrl+comma, the platform's Preferences shortcut. The same detailed name
    // as the menu entry, empty target and all, or it does not match.
    app.set_accels_for_action("win.settings::", &["<Control>comma"]);
    if fullscreen_accel.is_empty() {
        app.set_accels_for_action("win.fullscreen", &[]);
    } else {
        app.set_accels_for_action("win.fullscreen", &[fullscreen_accel]);
    }
}

/// The About issue row's address, intercepted to open the report screen. A
/// scheme nothing else handles, so a missed interception fails visibly.
const ABOUT_REPORT_LINK: &str = "cordial-internal:report";

/// What a narrower launcher grows to when Settings opens: the 640 it asks for,
/// and room around it. Not the default width, which is for the page.
const SETTINGS_WIDTH: i32 = 760;
