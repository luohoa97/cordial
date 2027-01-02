//! The window's menu, its actions and their shortcuts.

use super::browser_join::{PendingJoin, Shell};
use super::start_game::{activate_roblox, LaunchLifecycle};
use super::{browser_sign_in, Mode, DEFAULT_HEIGHT};
use crate::settings;
use crate::shell_config::{ServerChoice, ShellConfig};
use cordial_shell::i18n::{fill, tr};
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::{glib, gtk};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

pub(super) fn primary_menu_button() -> gtk::MenuButton {
    // The primary menu holds Settings (GNOME HIG), not a gear button.
    let primary_menu = gtk::gio::Menu::new();
    // The trailing `::` gives the action an empty string target, meaning the
    // first page. Naming it with no target logs a type mismatch and does
    // nothing.
    primary_menu.append(Some(&tr("_Settings")), Some("win.settings::"));
    // The one report screen. The About dialog and the launcher's X11 notice
    // open the same thing; see `report.rs`.
    primary_menu.append(Some(&tr("_Report a Problem")), Some(crate::x11_notice::REPORT_ACTION));
    primary_menu.append(Some(&tr("_About Cordial")), Some("win.about"));
    gtk::MenuButton::builder()
        .child(&crate::landing::glyph(crate::landing::Glyph::Menu))
        .css_classes(["flat"])
        .tooltip_text(tr("Main Menu"))
        .menu_model(&primary_menu)
        .primary(true)
        .build()
}

/// Every `win.` action, in one group on the window.
pub(super) fn install_actions(
    shell: &Shell,
    toasts: &adw::ToastOverlay,
    lifecycle: &LaunchLifecycle,
    page: &crate::landing::Page,
    signed_out: browser_sign_in::SignedOutBar,
    profile_button: gtk::MenuButton,
) {
    let Shell { window, join, config, config_path, refresh_profiles } = shell;

    // For a Settings row that changes how the launcher looks.
    let refresh_action = gtk::gio::SimpleAction::new("refresh-launcher", None);
    refresh_action.connect_activate({
        let refresh = refresh_profiles.clone();
        move |_, _| refresh()
    });
    let settings_action = settings_action(window, config, config_path, refresh_profiles.clone());
    let profile_action = profile_action(profile_button);
    let fullscreen_action = fullscreen_action(window);
    let (launch_action, home_action, launch_vr_action) = launch_actions(window, toasts, config, join, lifecycle);
    let join_action = join_action(window, toasts, config, join);
    let report_action = report_action(window, config);
    let about_action = about_action(window, config);

    let closed_action = gtk::gio::SimpleAction::new("game-closed", None);
    {
        let (page, signed_out) = (page.clone(), signed_out.clone());
        closed_action.connect_activate(move |_, _| {
            page.look_again();
            signed_out.refresh();
        });
    }
    let sign_in_action = gtk::gio::SimpleAction::new("browser-sign-in", None);
    {
        let window = window.clone();
        sign_in_action.connect_activate(move |_, _| browser_sign_in::explain(&window, &signed_out));
    }

    let actions = gtk::gio::SimpleActionGroup::new();
    actions.add_action(&closed_action);
    actions.add_action(&sign_in_action);
    actions.add_action(&about_action);
    actions.add_action(&report_action);
    actions.add_action(&launch_action);
    actions.add_action(&join_action);
    actions.add_action(&home_action);
    actions.add_action(&launch_vr_action);
    actions.add_action(&settings_action);
    actions.add_action(&refresh_action);
    actions.add_action(&profile_action);
    actions.add_action(&fullscreen_action);
    actions.add_action(&super::restart::action(window, lifecycle));
    window.insert_action_group("win", Some(&actions));
}

fn settings_action(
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

fn profile_action(profile_button: gtk::MenuButton) -> gtk::gio::SimpleAction {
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

fn fullscreen_action(window: &adw::Window) -> gtk::gio::SimpleAction {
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
fn launch_actions(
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

fn join_action(
    window: &adw::Window,
    toasts: &adw::ToastOverlay,
    config: &Rc<RefCell<ShellConfig>>,
    join: &PendingJoin,
) -> gtk::gio::SimpleAction {
    // Join what was pasted into the bar: parsed by `deep_link::from_pasted`,
    // queued and started through `win.launch`, the same path as a desktop link.
    // The log says whether a server code rode along, never the place, the code
    // or the pasted text: `launch` lines go into log reports (ADR-101). A named action so that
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
                        Some(_) => tracing::debug!(
                            target: "launch",
                            "join box: a place{}",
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
                    let toast = adw::Toast::new(&fill(&tr("Not joined: {why}."), &[("why", &tr(&why.to_string()))]));
                    toast.set_use_markup(false);
                    toasts.add_toast(toast);
                }
            }
        });
    }
    join_action
}

fn report_action(window: &adw::Window, config: &Rc<RefCell<ShellConfig>>) -> gtk::gio::SimpleAction {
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

fn about_action(window: &adw::Window, config: &Rc<RefCell<ShellConfig>>) -> gtk::gio::SimpleAction {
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

/// `CORDIAL_SHELL_PRESENT=settings,settings=version,update,report,about,browser-sign-in,launch,launch-vr,bar=<text>,join=<text>,maximise,fullscreen`
/// opens those windows at startup and sets those states: a test seam for
/// photographing windows without synthesising input, through the same actions a
/// click uses. `settings=<page>` takes an `AdwPreferencesPage` name; an unknown
/// one is left to libadwaita's warning, not replaced by the first page.
pub(super) fn open_on_start(window: &adw::Window, update_button: &gtk::Button, page: &crate::landing::Page) {
    let Some(want) = std::env::var("CORDIAL_SHELL_PRESENT").ok().filter(|s| !s.is_empty()) else {
        return;
    };
    let window = window.clone();
    let update_button = update_button.clone();
    let landing = page.clone();
    // After a beat, so the main window is mapped and photographable underneath
    // whatever this opens on top of it.
    glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
        for one in want.split(',').map(str::trim) {
            // `settings` and `settings=version` are the same action with and
            // without a page, so they are split rather than matched separately.
            let (what, page) = one.split_once('=').unwrap_or((one, ""));
            match what {
                "settings" => {
                    let _ = window.activate_action("win.settings", Some(&page.to_variant()));
                }
                "update" => update_button.emit_clicked(),
                "report" => {
                    let _ = window.activate_action("win.report", None);
                }
                "about" => {
                    let _ = window.activate_action("win.about", None);
                }
                "browser-sign-in" => {
                    let _ = window.activate_action(browser_sign_in::ACTION, None);
                }
                "launch" => {
                    let _ = window.activate_action("win.launch", None);
                }
                "launch-vr" => {
                    let _ = window.activate_action("win.launch-vr", None);
                }
                // The bar, open, with this in it.
                "bar" => landing.expand(page),
                // What the bar does with a paste, for the same reason.
                "join" => {
                    let _ = window.activate_action("win.join", Some(&page.to_variant()));
                }
                // Window states an agent may not synthesise a click for.
                "maximise" => window.maximize(),
                "fullscreen" => {
                    let _ = window.activate_action("win.fullscreen", None);
                }
                // Read by Settings → VR itself, once that page exists.
                "vr-pull" => {}
                other => tracing::warn!(target: "window", "CORDIAL_SHELL_PRESENT does not know {other:?}"),
            }
        }
    });
}

/// The About issue row's address, intercepted to open the report screen. A
/// scheme nothing else handles, so a missed interception fails visibly.
const ABOUT_REPORT_LINK: &str = "cordial-internal:report";

/// What a narrower launcher grows to when Settings opens: the 640 it asks for,
/// and room around it. Not the default width, which is for the page.
const SETTINGS_WIDTH: i32 = 760;
