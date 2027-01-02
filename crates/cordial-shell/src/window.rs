//! The shell window: [`cordial_shell::host_window`]'s window with the landing
//! page in its content slot. ADR-002's core shell is a window, landing page and
//! way into settings; richer features belong to the UI plugin that takes over
//! at T3.
//!
//! Behind Play, `start_game` finds a build, claims a profile and refuses or
//! explains, with every branch ending in something the user can see.

use libadwaita as adw;
use libadwaita::gio;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use crate::profile_switcher;
use crate::shell_config::ShellConfig;
use crate::updater;
use crate::window_state;
use cordial_shell::host_window::HostWindow;
use cordial_shell::i18n::{fill, noop, tr};
use cordial_shell::profile;
use cordial_update::self_update::Running;

mod browser_join;
pub(crate) mod browser_sign_in;

#[cfg(test)]
#[path = "window/browser_lifecycle_tests.rs"]
mod browser_lifecycle_tests;

#[cfg(test)]
#[path = "window/warning_dialog_tests.rs"]
mod warning_dialog_tests;

#[cfg(test)]
use browser_join::banner_line;
pub use browser_join::{PendingJoin, Shell};

mod actions;
mod freeze;
mod profile_busy;
mod restart;
mod start_game;
use actions::{bind_accels, install_actions, open_on_start, primary_menu_button};
use start_game::LaunchLifecycle;

pub fn build(
    app: &adw::Application,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
    offer_newest: bool,
) -> Shell {
    // What a refused join and a failed launch report through.
    let toasts = adw::ToastOverlay::new();

    // Empty and hidden until the desktop hands over a link, which on most runs
    // is never; `AdwBanner` takes no space while it is not revealed.
    let join = PendingJoin::new();
    let signed_out = browser_sign_in::SignedOutBar::new(config.clone(), join.banner());
    let lifecycle = LaunchLifecycle {
        links: Some(join.clone()),
        settings: Some((config.clone(), config_path.clone())),
        ..Default::default()
    };

    // The header bar's start, a labelled menu button (`profile_switcher.rs`).
    // Its caption is hidden unless the profile changes what Play does.
    let switcher = profile_switcher::build(config.clone(), config_path.clone());
    let profile_button = switcher.button.clone();

    // Play and Join, and what they would start. Both go through `win.launch` and
    // `win.join` below, so the page holds none of this window's state.
    let page = crate::landing::Page::new(&switcher.note, config.clone());
    page.set_vexpand(true);
    page.describe();
    page.watch_builds();
    // Settings can change the pin and the runtime, and the header bar the
    // profile; each changes which Roblox the page has to name.
    let refresh_profile_row: Rc<dyn Fn()> = {
        let (refresh, page, signed_out) = (switcher.refresh.clone(), page.clone(), signed_out.clone());
        Rc::new(move || {
            refresh();
            page.describe();
            signed_out.refresh();
        })
    };
    if let Some(name) = profile_button.child() {
        let (page, signed_out) = (page.clone(), signed_out.clone());
        name.connect_notify_local(Some("label"), move |_, _| {
            page.describe();
            signed_out.refresh();
        });
    }
    signed_out.refresh();

    // Above the page rather than inside it, so a queued join reads as about the
    // window.
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    body.append(join.banner());
    body.append(signed_out.banner());
    body.append(&page);
    toasts.set_child(Some(&body));

    // The seam for the engine's surface: the same window definition
    // `cordial-runtime` hosts it in (`host_window`, ADR-011). For the T3
    // handoff, add a `gtk::Stack` page under the toolbar view rather than
    // another window: ADR-002 wants the shell hidden, not destroyed, in case the
    // UI plugin crashes.

    // The saved window state of the profile about to launch, read before the
    // window exists so the saved size reaches `HostWindow::new`. An unusable
    // profile name is the same as nothing saved.
    let initial_profile = config.borrow().profile.clone();
    let initial_window = profile::dir(&initial_profile)
        .ok()
        .map(|d| window_state::load(&d, window_state::Which::Launcher))
        .unwrap_or_default();

    // See [`DEFAULT_WIDTH`]: Settings, not this window's content, decides the
    // built-in size.
    let (initial_width, initial_height) = initial_size(&initial_window);
    let host = HostWindow::new(&cordial_shell::host_window::title(), initial_width, initial_height, &toasts);

    host.header().pack_end(&primary_menu_button());
    host.header().pack_end(&crate::x11_notice::build(crate::x11_notice::running_on_x11()));
    // The profile, at the start of the header bar, opposite the menu: the
    // context the window is acting in, rather than an action on it.
    host.header().pack_start(&profile_button);
    // The page says the version. The window's real title keeps the commit too,
    // for the task switcher and for a bug report.
    host.header().set_show_title(false);
    let refresh_profile_row = follow_header_bar(&host, &page, join.banner(), signed_out.banner(), refresh_profile_row);

    let window = host.window().clone().downcast::<adw::Window>().expect("the launcher draws its own bar");
    // `HostWindow` is deliberately application-less — the runtime has no
    // `GApplication` — so the shell binary attaches its own here, which is
    // what makes the window keep `app` alive and quit with it.
    window.set_application(Some(app));

    // The task switcher and dock take the icon from here. `APP_ID` stays, being
    // the single-instance key matching the desktop file, so the brand is on the
    // window's icon (`branding`).
    window.set_icon_name(Some(cordial_shell::branding::current().icon()));

    // Always present, immediately left of Settings.
    let update_button = updater::header_button(&window, config.clone());
    host.header().pack_end(&update_button);
    // Left of it, and only when there is something to say.
    offer_new_release(&host, &config);
    // Runtimes other than Android follow the same Roblox updates settings.
    crate::runtime_update::on_launch(
        window.upcast_ref(),
        config.clone(),
        crate::runtime_versions::updatable(config.clone(), (*config_path).clone()),
    );

    // ADR-054, decision 4: the run that copied Sober's build asks once whether
    // to fetch the newest, since its updates no longer follow Sober's and an
    // old build Roblox refuses would look like Cordial breaking.
    if offer_newest {
        offer_newest_build(&window, &update_button);
    }

    let browser_shell = Shell {
        window: window.clone(),
        join: join.clone(),
        config: config.clone(),
        config_path: config_path.clone(),
        refresh_profiles: refresh_profile_row.clone(),
    };

    install_actions(&browser_shell, &toasts, &lifecycle, &page, signed_out, profile_button);

    // Start without a press (`just dev --play`, `cordial --play`, ADR-058),
    // through `win.launch`. The delay lets the window be presented first, or a
    // dialog has nothing behind it.
    if std::env::var_os("CORDIAL_AUTOSTART").is_some() || crate::cli::playing() {
        let window = window.clone();
        glib::timeout_add_local_once(Duration::from_millis(400), move || {
            WidgetExt::activate_action(&window, "win.launch", None).ok();
        });
    }
    bind_accels(&window, config.borrow().fullscreen_accel.trim());
    remember_window_state(&window, &config, &join, &lifecycle);

    // Focus on the launch control, so that Return launches; left alone it lands
    // on the profile button. Spelled out as `GtkWindowExt` and `RootExt` both
    // offer `set_focus`.
    GtkWindowExt::set_focus(&window, Some(page.first_focus()));
    page.attach_keys(&window);

    // Before mapping: GTK keeps these requests until presented, and browser
    // joins map only on fallback. Maximise before fullscreen, so leaving
    // fullscreen returns to maximised.
    if initial_window.maximised {
        window.maximize();
    }
    if initial_window.fullscreen {
        window.fullscreen();
    }
    open_on_start(&window, &update_button, &page);
    // A game that was closed with the launcher, or a launcher that quit with it.
    if !crate::cli::playing() {
        let (window, profile) = (window.clone(), config.borrow().profile.clone());
        glib::idle_add_local_once(move || {
            tell_unsaved(window.upcast_ref(), &profile);
        });
    }
    offer_app_menu(&window, &config, &config_path);

    browser_shell
}

/// For an AppImage: keep its app menu entry pointing at it, or ask once whether
/// to make one.
fn offer_app_menu(window: &adw::Window, config: &Rc<RefCell<ShellConfig>>, config_path: &Rc<PathBuf>) {
    let Some(menu) = crate::app_menu::Menu::here() else { return };
    if let Err(e) = menu.follow() {
        tracing::warn!(target: "settings", "could not update the app menu entry: {e}");
    }
    if config.borrow().app_menu_offered
        || menu.entry() != crate::app_menu::Entry::None
        || menu.packaged_too()
        || crate::cli::playing()
    {
        return;
    }
    let (window, config, config_path) = (window.clone(), config.clone(), config_path.clone());
    glib::idle_add_local_once(move || {
        let dialog = adw::AlertDialog::builder()
            .heading(tr("Add Cordial to your app menu?"))
            .body(tr(
                "The Play button on roblox.com will then open Cordial, instead of any other app that it opens now. \
                 You can remove it under Settings, General.",
            ))
            .build();
        dialog.add_response("later", &tr("Not Now"));
        dialog.add_response("add", &tr("Add"));
        dialog.set_response_appearance("add", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("add"));
        dialog.set_close_response("later");
        let parent = window.clone();
        dialog.connect_response(None, move |_, response| {
            config.borrow_mut().app_menu_offered = true;
            if let Err(e) = crate::shell_config::save(&config_path, &config.borrow()) {
                tracing::warn!(target: "settings", "could not save {}: {e}", config_path.display());
            }
            if response == "add"
                && let Err(e) = menu.add()
            {
                alert(parent.upcast_ref(), noop("Cordial could not be added to the app menu"), "{why}", &[("why", &e)]);
            }
        });
        dialog.present(Some(&window));
    });
}

/// A flat button in the header bar once GitHub, asked off this thread, has a newer
/// release than this copy. Nothing opens by itself.
fn offer_new_release(host: &HostWindow, config: &Rc<RefCell<ShellConfig>>) {
    if !config.borrow().new_release_notice || crate::cli::playing() {
        return;
    }
    let button = gtk::MenuButton::builder().name("new_release").visible(false).build();
    button.add_css_class("flat");
    host.header().pack_end(&button);
    let profile = config.borrow().profile.clone();
    glib::spawn_future_local(async move {
        let asked = profile.clone();
        let answer = gio::spawn_blocking(move || {
            // Before the request, so that a file moved while it runs is noticed.
            let appimage = Running::find().inspect(Running::clean);
            crate::new_release::newer(&asked).map(|version| (version, appimage))
        });
        if let Ok(Some((version, appimage))) = answer.await {
            show_new_release(&button, version, profile, appimage);
        }
    });
}

fn open_releases(from: &gtk::Widget) {
    let window = from.root().and_downcast::<gtk::Window>();
    gtk::UriLauncher::new(crate::new_release::PAGE).launch(window.as_ref(), None::<&gio::Cancellable>, |opened| {
        if let Err(e) = opened {
            tracing::warn!(target: "cordial", "could not open the releases page: {e}");
        }
    });
}

fn show_new_release(button: &gtk::MenuButton, version: String, profile: String, appimage: Option<Running>) {
    let said = fill(&tr("Cordial {version} is available"), &[("version", &version)]);
    let icon = gtk::Image::from_icon_name("software-update-available-symbolic");
    icon.add_css_class("accent");
    let face = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    face.append(&icon);
    face.append(&gtk::Label::new(Some(&tr("Update"))));
    button.set_child(Some(&face));
    button.set_tooltip_text(Some(&said));

    let popover = gtk::Popover::new();
    let content = gtk::Box::new(gtk::Orientation::Vertical, 6);
    content.append(&gtk::Label::new(Some(&said)));
    let skip = gtk::Button::with_label(&tr("Skip This Version"));
    skip.add_css_class("flat");
    if let Some(appimage) = appimage {
        let (path, version) = (appimage.path().to_path_buf(), version.clone());
        let actions = crate::self_update::Actions {
            work: Arc::new(move |cancel, progress| {
                crate::new_release::replace(&profile, &appimage, &version, cancel, progress)
            }),
            open_page: Box::new(open_releases),
            restart: Box::new(move || crate::self_update::start_after_exit(&path)),
            playing: crate::live_settings::any_running,
        };
        content.append(&crate::self_update::offer(actions, &skip));
    } else {
        let download = gtk::Button::with_label(&tr("Download"));
        let parent = popover.downgrade();
        download.connect_clicked(move |button| {
            if let Some(popover) = parent.upgrade() {
                popover.popdown();
            }
            open_releases(button.upcast_ref());
        });
        content.append(&download);
    }
    content.append(&skip);
    popover.set_child(Some(&content));

    let (parent, face) = (popover.downgrade(), button.downgrade());
    skip.connect_clicked(move |_| {
        crate::new_release::skip(&version);
        if let Some(popover) = parent.upgrade() {
            popover.popdown();
        }
        if let Some(button) = face.upgrade() {
            button.set_visible(false);
        }
    });

    button.set_popover(Some(&popover));
    button.set_visible(true);
}

/// Ask once whether to fetch the newest build; the caller says when.
fn offer_newest_build(window: &adw::Window, update_button: &gtk::Button) {
    let window = window.clone();
    let update_button = update_button.clone();
    glib::idle_add_local_once(move || {
        let dialog = adw::AlertDialog::builder()
            .heading(tr("Cordial now keeps its own copy of Roblox"))
            .body(tr("Cordial copied the Roblox build Sober had. From now on it changes when you \
                     update it here, not when Sober does. Roblox refuses builds that are too \
                     old, so check now whether there is a newer one."))
            .build();
        dialog.add_response("later", &tr("Not Now"));
        dialog.add_response("check", &tr("Check for Updates"));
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

/// Put the page under the header bar when its layout asks for that, and keep it
/// there as the banners and the bar come and go. Returns `refresh_profile_row` with
/// the same re-check added to it.
fn follow_header_bar(
    host: &HostWindow,
    page: &crate::landing::Page,
    join_banner: &adw::Banner,
    signed_out: &adw::Banner,
    refresh_profile_row: Rc<dyn Fn()>,
) -> Rc<dyn Fn()> {
    // The layouts chosen in Settings go up under the header bar, which has no colour
    // of its own. A banner would then be under it as well, so not while one is there.
    // The page also hears here of a waiting link, which changes what its Play does.
    host.header().add_css_class("launcher-bar");
    let under_the_bar: Rc<dyn Fn()> = {
        let (toolbar, page) = (host.toolbar().clone(), page.clone());
        let (banner, signed_out) = (join_banner.clone(), signed_out.clone());
        Rc::new(move || {
            let under = page.goes_under_the_bar() && !banner.is_revealed() && !signed_out.is_revealed();
            toolbar.set_extend_content_to_top_edge(under);
            page.set_top(if under { toolbar.top_bar_height() } else { 0 });
            page.set_link_waiting(banner.is_revealed());
        })
    };
    under_the_bar();
    let refresh_profile_row: Rc<dyn Fn()> = {
        let (refresh, under_the_bar) = (refresh_profile_row, under_the_bar.clone());
        Rc::new(move || {
            refresh();
            under_the_bar();
        })
    };
    for banner in [join_banner, signed_out] {
        let under_the_bar = under_the_bar.clone();
        banner.connect_revealed_notify(move |_| under_the_bar());
    }
    // Said in the middle of placing the page, which cannot be placed anew just then.
    host.toolbar().connect_top_bar_height_notify(move |_| {
        let under_the_bar = under_the_bar.clone();
        glib::idle_add_local_once(move || under_the_bar());
    });
    refresh_profile_row
}

/// Save the window's geometry as it changes, and decide what closing it means.
fn remember_window_state(
    window: &adw::Window,
    config: &Rc<RefCell<ShellConfig>>,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
) {
    // Save fullscreen state on change, against the profile selected at that
    // moment, so each handler reads `config` afresh. Unconditional saving is
    // safe for this window only, not the engine's (`window_state.rs`).
    {
        let config = config.clone();
        window.connect_fullscreened_notify(move |w| persist_fullscreen(&config, w));
    }
    {
        let config = config.clone();
        window.connect_maximized_notify(move |w| persist_maximised(&config, w));
    }

    // Size, debounced: GTK notifies on every step of a drag, and each write
    // would be into the profile directory.
    let pending_size_save: Rc<Cell<Option<glib::SourceId>>> = Rc::new(Cell::new(None));
    let schedule_size_save: Rc<dyn Fn()> = {
        let config = config.clone();
        let window = window.clone();
        let pending = pending_size_save.clone();
        Rc::new(move || {
            if let Some(id) = pending.take() {
                id.remove();
            }
            let config = config.clone();
            let window = window.clone();
            let pending_inner = pending.clone();
            let id = glib::timeout_add_local_once(SIZE_SAVE_DEBOUNCE, move || {
                pending_inner.set(None);
                persist_window_size(&config, &window);
            });
            pending.set(Some(id));
        })
    };
    {
        let s = schedule_size_save.clone();
        window.connect_default_width_notify(move |_| s());
    }
    {
        let s = schedule_size_save.clone();
        window.connect_default_height_notify(move |_| s());
    }
    // Flushed on close so the debounce cannot lose a last drag. `Proceed`:
    // saving must never stop the window closing.
    {
        let config = config.clone();
        let pending = pending_size_save.clone();
        let join = join.clone();
        let lifecycle = lifecycle.clone();
        window.connect_close_request(move |w| {
            // Closing a visible picker cancels its pending lookup. Visibility
            // itself cannot be the cancellation signal: browser starts are hidden.
            join.clear();
            if let Some(id) = pending.take() {
                id.remove();
                persist_window_size(&config, w);
            }
            // Hidden, not destroyed, while a game runs (ADR-031): a destroyed
            // window comes back outside the application, which then quits under
            // it when the game ends.
            if lifecycle.active_clients.get() > 0 {
                lifecycle.closed.set(true);
                w.set_visible(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }
}

/// How long after the last size notification before writing it: a drag settles
/// well before, and quitting soon after still saves.
const SIZE_SAVE_DEBOUNCE: Duration = Duration::from_millis(400);

/// The size for a profile with nothing saved: the size the page was designed
/// at. The height is also what Settings needs, being an `AdwDialog` of 640x720
/// plus margins that cannot exceed its parent. `host_window::fit_within` clamps
/// it to the smallest monitor.
const DEFAULT_WIDTH: i32 = 1024;
const DEFAULT_HEIGHT: i32 = 800;

/// The size to open at, given the profile's saved state. Pure, to be testable
/// without a display.
fn initial_size(state: &window_state::WindowState) -> (i32, i32) {
    (state.width.unwrap_or(DEFAULT_WIDTH), state.height.unwrap_or(DEFAULT_HEIGHT))
}

/// Save whether `window` is fullscreen, against the profile `config` names now.
/// Read-modify-write on the file, so one profile's geometry never lands in
/// another's.
fn persist_fullscreen(config: &Rc<RefCell<ShellConfig>>, window: &adw::Window) {
    let name = config.borrow().profile.clone();
    let Ok(dir) = profile::dir(&name) else { return };
    let mut state = window_state::load(&dir, window_state::Which::Launcher);
    state.fullscreen = window.is_fullscreen();
    if let Err(e) = window_state::save(&dir, window_state::Which::Launcher, &state) {
        tracing::warn!(target: "window", "could not save fullscreen state for {name:?}: {e}");
    }
}

/// Save whether `window` is maximised, as [`persist_fullscreen`] does.
fn persist_maximised(config: &Rc<RefCell<ShellConfig>>, window: &adw::Window) {
    let name = config.borrow().profile.clone();
    let Ok(dir) = profile::dir(&name) else { return };
    let mut state = window_state::load(&dir, window_state::Which::Launcher);
    state.maximised = window.is_maximized();
    if let Err(e) = window_state::save(&dir, window_state::Which::Launcher, &state) {
        tracing::warn!(target: "window", "could not save maximised state for {name:?}: {e}");
    }
}

/// Save the window's default size against the profile `config` names now.
fn persist_window_size(config: &Rc<RefCell<ShellConfig>>, window: &adw::Window) {
    // Not while fullscreen or maximised: the size to keep is the one the window
    // returns to. While a transition is in flight
    // `default-width`/`default-height` report the covering extent, and saving
    // it reopens at screen size.
    if window.is_fullscreen() || window.is_maximized() {
        return;
    }
    let name = config.borrow().profile.clone();
    let Ok(dir) = profile::dir(&name) else { return };
    let mut state = window_state::load(&dir, window_state::Which::Launcher);
    state.width = Some(window.default_width());
    state.height = Some(window.default_height());
    if let Err(e) = window_state::save(&dir, window_state::Which::Launcher, &state) {
        tracing::warn!(target: "window", "could not save window size for {name:?}: {e}");
    }
}

/// Which build a press of a launch control starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// The phone build, through GameActivity: the Play button.
    Phone,
    /// The Quest build, under the translator, in an OpenXR session: "Play in
    /// VR" (ADR-053).
    Vr,
}

/// Escape closes `window` as its close button does, close handlers included. A
/// dialog has this from libadwaita; a window of its own does not.
pub(crate) fn close_on_escape(window: &impl IsA<gtk::Window>) {
    let keys = gtk::ShortcutController::new();
    keys.add_shortcut(gtk::Shortcut::new(
        gtk::ShortcutTrigger::parse_string("Escape"),
        Some(gtk::NamedAction::new("window.close")),
    ));
    window.as_ref().add_controller(keys);
}

/// Say once that `profile`'s sign-in could not be saved, if it could not, rather
/// than let the next launch ask for it again with no reason. True if it was said.
fn tell_unsaved(window: &gtk::Window, profile: &str) -> bool {
    use cordial_shell::secrets::Unsaved;
    let Some(why) = profile::dir(profile).ok().and_then(|dir| cordial_shell::secrets::take_unsaved(&dir)) else {
        return false;
    };
    let body = match why {
        Unsaved::Keyring => noop(
            "The desktop keyring could not be used, so Roblox will ask you to sign in again. Unlock or set up your \
             keyring, or change where the sign-in is kept under Settings, Roblox.",
        ),
        Unsaved::DiskFull => noop("The disk is full, so Roblox will ask you to sign in again. Free some space first."),
        Unsaved::Other => noop(
            "Cordial could not write it, so Roblox may ask you to sign in again. Report a Problem in the main menu \
             saves a log with the details.",
        ),
    };
    window.present();
    alert(window, noop("Your sign-in was not saved"), body, &[]);
    true
}

/// Say something went wrong in a dialog to be acknowledged, as each of these
/// needs an action; toasts are for the good case. Logged too, or a report from
/// somebody who closed the dialog has nothing about it.
///
/// `heading` and `body` are in English, marked with `noop`, and `values` is for
/// [`fill`]: the log is for maintainers, so only the dialog is translated. The body can
/// name a file, a profile or a program, so it is not under `launch`, which log reports
/// have (ADR-101).
pub fn alert(parent: &gtk::Window, heading: &str, body: &str, values: &[(&str, &dyn std::fmt::Display)]) {
    tracing::warn!(target: "launch", "said in a dialog: {heading}");
    tracing::warn!(target: "dialog", "{}", alert_line(heading, &fill(body, values)));
    // In-window, for the reason `profile_busy` gives: a toplevel dialog gives
    // focus away when it closes.
    let dialog = adw::AlertDialog::builder().heading(tr(heading)).body(fill(&tr(body), values)).build();
    dialog.add_response("ok", &tr("Close"));
    dialog.present(Some(parent));
}

/// What [`alert`] logs: the body's first line only. The later ones can hold the
/// client's whole command line, or what a VPN check printed, which is often the
/// machine's own address.
fn alert_line(heading: &str, body: &str) -> String {
    format!("{heading}: {}", body.lines().next().unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::profile_busy::{busy_body, escalation_for, stuck_diagnosis, Escalation};
    use super::*;
    use std::time::Duration;

    fn holder(command: &str) -> profile::Holder {
        profile::Holder {
            pid: 649889,
            command: command.into(),
            running_for: Some(Duration::from_secs(31 * 60)),
            prefix: None,
        }
    }

    #[test]
    fn a_logged_alert_leaves_out_the_command_line_and_the_vpn_checks_output() {
        let spawn = "Could not start /usr/bin/cordial-run: No such file or directory (os error 2)\n\n\
                     /usr/bin/cordial-run --run 0 --join-url 'roblox://experiences/start?placeId=1818'";
        assert_eq!(
            alert_line("Roblox could not start", spawn),
            "Roblox could not start: Could not start /usr/bin/cordial-run: No such file or directory (os error 2)"
        );
        let vpn = "its check said no. Bring the connection up.\nmy-vpn status exited 1\nIPv4: 203.0.113.7";
        assert_eq!(alert_line("Refused", vpn), "Refused: its check said no. Bring the connection up.");
    }

    #[test]
    fn a_profile_with_nothing_saved_opens_at_the_built_in_default() {
        let state = window_state::WindowState::default();
        assert_eq!(initial_size(&state), (DEFAULT_WIDTH, DEFAULT_HEIGHT));
    }

    /// The built-in size must keep covering what Settings asks for, or
    /// shrinking the launcher silently crushes every page of the dialog.
    #[test]
    // The test is about two constants, and a failing test names both numbers.
    #[allow(clippy::assertions_on_constants)]
    fn the_default_size_leaves_room_for_the_settings_dialog() {
        assert!(
            DEFAULT_WIDTH >= crate::settings::CONTENT_WIDTH,
            "launcher {DEFAULT_WIDTH} is narrower than Settings asks for ({})",
            crate::settings::CONTENT_WIDTH
        );
        assert!(
            DEFAULT_HEIGHT >= crate::settings::CONTENT_HEIGHT,
            "launcher {DEFAULT_HEIGHT} is shorter than Settings asks for ({})",
            crate::settings::CONTENT_HEIGHT
        );
    }

    #[test]
    fn a_profile_with_a_saved_size_opens_at_that_size() {
        let state =
            window_state::WindowState { fullscreen: false, maximised: false, width: Some(1024), height: Some(768) };
        assert_eq!(initial_size(&state), (1024, 768));
    }

    #[test]
    fn a_profile_with_only_one_dimension_saved_falls_back_for_the_other() {
        // A hand-edited file may carry only one; fall back per field.
        let state = window_state::WindowState { fullscreen: false, maximised: false, width: Some(1024), height: None };
        assert_eq!(initial_size(&state), (1024, DEFAULT_HEIGHT));
    }

    #[test]
    fn the_no_window_case_is_explained_rather_than_left_a_mystery() {
        // Which process and how long it has been up tell whether it is the
        // window in front or a leftover.
        let body = busy_body(Some(&holder("/app/bin/cordial-run --profile default")));
        assert!(body.contains("process 649889"), "{body}");
        assert!(body.contains("31 minutes"), "{body}");
        assert!(!body.contains("close the window that already has it"), "{body}");
    }

    #[test]
    fn a_stranger_holding_the_lock_is_named_but_not_offered_up_for_killing() {
        // is_cordial gates the "Close It and Launch" response, so the body for
        // a process Cordial did not start must not imply it can be closed from
        // here. It says what has the file open and stops.
        let body = busy_body(Some(&holder("/usr/bin/grep -r something")));
        // The naming stays; this case offers no "Close It" button.
        assert!(body.contains("not a Cordial client"), "{body}");
        assert!(body.contains("/usr/bin/grep"), "{body}");
    }

    #[test]
    fn the_waiting_link_is_shown_escaped_and_short() {
        // The banner shows no payload (`deep_link::summarise`): a truncated one
        // once showed part of an auth ticket. So assert absence first.
        let line = banner_line("roblox-player://placeId=1818&launchData=<x>");
        assert!(!line.contains("placeId"), "{line}");
        assert!(!line.contains("launchData"), "{line}");
        assert!(line.contains("roblox-player:"), "{line}");
        assert!(line.contains("press Play"), "{line}");

        // Still escaped: an `AdwBanner` fed raw markup drops the label, leaving
        // a blank bar.
        assert!(!banner_line("roblox-player://<b>x</b>").contains("<b>"));

        // And it cannot stretch the window, whatever length Roblox's payload
        // happens to be this year.
        let long = banner_line(&format!("roblox-player://{}", "a".repeat(4000)));
        assert!(long.chars().count() < 120, "{}", long.chars().count());
    }

    #[test]
    fn an_unidentifiable_holder_says_so_instead_of_inventing_one() {
        // `None` means "could not tell", never "nobody holds it": the flock
        // proved somebody does.
        let body = busy_body(None);
        assert!(body.contains("cannot tell what"), "{body}");
        assert!(!body.contains("process 649889"), "{body}");
    }

    #[test]
    fn a_quick_shutdown_is_never_warned_about() {
        // The ordinary case, and the one that must stay silent: most closes
        // finish in well under STOP_WARN, and a dialog or toast popping up for
        // every routine "close it and launch" would train users to ignore it.
        assert_eq!(escalation_for(Duration::ZERO), Escalation::KeepWaiting);
        assert_eq!(escalation_for(Duration::from_secs(9)), Escalation::KeepWaiting);
    }

    #[test]
    fn the_bug_reports_own_ten_seconds_now_only_warns() {
        // Ten seconds is within a real shutdown's time, so it must be a status update
        // and not a give-up.
        assert_eq!(escalation_for(Duration::from_secs(10)), Escalation::Warn);
        assert_eq!(escalation_for(Duration::from_secs(29)), Escalation::Warn);
    }

    #[test]
    fn only_a_long_silence_is_forced_closed() {
        assert_eq!(escalation_for(Duration::from_secs(30)), Escalation::Kill);
        assert_eq!(escalation_for(Duration::from_secs(34)), Escalation::Kill);
    }

    #[test]
    fn giving_up_is_reserved_for_surviving_sigkill() {
        assert_eq!(escalation_for(Duration::from_secs(35)), Escalation::GiveUp);
        assert_eq!(escalation_for(Duration::from_secs(600)), Escalation::GiveUp);
    }

    #[test]
    fn cpu_used_since_asking_reads_as_still_working() {
        let message = stuck_diagnosis(Some(1000), Some(1050), None);
        assert!(message.contains("doing something"), "{message}");
        assert!(!message.contains("no CPU"), "{message}");
    }

    #[test]
    fn no_cpu_used_since_asking_reads_as_likely_stuck() {
        let message = stuck_diagnosis(Some(1000), Some(1000), None);
        assert!(message.contains("no CPU"), "{message}");
    }

    #[test]
    fn an_unreadable_cpu_sample_says_so_rather_than_guessing() {
        // `/proc/<pid>/stat` can be unreadable; that is neither "using CPU" nor
        // not.
        let message = stuck_diagnosis(None, None, None);
        assert!(message.contains("could not be read"), "{message}");
        assert!(!message.contains("doing something") && !message.contains("no CPU"), "{message}");
    }

    #[test]
    fn a_known_wait_channel_is_named_alongside_the_cpu_reading() {
        // The two readings are independent -- a process can be burning CPU in
        // one thread while its main thread waits in a syscall -- so both are
        // worth saying when both are known, not one in place of the other.
        let message = stuck_diagnosis(Some(1000), Some(1000), Some("futex_wait_queue_me"));
        assert!(message.contains("no CPU"), "{message}");
        assert!(message.contains("futex_wait_queue_me"), "{message}");
    }

    #[test]
    fn no_wait_channel_known_leaves_the_sentence_about_cpu_alone() {
        // A missing wchan must not read as "waiting in nothing" -- that would
        // be inventing a location the kernel did not actually give.
        let message = stuck_diagnosis(Some(1000), Some(1050), None);
        assert!(!message.contains("waiting in"), "{message}");
    }
}
