//! The shell window: [`cordial_shell::host_window`]'s window with the landing
//! page in its content slot. ADR-002's core shell is a window, landing page and
//! way into settings; richer features belong to the UI plugin that takes over
//! at T3.
//!
//! This file also makes the decision behind Play: find a build, claim a
//! profile, refuse or explain, with every branch ending in something the user
//! can see.

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;
use std::cell::{Cell, RefCell};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

use crate::crash;
use crate::install::{self, NotFound};
use crate::instructions;
use crate::launch;
use crate::multi_instance_warning;
use crate::profile_switcher;
use crate::root_warning;
use crate::settings;
use crate::shell_config::{ServerChoice, ShellConfig};
use crate::updater;
use crate::window_state;
use cordial_shell::freeze_recovery;
use cordial_shell::host_window::HostWindow;
use cordial_shell::profile;
use cordial_shell::refresh_watch;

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

#[derive(Clone, Default)]
struct LaunchLifecycle {
    active_clients: Rc<Cell<usize>>,
    /// The user closed the window while a game ran, which hides it.
    closed: Rc<Cell<bool>>,
    /// The profile whose client "Close It and Launch" is stopping, and the toast
    /// that says so for as long as it takes.
    closing: Rc<RefCell<Option<(String, adw::Toast)>>>,
    /// The shell's own waiting link. A launch is not always handed this one:
    /// Home starts with an empty `PendingJoin`, so an exiting client that asked
    /// its own took the launcher away from a link still being looked up.
    links: Option<PendingJoin>,
    /// The live settings and their file, for the crash page's switch.
    settings: Option<(Rc<RefCell<ShellConfig>>, Rc<PathBuf>)>,
}

impl LaunchLifecycle {
    fn client_started(&self) {
        // A link can start a game from the hidden window. It is in use again.
        self.closed.set(false);
        self.active_clients.set(self.active_clients.get() + 1);
    }

    fn client_finished(&self) -> usize {
        let remaining = self.active_clients.get() - 1;
        self.active_clients.set(remaining);
        remaining
    }

    /// Whether the window is closed as far as the user is concerned. A browser
    /// start is hidden too and is not this.
    fn dismissed(&self, window: &gtk::Window) -> bool {
        window.application().is_none() || (self.closed.get() && !window.is_visible())
    }

    /// Whether this launcher is stopping `profile`'s client itself, so that a
    /// `SIGKILL` of its own is not shown as Roblox crashing.
    fn is_closing(&self, profile: &str) -> bool {
        self.closing.borrow().as_ref().is_some_and(|(name, _)| name == profile)
    }

    fn closing_toast(&self) -> Option<adw::Toast> {
        self.closing.borrow().as_ref().map(|(_, toast)| toast.clone())
    }

    fn link_waiting(&self) -> bool {
        self.links.as_ref().is_some_and(|links| links.peek().is_some())
    }

    fn done_closing(&self) {
        let closing = self.closing.take();
        if let Some((_, toast)) = closing {
            toast.dismiss();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ExitPresentation {
    Keep,
    Close,
    Crash,
}

const fn exit_presentation(
    crashed: bool,
    remaining_clients: usize,
    picker_visible: bool,
    lookup_pending: bool,
) -> ExitPresentation {
    if crashed {
        ExitPresentation::Crash
    } else if remaining_clients == 0 && !picker_visible && !lookup_pending {
        ExitPresentation::Close
    } else {
        ExitPresentation::Keep
    }
}

/// How long the "starting" dialog stays up. Only its timer: the process itself
/// is watched by `SIGCHLD`, not a clock, so a later crash is still seen (see
/// [`start_attempt`] for the ordering).
const EARLY_EXIT_CHECK: std::time::Duration = std::time::Duration::from_secs(3);

/// How long Rosemary's "Starting Roblox" window stays up. Measured nowhere yet:
/// a first launch took on the order of half a minute to a window.
const ROSEMARY_STARTING_LINGER: std::time::Duration = std::time::Duration::from_secs(25);

/// How long the "Roblox got stuck starting" line stays up on a restart.
const RECOVERY_NOTICE: std::time::Duration = std::time::Duration::from_secs(6);

/// How often a new client's log is read for the startup freeze (#92). Once a
/// second is far more often than a five-second verdict needs, and the reading
/// stops at the first decision, which a healthy start reaches in a few seconds.
const FREEZE_POLL: Duration = Duration::from_secs(1);

/// How long a stopped client has to exit on `SIGTERM` before it is killed.
const FREEZE_KILL_AFTER: Duration = Duration::from_secs(5);

/// The dialog shown while the client starts. The progress bar is indeterminate
/// because the shell holds a pid, not a progress channel. The icon is Cordial's
/// own: Roblox's are their assets (AGENTS.md).
#[cfg(test)]
fn starting_dialog(parent: &gtk::Window, profile: &str, joining: bool) -> Option<gtk::Window> {
    starting_dialog_with(parent, profile, joining, None)
}

/// [`starting_dialog`] with a line of its own in place of the usual title, which
/// is what a restart after a startup freeze (#92) uses to say what happened.
fn starting_dialog_with(
    parent: &gtk::Window,
    profile: &str,
    joining: bool,
    notice: Option<&str>,
) -> Option<gtk::Window> {
    // Browser auto-launch has no launcher surface or progress animation.
    if !parent.is_visible() {
        return None;
    }
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.set_margin_top(28);
    content.set_margin_bottom(24);
    content.set_margin_start(36);
    content.set_margin_end(36);

    let icon = gtk::Image::from_icon_name("io.github.luohoa97.Cordial");
    icon.set_pixel_size(72);
    content.append(&icon);

    let title = gtk::Label::new(Some(&match (notice, joining) {
        (Some(notice), _) => notice.to_owned(),
        (None, true) => format!("Starting Roblox on {profile}, joining the link"),
        (None, false) => format!("Starting Roblox on {profile}"),
    }));
    title.add_css_class("title-4");
    title.set_wrap(true);
    title.set_justify(gtk::Justification::Center);
    title.set_max_width_chars(32);
    content.append(&title);

    let bar = gtk::ProgressBar::new();
    bar.set_width_request(260);
    content.append(&bar);

    // 12 pulses a second is the shell's own animation and costs nothing; it is
    // not tied to anything the client is doing and must not be read as though
    // it were.
    let pulse = glib::timeout_add_local(Duration::from_millis(80), {
        let bar = bar.clone();
        move || {
            bar.pulse();
            glib::ControlFlow::Continue
        }
    });

    let dialog = gtk::Window::builder()
        .transient_for(parent)
        .modal(true)
        .resizable(false)
        .deletable(false)
        .titlebar(&{
            let h = adw::HeaderBar::new();
            h.set_show_end_title_buttons(false);
            h.add_css_class("flat");
            h
        })
        .child(&content)
        .build();
    cordial_shell::host_window::disable_gtk_inspector(&dialog);

    // Stop the pulse however the dialog goes, or the timeout warns on a dropped
    // widget every frame.
    let pulse = std::cell::RefCell::new(Some(pulse));
    dialog.connect_close_request(move |_| {
        if let Some(id) = pulse.borrow_mut().take() {
            id.remove();
        }
        glib::Propagation::Proceed
    });

    dialog.present();
    Some(dialog)
}

/// The "Starting Roblox" window, which a timer, a log line or the client's exit
/// may each try to close. `closed` makes all but the first a no-op.
#[derive(Clone)]
struct StartingDialog {
    window: Option<gtk::Window>,
    closed: Rc<Cell<bool>>,
}

impl StartingDialog {
    fn new(window: Option<gtk::Window>) -> Self {
        let closed = Rc::new(Cell::new(window.is_none()));
        StartingDialog { window, closed }
    }

    fn close(&self) {
        if !self.closed.replace(true)
            && let Some(window) = &self.window
        {
            window.close();
        }
    }

    fn close_after(&self, linger: Duration) {
        if self.window.is_some() {
            let dialog = self.clone();
            glib::timeout_add_local_once(linger, move || dialog.close());
        }
    }
}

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

    // For a Settings row that changes how the launcher looks.
    let refresh_action = gtk::gio::SimpleAction::new("refresh-launcher", None);
    refresh_action.connect_activate({
        let refresh = refresh_profile_row.clone();
        move |_, _| refresh()
    });
    let settings_action = settings_action(&window, &config, &config_path, refresh_profile_row);
    let profile_action = profile_action(profile_button);
    let fullscreen_action = fullscreen_action(&window);
    let (launch_action, home_action, launch_vr_action) = launch_actions(&window, &toasts, &config, &join, &lifecycle);
    let join_action = join_action(&window, &toasts, &config, &join);
    let report_action = report_action(&window, &config);
    let about_action = about_action(&window, &config);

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
    window.insert_action_group("win", Some(&actions));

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

    // This window only: the engine's is built by `cordial-run`, so the callback
    // has nothing to tell (`refresh_watch.rs`).
    refresh_watch::watch(&window, |_outputs| {});

    browser_shell
}

fn primary_menu_button() -> gtk::MenuButton {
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

/// Ask once whether to fetch the newest build; the caller says when.
fn offer_newest_build(window: &adw::Window, update_button: &gtk::Button) {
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

fn bind_accels(window: &adw::Window, fullscreen_accel: &str) {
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

/// The About issue row's address, intercepted to open the report screen. A
/// scheme nothing else handles, so a missed interception fails visibly.
const ABOUT_REPORT_LINK: &str = "cordial-internal:report";

/// How long after the last size notification before writing it: a drag settles
/// well before, and quitting soon after still saves.
const SIZE_SAVE_DEBOUNCE: Duration = Duration::from_millis(400);

/// The size for a profile with nothing saved: the size the page was designed
/// at. The height is also what Settings needs, being an `AdwDialog` of 640x720
/// plus margins that cannot exceed its parent. `host_window::fit_within` clamps
/// it to the smallest monitor.
const DEFAULT_WIDTH: i32 = 1024;
const DEFAULT_HEIGHT: i32 = 800;

/// What a narrower launcher grows to when Settings opens: the 640 it asks for,
/// and room around it. Not the default width, which is for the page.
const SETTINGS_WIDTH: i32 = 760;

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

/// `CORDIAL_SHELL_PRESENT=settings,settings=version,update,report,about,browser-sign-in,launch,launch-vr,bar=<text>,join=<text>,maximise,fullscreen`
/// opens those windows at startup and sets those states: a test seam for
/// photographing windows without synthesising input, through the same actions a
/// click uses. `settings=<page>` takes an `AdwPreferencesPage` name; an unknown
/// one is left to libadwaita's warning, not replaced by the first page.
fn open_on_start(window: &adw::Window, update_button: &gtk::Button, page: &crate::landing::Page) {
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

/// What pressing Play does. Also what the instructions window's "check again"
/// calls, so the retry cannot behave differently from the row.
fn activate_roblox(
    window: &gtk::Window,
    toasts: &adw::ToastOverlay,
    config: &Rc<RefCell<ShellConfig>>,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    mode: Mode,
) {
    // Every start comes through here. While the old client is still closing its
    // lock would refuse the new one, so say it is closing; a queued link stays
    // queued for the launch that follows.
    if let Some(toast) = lifecycle.closing_toast() {
        window.present();
        toasts.add_toast(toast);
        return;
    }
    // Root gets one warning (`root_warning`), not a refusal: FreeBSD's
    // linuxulator has no other user.
    if root_warning::running_as_root() {
        window.present();
        let window = window.clone();
        let toasts = toasts.clone();
        let config = config.clone();
        let join = join.clone();
        let lifecycle = lifecycle.clone();
        root_warning::confirm(&window.clone(), move || {
            launch_now_tracked(&window, &toasts, &config, &join, &lifecycle, mode);
        });
        return;
    }

    // Multi-instancing warns once (`multi_instance_warning`), only for a launch
    // that puts up two different profiles; the same profile is refused by
    // `profile::acquire`.
    let target_profile = config.borrow().profile.clone();
    // Not asked of a game that was started on purpose from the command line:
    // somebody who typed `--profile P2 --play` while P1 runs has just answered
    // it, and the dialog would be a modal on a window nobody can see.
    if !crate::cli::playing()
        && !config.borrow().multi_instance_warning_seen
        && profile::other_profile_is_running(&target_profile)
    {
        window.present();
        let window = window.clone();
        let toasts = toasts.clone();
        let config = config.clone();
        let config_for_dialog = config.clone();
        let join = join.clone();
        let lifecycle = lifecycle.clone();
        multi_instance_warning::confirm(&window.clone(), &config_for_dialog, move || {
            launch_now_tracked(&window, &toasts, &config, &join, &lifecycle, mode);
        });
        return;
    }

    launch_now_tracked(window, toasts, config, join, lifecycle, mode);
}

/// How a game started from the command line says it could not start: stderr and
/// an exit status, since a program (ADR-058) cannot read a dialog.
fn give_up(window: &gtk::Window, message: &str, status: u8) {
    eprintln!("cordial: {message}");
    crate::cli::set_status(status);
    if let Some(app) = window.application() {
        app.quit();
    }
}

/// The launch itself, once anything that had to be asked has been.
fn launch_now_tracked(
    window: &gtk::Window,
    toasts: &adw::ToastOverlay,
    config: &Rc<RefCell<ShellConfig>>,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    mode: Mode,
) {
    match try_launch_tracked(window, config, join, lifecycle, mode) {
        Outcome::Started => {}
        Outcome::Failed(message) => {
            if crate::cli::playing() {
                return give_up(window, &message, 1);
            }
            window.present();
            alert(window, "Roblox could not start", &message);
        }
        Outcome::ProfileBusy(name, holder) => {
            if crate::cli::playing() {
                // 3, as `cordial-run` exits for the same refusal.
                let refusal = profile::Error::Busy(name, holder);
                return give_up(window, &refusal.to_string(), 3);
            }
            window.present();
            profile_busy(window, toasts, config, join, lifecycle, mode, &name, holder)
        }
        Outcome::ProfileChanged => {
            window.present();
            join.banner()
                .set_title("Roblox link waiting — the matched profile changed; choose a profile and press Play");
        }
        Outcome::NoBuild => {
            if crate::cli::playing() {
                return give_up(
                    window,
                    "there is no Roblox build to run; download one with cordial --update-roblox, \
                     or set CORDIAL_APK",
                    4,
                );
            }
            window.present();
            let rosemary =
                crate::launch::effective_runtime(config.borrow().game_runtime.as_deref()) == Some("rosemary");
            let window = window.clone();
            let config = config.clone();
            let join = join.clone();
            let lifecycle = lifecycle.clone();
            let present = if rosemary { instructions::present_rosemary } else { instructions::present };
            present(&window.clone(), move || {
                // Returning whether it worked is what lets the instructions
                // window stay up while the user is still following them.
                matches!(try_launch_tracked(&window, &config, &join, &lifecycle, mode), Outcome::Started)
            });
        }
    }
}

#[cfg(test)]
fn launch_now(window: &gtk::Window, toasts: &adw::ToastOverlay, config: &Rc<RefCell<ShellConfig>>, join: &PendingJoin) {
    launch_now_tracked(window, toasts, config, join, &LaunchLifecycle::default(), Mode::Phone);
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

enum Outcome {
    Started,
    NoBuild,
    /// The profile is held by another instance. Not a fault, and the answer is
    /// another profile or stopping the holder, which often has no window, so it
    /// is carried to be named.
    ProfileBusy(String, Option<profile::Holder>),
    /// Account routing matched one session, but that profile changed before its
    /// lock could bind the decision to a launch. The ticketless join remains
    /// queued for an explicit choice instead.
    ProfileChanged,
    Failed(String),
}

/// No `ToastOverlay` any more: the "Starting Roblox" toast this used to raise
/// is now the loading dialog, which says the same thing and stays up for as
/// long as it is true.
fn try_launch_tracked(
    window: &gtk::Window,
    config: &Rc<RefCell<ShellConfig>>,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    mode: Mode,
) -> Outcome {
    let profile_name = config.borrow().profile.clone();
    // Choosing Cordial (android VR) on the Version page makes the ordinary
    // Play control start the Quest build, the same launch "Play in VR" makes.
    let mode = if mode == Mode::Phone
        && config.borrow().game_runtime.as_deref() == Some(crate::runtime_versions::ANDROID_VR_ID)
    {
        Mode::Vr
    } else {
        mode
    };

    // "Play in VR" takes the imported Quest build and nothing about the phone
    // build. Re-checked, since the button's state was gathered when drawn.
    if mode == Mode::Vr {
        // A build without the `vr` feature has no Settings page to reach this
        // from, but `win.launch-vr` is still a named action, so say why rather
        // than start a client that would refuse `--guest-arm64`.
        if !cordial_shell::vr::HOST_SUPPORTED {
            return Outcome::Failed("This build of Cordial has no VR support.".into());
        }
        let readiness = cordial_shell::vr::Readiness::gather(config.borrow().vr_openxr_runtime.as_deref());
        if !readiness.ready() {
            return Outcome::Failed(readiness.missing().join("\n\n"));
        }
        let entry = readiness.quest_build.clone().expect("ready means a Quest build is present");
        let Some(apk) = entry.base_apk() else {
            return Outcome::Failed(format!("The Quest build in {} has no APK beside it.", entry.dir.display()));
        };
        let build = install::Build { apk, lib_dir: entry.dir.clone() };
        let vr = Some(launch::VrLaunch { openxr_runtime: readiness.manifest_for_launch() });
        return start(window, join, lifecycle, &profile_name, build, vr);
    }

    // Cordial (rosemary) (ADR-066). Never a download from the button: with
    // nothing kept the answer points at the Version page.
    if crate::launch::effective_runtime(config.borrow().game_runtime.as_deref()) == Some("rosemary") {
        // No Rosemary is the same answer as no build (ADR-068), unless
        // CORDIAL_ROSEMARY names a missing file: nothing would fetch, so the
        // runtime's message is better than a download loop.
        if cordial_update::rosemary::present_now().is_none() && cordial_update::rosemary::fetchable() {
            return Outcome::NoBuild;
        }
        let root = cordial_update::store::macos_root();
        let pinned = config.borrow().rosemary_build.clone();
        let Some(app) = cordial_update::mac::install::playable(&root, pinned.as_deref())
            .and_then(|upload| cordial_update::mac::install::installed_app(&root, &upload))
        else {
            return Outcome::NoBuild;
        };
        return start_rosemary(window, join, lifecycle, &profile_name, &app);
    }

    // The profile's pin or Latest; a pin that cannot be honoured refuses rather
    // than handing back another build.
    let build = match profile::dir(&profile_name).map_err(NotFound::Unusable).and_then(|d| install::resolve(&d)) {
        Ok(build) => build,
        Err(NotFound::NoBuild) => return Outcome::NoBuild,
        Err(NotFound::Unusable(message)) => return Outcome::Failed(message),
    };
    start(window, join, lifecycle, &profile_name, build, None)
}

/// From the profile's claim to a running client, for either build.
fn start(
    window: &gtk::Window,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    profile_name: &str,
    build: install::Build,
    vr: Option<launch::VrLaunch>,
) -> Outcome {
    start_attempt(window, join, lifecycle, profile_name, build, vr, Attempt::first())
}

/// Where a press of Play is in the freeze recovery (#92) and what a restart
/// carries over, the link and account routing having been consumed by the first
/// spawn.
#[derive(Clone)]
struct Attempt {
    restarts: u32,
    carried: Option<(Option<String>, Option<cordial_shell::secrets::Store>)>,
}

impl Attempt {
    fn first() -> Self {
        Attempt { restarts: 0, carried: None }
    }
}

fn record_last_build(profile_name: &str, lib_dir: &std::path::Path) {
    // What this profile's client is running, for the Version page's warning
    // about moving it to an older build. Only a store entry is recorded: the
    // `CORDIAL_APK` override and the Quest build are not versions of the store.
    if let Some(entry) = cordial_update::store::entry_at(lib_dir)
        && let Some(version) = entry.file_name().and_then(|n| n.to_str())
        && let Ok(dir) = profile::dir(profile_name)
        && let Err(e) = profile::record_last_roblox_version(&dir, version)
    {
        tracing::warn!(target: "launch", "could not record the build {profile_name:?} last ran: {e}");
    }
}

fn start_attempt(
    window: &gtk::Window,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    profile_name: &str,
    build: install::Build,
    vr: Option<launch::VrLaunch>,
    attempt: Attempt,
) -> Outcome {
    // ADR-012's claim, before the process exists so a refusal costs nothing.
    // One lock covers both builds: the Quest storage is inside the profile
    // (ADR-053).
    let claim = match profile::acquire(profile_name) {
        Ok(claim) => claim,
        Err(profile::Error::Busy(name, holder)) => return Outcome::ProfileBusy(name, holder),
        Err(e) => return Outcome::Failed(e.to_string()),
    };

    // Account routing authenticated exact identity and cookie bytes before the
    // old client released the lock. Re-check them under it; returning drops the
    // claim before manual recovery.
    let secret_store = match &attempt.carried {
        Some((_, store)) => *store,
        None => match join.matched_store_if_current(profile_name, claim.profile_dir()) {
            Ok(store) => store,
            Err(()) => {
                join.clear_profile_match();
                return Outcome::ProfileChanged;
            }
        },
    };

    // Read rather than taken: everything above this can still refuse, and a
    // busy profile that also cost the user their link would be two failures for
    // one press. It is cleared below, once there is a process holding it.
    let url = match &attempt.carried {
        Some((url, _)) => url.clone(),
        None => join.peek(),
    };
    let relaunch = (url.clone(), secret_store, vr.clone());
    // A restart after a freeze carries its link with it, so whatever is waiting
    // by now was clicked since and is not this launch's to clear.
    let first = attempt.carried.is_none();
    let freeze_watch = freeze_watch_for(claim.profile_dir(), vr.is_some());
    let instance = match launch::spawn(
        &build,
        claim,
        launch::LaunchRequest { run_seconds: run_seconds_override(), join_url: url.as_deref(), secret_store, vr },
    ) {
        Ok(instance) => instance,
        Err(message) => return Outcome::Failed(message),
    };
    crate::log_report::ran(profile_name);
    let started_at = std::time::Instant::now();
    let pinned = profile::dir(profile_name).ok().and_then(|d| profile::pinned_version(&d)).is_some();
    if first {
        join.clear();
    }
    record_last_build(profile_name, &build.lib_dir);
    lifecycle.client_started();
    // From here Settings changes reach this client as well as the next launch:
    // see `live`. Registered with the values its environment carried, so a
    // change made while it loads is sent once its socket exists.
    if let Some(session) = instance.session.clone() {
        crate::live::register(instance.pid(), session, instance.launched_with.clone());
    }

    let notice = (attempt.restarts > 0)
        .then(|| freeze_recovery::status_line(attempt.restarts + 1, freeze_recovery::MAX_RESTARTS + 1));
    let starting = starting_dialog_with(window, profile_name, url.is_some(), notice.as_deref());

    // `SIGCHLD` through `child_watch_add_local`, not a timer, and GLib must be
    // the only reaper (`launch::Instance::pid`). The one-shot below only closes
    // the dialog; the child watch closes it and then decides about the crash
    // page in one callback.

    // A restart's status line is the only thing the user is told, so it
    // stays up long enough to be read rather than for the early-exit check.
    let linger = if notice.is_some() { RECOVERY_NOTICE } else { EARLY_EXIT_CHECK };
    let starting = StartingDialog::new(starting);
    starting.close_after(linger);

    // Hold the application while a client runs: this process reads the child's
    // pipes, so closing the launcher would lose the session file and crash page
    // (ADR-031). The child watch drops the guard.
    let hold = window.application().map(|app| app.hold());

    let freeze = FreezeState::default();
    if let Some(supervisor) = freeze_watch {
        watch_for_freeze(window, lifecycle, instance.pid(), supervisor, freeze.clone());
    }
    let build_again = build.clone();
    let profile_again = profile_name.to_owned();

    let window = window.clone();
    let join = join.clone();
    let lifecycle = lifecycle.clone();
    let pid = glib::Pid(instance.pid() as i32);
    glib::child_watch_add_local(pid, move |_, wait_status| {
        crate::live::unregister(pid.0 as u32);
        freeze.exited.set(true);
        // Named rather than left to the closure's drop, because *when* it is
        // released is the whole point: the application must not quit before
        // the crash page below has been put on screen.
        let _released_once_this_client_is_gone = &hold;
        starting.close();
        let remaining_clients = lifecycle.client_finished();
        // A closed launcher must not pop a crash page over the desktop. Hidden
        // is not the test: a browser-started launcher is hidden but not closed
        // (`LaunchLifecycle::dismissed`).
        if left_dismissed(&window, &lifecycle, remaining_clients) {
            return;
        }
        let _ = WidgetExt::activate_action(&window, "win.game-closed", None);
        // Before the freeze recovery too, which would restart the client that the
        // user just asked to have closed.
        if lifecycle.is_closing(&profile_again) {
            let status = std::process::ExitStatus::from_raw(wait_status);
            tracing::info!(target: "launch", "the client {status}, closed for the next launch; no crash page");
            return;
        }
        // Stopped by us for freezing at startup (#92): neither crash nor clean
        // exit. It is reaped, so its lock is free for the relaunch.
        if freeze.stopped.get() {
            let (url, store, vr) = relaunch.clone();
            let next = Attempt { restarts: attempt.restarts + 1, carried: Some((url, store)) };
            after_freeze(&window, &join, &lifecycle, &profile_again, build_again.clone(), vr, next);
            return;
        }
        // GLib hands back the raw `waitpid` status, which is exactly what
        // `ExitStatusExt::from_raw` takes, so signal deaths keep their signal
        // and `crash::is_crash` sees the same value `try_wait` used to give it.
        let status = std::process::ExitStatus::from_raw(wait_status);
        let exit = Exit { client: "client", clean_note: "; no crash page", pinned, started_at };
        report_exit(&window, &lifecycle, remaining_clients, status, &instance, exit);
    });

    Outcome::Started
}

/// What to do about a client the shell stopped for freezing: launch it again, or
/// give up and say so.
fn after_freeze(
    window: &gtk::Window,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    profile_name: &str,
    build: install::Build,
    vr: Option<launch::VrLaunch>,
    next: Attempt,
) {
    // How many restarts came before the launch that froze.
    let restarts = next.restarts - 1;
    match freeze_recovery::after_freeze(restarts) {
        freeze_recovery::Next::Restart { attempt: n, of } => {
            tracing::warn!(
                target: "launch",
                "{} Launching attempt {n} of {of}.",
                freeze_recovery::status_line(n, of)
            );
            match start_attempt(window, join, lifecycle, profile_name, build, vr, next) {
                Outcome::Started => {}
                Outcome::Failed(message) => {
                    window.present();
                    alert(window, "Roblox could not start", &message);
                }
                _ => {
                    window.present();
                    alert(
                        window,
                        "Roblox could not restart",
                        "The profile was still in use when Cordial tried to start it again. \
                         Press Play to try once more.",
                    );
                }
            }
        }
        freeze_recovery::Next::GiveUp => {
            window.present();
            alert(window, freeze_recovery::GIVE_UP_HEADING, &freeze_recovery::give_up_body());
        }
    }
}

/// Whether the user has closed the launcher, in which case there is nothing to
/// show for this client's exit. Destroys the window if it was the last one.
fn left_dismissed(window: &gtk::Window, lifecycle: &LaunchLifecycle, remaining_clients: usize) -> bool {
    if !lifecycle.dismissed(window) {
        return false;
    }
    // Nothing left to stay for, unless a link is still being looked up.
    if remaining_clients == 0 && !lifecycle.link_waiting() {
        window.destroy();
    }
    true
}

/// How one runtime's client is named when it exits, and what the crash page
/// needs to know about how it was started.
struct Exit {
    client: &'static str,
    /// Ends the log line for a clean exit.
    clean_note: &'static str,
    pinned: bool,
    started_at: std::time::Instant,
}

/// Decide what an exited client's status means and put that on screen.
fn report_exit(
    window: &gtk::Window,
    lifecycle: &LaunchLifecycle,
    remaining_clients: usize,
    status: std::process::ExitStatus,
    instance: &launch::Instance,
    exit: Exit,
) {
    let Exit { client, clean_note, pinned, started_at } = exit;
    // The reaped status can arrive before the reader thread records Xlib's last
    // line, which `is_crash` needs; a short grace, at worst leading to a crash
    // page.
    std::thread::sleep(Duration::from_millis(50));
    let output = instance.recent_output();
    // Without the client's output, which belongs on the page only; `launch.rs`
    // keeps it in memory.
    let presentation = exit_presentation(
        crash::is_crash(&status, &output),
        remaining_clients,
        window.is_visible(),
        lifecycle.link_waiting(),
    );
    match presentation {
        ExitPresentation::Crash if crate::cli::playing() => quit_after_crash(window, &status, &output),
        ExitPresentation::Crash => {
            tracing::warn!(target: "launch", "the {client} {status}; showing the crash page");
            window.present();
            let send_logs = lifecycle.settings.as_ref().filter(|_| crate::usage::counted_here());
            let send_logs = send_logs.map(|(config, path)| {
                let row = settings::send_logs_row(config, path);
                let describe = |row: &adw::SwitchRow| {
                    row.set_subtitle(if row.is_active() {
                        "This crash will be reported the next time Cordial starts."
                    } else {
                        "Turn on to report this crash the next time Cordial starts. Later sessions are reported too."
                    });
                };
                describe(&row);
                row.connect_active_notify(describe);
                row
            });
            crash::present(
                window,
                &status,
                &instance.command_line,
                &output,
                crash::pinned_hint(pinned, started_at.elapsed()),
                send_logs.as_ref(),
            );
        }
        ExitPresentation::Close => {
            tracing::info!(target: "launch", "the {client} exited cleanly ({status}){clean_note}");
            // A browser launch never mapped its picker, but it still counts as
            // an application window. Close only after the final clean client;
            // `close()` does not remove a never-mapped window, hence `quit`
            // too. `hold` lasts until both return (ADR-031).
            window.close();
            if let Some(app) = window.application() {
                app.quit();
            }
        }
        ExitPresentation::Keep => {
            tracing::info!(target: "launch", "the {client} exited cleanly ({status}){clean_note}");
        }
    }
}

/// What a crash does under `--play`, where nobody is looking at a window that
/// was never shown. What the crash page would have quoted goes to stderr
/// instead, and the exit status says it was not a clean exit.
fn quit_after_crash(window: &gtk::Window, status: &std::process::ExitStatus, output: &str) {
    tracing::warn!(target: "launch", "the client {status}; quitting");
    eprintln!("cordial: the game {status}\n{output}");
    crate::cli::set_status(status.code().map_or(1, |c| c.clamp(1, 255) as u8));
    window.close();
    if let Some(app) = window.application() {
        app.quit();
    }
}

/// From the profile's claim to a running macOS client (ADR-066):
/// [`start_attempt`] without the Android parts (no freeze watch, build record
/// or restart), with the same hold and child watch.
fn start_rosemary(
    window: &gtk::Window,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    profile_name: &str,
    app: &std::path::Path,
) -> Outcome {
    let claim = match profile::acquire(profile_name) {
        Ok(claim) => claim,
        Err(profile::Error::Busy(name, holder)) => return Outcome::ProfileBusy(name, holder),
        Err(e) => return Outcome::Failed(e.to_string()),
    };
    // Read, not taken, so a refusal does not cost the link. The routed account
    // is not carried: `spawn_rosemary` hands over the profile's own sign-in
    // when its prefix is first made.
    let url = join.peek();
    let instance = match launch::spawn_rosemary(app, claim, url.as_deref()) {
        Ok(instance) => instance,
        Err(message) => return Outcome::Failed(message),
    };
    crate::log_report::ran(profile_name);
    let started_at = std::time::Instant::now();
    let joining = join.peek().is_some();
    join.clear();
    lifecycle.client_started();
    // The same registration Android's client gets, so Settings reach it and
    // the launcher can ask it to stop over cordial.runtime/1.
    if let Some(session) = instance.session.clone() {
        crate::live::register_runtime(
            instance.pid(),
            session,
            instance.launched_with.clone(),
            launch::ROSEMARY_RUNTIME_ID,
        );
    }
    // The same "Starting Roblox" window Android shows. Rosemary has no event
    // that says the game is up yet, so it lingers for a fixed time, longer than
    // Android's because the macOS client takes far longer to load.
    let starting = starting_dialog_with(window, profile_name, joining, None);
    let starting = StartingDialog::new(starting);
    starting.close_after(ROSEMARY_STARTING_LINGER);
    // Closed once the client logs its render view (INFERRED stable across
    // Roblox builds); the timer is the fallback.
    if starting.window.is_some() {
        let starting = starting.clone();
        let tail = instance.tail_handle();
        glib::timeout_add_local(Duration::from_millis(200), move || {
            if starting.closed.get() {
                return glib::ControlFlow::Break;
            }
            let up = tail.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|l| l.contains("RenderView created"));
            if up {
                starting.close();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }
    let hold = window.application().map(|app| app.hold());
    let window = window.clone();
    let lifecycle = lifecycle.clone();
    let profile_name = profile_name.to_owned();
    let pid = glib::Pid(instance.pid() as i32);
    glib::child_watch_add_local(pid, move |_, wait_status| {
        crate::live::unregister(pid.0 as u32);
        let _released_once_this_client_is_gone = &hold;
        starting.close();
        let remaining_clients = lifecycle.client_finished();
        if left_dismissed(&window, &lifecycle, remaining_clients) {
            return;
        }
        let _ = WidgetExt::activate_action(&window, "win.game-closed", None);
        let status = std::process::ExitStatus::from_raw(wait_status);
        if lifecycle.is_closing(&profile_name) {
            tracing::info!(target: "launch", "the macOS client {status}, closed for the next launch; no crash page");
            return;
        }
        let exit = Exit { client: "macOS client", clean_note: "", pinned: false, started_at };
        report_exit(&window, &lifecycle, remaining_clients, status, &instance, exit);
    });
    Outcome::Started
}

/// Shared between the poll that notices a startup freeze and the child watch
/// that finds the client gone. Both run on the GTK main context, one at a time,
/// so `Cell`s are enough.
#[derive(Clone, Default)]
struct FreezeState {
    exited: Rc<Cell<bool>>,
    /// Set by the poll when it has told the client to stop, so the child watch
    /// restarts it instead of showing a crash page for a `SIGTERM`.
    stopped: Rc<Cell<bool>>,
}

/// The watcher for a client about to start, unless the recovery is switched off
/// with `CORDIAL_NO_FREEZE_RESTART=1`.
fn freeze_watch_for(profile_dir: &std::path::Path, vr: bool) -> Option<freeze_recovery::Supervisor> {
    if !freeze_recovery::enabled(std::env::var("CORDIAL_NO_FREEZE_RESTART").ok().as_deref()) {
        return None;
    }
    let build = if vr { profile::Build::Quest } else { profile::Build::Phone };
    Some(freeze_recovery::Supervisor::new(freeze_recovery::logs_dir(profile_dir, build)))
}

/// Read the new client's engine log until it is healthy, frozen or never going
/// to say (#92), and stop a frozen one. Not watched once the launcher's window
/// is gone: killing the client would only lose it.
fn watch_for_freeze(
    window: &gtk::Window,
    lifecycle: &LaunchLifecycle,
    pid: u32,
    mut supervisor: freeze_recovery::Supervisor,
    state: FreezeState,
) {
    let (window, lifecycle) = (window.clone(), lifecycle.clone());
    glib::timeout_add_local(FREEZE_POLL, move || {
        if state.exited.get() || lifecycle.dismissed(&window) {
            return glib::ControlFlow::Break;
        }
        if supervisor.timed_out() {
            tracing::debug!(
                target: "launch",
                "no finalize in the client's log after {}s; not watching for a freeze (#92)",
                freeze_recovery::WATCH_FOR.as_secs()
            );
            return glib::ControlFlow::Break;
        }
        match supervisor.poll() {
            freeze_recovery::Verdict::Undecided => glib::ControlFlow::Continue,
            freeze_recovery::Verdict::Healthy => {
                tracing::debug!(
                    target: "launch",
                    "the client (pid {pid}) got past its first finalize; not a startup freeze (#92)"
                );
                glib::ControlFlow::Break
            }
            freeze_recovery::Verdict::Frozen => {
                tracing::warn!(
                    target: "launch",
                    "the client (pid {pid}) logged `Forcing finalize` with no render view \
                     released and no controller teardown for {}s: stuck starting (#92); stopping it",
                    freeze_recovery::FROZEN_AFTER.as_secs()
                );
                match freeze_recovery::terminate(pid) {
                    Ok(()) => {
                        state.stopped.set(true);
                        let exited = state.exited.clone();
                        glib::timeout_add_local_once(FREEZE_KILL_AFTER, move || {
                            if !exited.get() {
                                tracing::warn!(target: "launch", "the stuck client (pid {pid}) ignored SIGTERM; killing it");
                                let _ = freeze_recovery::kill(pid);
                            }
                        });
                    }
                    Err(e) => tracing::warn!(target: "launch", "could not stop the stuck client: {e}"),
                }
                glib::ControlFlow::Break
            }
        }
    });
}

/// Shorten a session, for testing. `--run` is a hard timer in `cordial-run` and
/// the launcher's own default is a day, which is unhelpful when what is being
/// checked is that a launch happens at all.
fn run_seconds_override() -> Option<u64> {
    std::env::var("CORDIAL_SHELL_RUN_SECONDS").ok().and_then(|v| v.parse().ok())
}

/// The refusal for a held profile. Not phrased as an error, and not "close the
/// other window": the holder may have none. It names the process and offers to
/// stop it or choose another profile.
// These are what a launch needs to be retried, and no existing struct groups them.
#[allow(clippy::too_many_arguments)]
fn profile_busy(
    parent: &gtk::Window,
    toasts: &adw::ToastOverlay,
    config: &Rc<RefCell<ShellConfig>>,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    mode: Mode,
    name: &str,
    holder: Option<profile::Holder>,
) {
    let ours = holder.as_ref().filter(|h| h.is_cordial()).cloned();
    let body = busy_body(holder.as_ref());

    // `AlertDialog` draws inside the parent: a separate toplevel gave focus to
    // whatever was behind on dismissal.
    let dialog = adw::AlertDialog::builder().heading(format!("Profile {name} is already in use")).body(body).build();
    // "Cancel", not "Close", beside "Close It and Launch".
    dialog.add_response("cancel", "Cancel");
    dialog.add_response("profile", "Choose a Profile");
    if ours.is_some() {
        dialog.add_response("stop", "Close It and Launch");
        dialog.set_response_appearance("stop", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("stop"));
    } else {
        dialog.set_response_appearance("profile", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("profile"));
    }

    let parent_window = parent.clone();
    let toasts = toasts.clone();
    let config = config.clone();
    let join = join.clone();
    let lifecycle = lifecycle.clone();
    let name = name.to_owned();
    dialog.connect_response(None, move |_, response| {
        match response {
            // The switcher is the header bar's profile button; activating the
            // window's action rather than building a second chooser here keeps one
            // construction site.
            "profile" => {
                let _ = parent_window.activate_action("win.profile", None);
            }
            "stop" => {
                if let Some(h) = ours.clone() {
                    close_then_launch(
                        parent_window.clone(),
                        toasts.clone(),
                        config.clone(),
                        join.clone(),
                        lifecycle.clone(),
                        mode,
                        &name,
                        h,
                    );
                }
            }
            _ => {}
        }
    });
    dialog.present(Some(parent));
}

/// What the refusal says, given who holds the profile; pure, so the wording is
/// tested.
fn busy_body(holder: Option<&profile::Holder>) -> String {
    // Short on purpose: the buttons say what can be done.
    match holder {
        Some(h) if h.is_cordial() => {
            let started = h.running_for_text().map(|t| format!(", up {t}")).unwrap_or_default();
            format!("Another Cordial client has it open (process {}{started}).", h.pid)
        }
        // Kept longer than the others, because this is the one case Cordial
        // will not act on and the user has to go and find the process itself.
        Some(h) => format!("Process {} has it open, and it is not a Cordial client:\n\n{}", h.pid, h.command),
        None => "Something else has it open, and Cordial cannot tell what.".to_string(),
    }
}

/// Stop the client holding a profile, then launch once it is gone. Waits on
/// [`profile::Holder::has_exited`], not a sleep, and escalates: see
/// [`escalation_for`] and [`profile::Holder::force_stop`].
// These are what a launch needs once the other client has gone, and no existing struct groups them.
#[allow(clippy::too_many_arguments)]
fn close_then_launch(
    window: gtk::Window,
    toasts: adw::ToastOverlay,
    config: Rc<RefCell<ShellConfig>>,
    join: PendingJoin,
    lifecycle: LaunchLifecycle,
    mode: Mode,
    name: &str,
    holder: profile::Holder,
) {
    // A link can put a second question over the first. One wait is enough, and a
    // second would leave the first one's message up for good.
    if lifecycle.closing.borrow().is_some() {
        return;
    }
    if let Err(message) = holder.ask_to_stop() {
        alert(&window, "Could not close the other client", &message);
        return;
    }
    // One toast for the whole wait, reworded as it goes on: a second one would
    // queue behind it and never be seen.
    let toast = adw::Toast::builder().title("Closing the other Roblox client…").timeout(0).build();
    toast.set_use_markup(false);
    lifecycle.closing.replace(Some((name.to_owned(), toast.clone())));
    toasts.add_toast(toast.clone());

    // Sampled before waiting, as `stuck_diagnosis` needs two samples to tell
    // slow from stopped.
    let started_cpu = holder.cpu_ticks();
    let waited = Cell::new(Duration::ZERO);
    let stage = Cell::new(Escalation::KeepWaiting);

    glib::timeout_add_local(STOP_POLL, move || {
        if holder.has_exited() {
            lifecycle.done_closing();
            activate_roblox(&window, &toasts, &config, &join, &lifecycle, mode);
            return glib::ControlFlow::Break;
        }
        waited.set(waited.get() + STOP_POLL);
        let now = escalation_for(waited.get());

        // Each tier's action fires once, on the tick the stage first advances
        // into it.
        if now != stage.get() {
            stage.set(now);
            match now {
                Escalation::KeepWaiting => {}
                Escalation::Warn => {
                    let diagnosis = stuck_diagnosis(started_cpu, holder.cpu_ticks(), holder.wchan().as_deref());
                    tracing::warn!(
                        target: "launch",
                        "process {} still stopping after {}s: {diagnosis}",
                        holder.pid,
                        waited.get().as_secs()
                    );
                    toast.set_title(&format!(
                        "Still closing the other Roblox client (process {}). {diagnosis}",
                        holder.pid
                    ));
                }
                Escalation::Kill => {
                    tracing::warn!(
                        target: "launch",
                        "process {} has not stopped after {}s; forcing it closed",
                        holder.pid,
                        waited.get().as_secs()
                    );
                    if let Err(message) = holder.force_stop() {
                        lifecycle.done_closing();
                        alert(&window, "Could not close the other client", &message);
                        return glib::ControlFlow::Break;
                    }
                    toast.set_title(&format!("Process {} did not respond; closing it and continuing.", holder.pid));
                }
                Escalation::GiveUp => {
                    // Surviving `SIGKILL` means uninterruptible I/O in the
                    // kernel, so say that.
                    lifecycle.done_closing();
                    alert(
                        &window,
                        "The other client will not close",
                        &format!(
                            "Process {} did not stop even after being forced to close. This is \
                             unusual — it is likely stuck waiting on the kernel rather than on \
                             Roblox. Wait a moment and press Play again, or investigate the \
                             process yourself (its pid is {}).",
                            holder.pid, holder.pid
                        ),
                    );
                    return glib::ControlFlow::Break;
                }
            }
        }
        glib::ControlFlow::Continue
    });
}

/// What to do about a client asked to stop that has not, given how long ago.
/// Pure, so the thresholds are testable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Escalation {
    /// Nothing worth doing or saying yet.
    KeepWaiting,
    /// Worth telling the user something, and worth naming what the wait looks
    /// like — see [`stuck_diagnosis`] — but not yet worth acting on: this is
    /// still within reach of an ordinary graceful shutdown.
    Warn,
    /// Long enough that it is no longer being treated as ordinary. `SIGKILL`,
    /// once, and keep waiting for the kernel to actually reap it.
    Kill,
    /// `SIGKILL` was sent and the process is still here. Nothing left to
    /// escalate to; say so.
    GiveUp,
}

/// When a client still running after `SIGTERM` is mentioned to the user. Real
/// shutdowns have outlasted this, so it is not the point to give up.
const STOP_WARN: Duration = Duration::from_secs(10);

/// When a client is treated as unresponsive and sent `SIGKILL`. A shutdown can
/// wait 5 s on a keyring write (`secrets::CALL_TIMEOUT`) and then flush
/// storage, well within this.
const STOP_KILL: Duration = Duration::from_secs(30);

/// When to give up on a client that survived `SIGKILL`, possible only in
/// uninterruptible I/O (`D`), which waiting does not shorten.
const STOP_GIVE_UP: Duration = Duration::from_secs(35);

fn escalation_for(elapsed: Duration) -> Escalation {
    if elapsed >= STOP_GIVE_UP {
        Escalation::GiveUp
    } else if elapsed >= STOP_KILL {
        Escalation::Kill
    } else if elapsed >= STOP_WARN {
        Escalation::Warn
    } else {
        Escalation::KeepWaiting
    }
}

/// What to say about a client still running past [`STOP_WARN`], from two CPU
/// samples and the main thread's wait channel: CPU use separates "wait" from
/// "stuck".
fn stuck_diagnosis(before: Option<u64>, after: Option<u64>, wchan: Option<&str>) -> String {
    let activity = match (before, after) {
        (Some(b), Some(a)) if a > b => {
            "It has used CPU time since being asked to close, so it is doing something rather \
             than stuck."
                .to_string()
        }
        (Some(_), Some(_)) => "It has used no CPU time since being asked to close.".to_string(),
        _ => "Its CPU use could not be read.".to_string(),
    };
    match wchan {
        Some(w) => format!("{activity} The kernel reports it waiting in {w}."),
        None => activity,
    }
}

/// How often to look for the old client having gone.
const STOP_POLL: Duration = Duration::from_millis(250);

/// Say something went wrong in a dialog to be acknowledged, as each of these
/// needs an action; toasts are for the good case. Logged too, or a report from
/// somebody who closed the dialog has nothing about it.
pub fn alert(parent: &gtk::Window, heading: &str, body: &str) {
    tracing::warn!(target: "launch", "{}", alert_line(heading, body));
    // In-window, for the reason `profile_busy` gives: a toplevel dialog gives
    // focus away when it closes.
    let dialog = adw::AlertDialog::builder().heading(heading).body(body).build();
    dialog.add_response("ok", "Close");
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
        // This is the regression test for the actual report: ten seconds was
        // the whole budget before, and a real shutdown reached it. Now it must
        // be a status update, not a give-up.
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
