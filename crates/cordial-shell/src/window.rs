//! The shell window: [`cordial_shell::host_window`]'s window with the landing page
//! in its content slot.
//!
//! ADR-002 calls the core shell "a bridge measured in milliseconds, not a
//! product" — window, landing page, and an escape hatch to settings. Nothing here
//! should grow features; anything richer belongs to the UI plugin that takes
//! over at T3.
//!
//! What this file owns beyond the widgets is the *decision*: ADR-002's
//! correction says a plugin declares what and core decides how, and this is
//! core deciding. The page activates an action; everything between that and
//! a running client — finding a build, claiming a profile, refusing when the
//! profile is taken, saying so when there is nothing installed — happens here,
//! and every branch of it ends in something the user can see.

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
use crate::shell_config::ShellConfig;
use crate::updater;
use crate::window_state;
use cordial_shell::freeze_recovery;
use cordial_shell::host_window::HostWindow;
use cordial_shell::profile;
use cordial_shell::refresh_watch;

mod browser_join;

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

/// How long the "starting" dialog stays up before it is taken away.
///
/// `cordial-run` reaching its first frame takes seconds; failing at load takes
/// a fraction of one. This used to be the *only* moment the launcher ever asked
/// whether the client was still alive, which meant a crash ten minutes into a
/// session produced nothing at all -- the window simply vanished. It is now
/// only the dialog's timer, and the one timer left in this path: the process is
/// watched by `SIGCHLD` (see [`try_launch`]) and not by a clock at all.
///
/// It is a one-shot rather than a deadline the watch also has to respect, which
/// is what makes it safe to have two sources here -- see [`try_launch`] for the
/// ordering argument.
const EARLY_EXIT_CHECK: std::time::Duration = std::time::Duration::from_secs(3);

/// How long the "Roblox got stuck starting" line stays up on a restart.
/// How long Rosemary's "Starting Roblox" window stays up. Measured nowhere yet:
/// a first launch took on the order of half a minute to a window.
const ROSEMARY_STARTING_LINGER: std::time::Duration = std::time::Duration::from_secs(25);
const RECOVERY_NOTICE: std::time::Duration = std::time::Duration::from_secs(6);

/// How often a new client's log is read for the startup freeze (#92). Once a
/// second is far more often than a five-second verdict needs, and the reading
/// stops at the first decision, which a healthy start reaches in a few seconds.
const FREEZE_POLL: Duration = Duration::from_secs(1);

/// How long a stopped client has to exit on `SIGTERM` before it is killed.
const FREEZE_KILL_AFTER: Duration = Duration::from_secs(5);

/// The dialog shown while the client starts.
///
/// **The progress bar is indeterminate on purpose**: the shell holds a pid, not
/// a progress channel.
///
/// The icon is Cordial's own, customised only by pointing at a file. Roblox's
/// icons are their assets and AGENTS.md rules out vendoring any of them.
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

    // Stop the pulse whenever the dialog goes, however it goes -- closed here
    // when the client is up, or closed by the early-exit path when it is not.
    // A timeout left running against a dropped widget is a warning per frame
    // for the rest of the session.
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
        if !self.closed.replace(true) {
            if let Some(window) = &self.window {
                window.close();
            }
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
    let lifecycle = LaunchLifecycle { links: Some(join.clone()), ..Default::default() };

    // The header bar's start, as a labelled menu button; `profile_switcher.rs`
    // has the reasoning, which reverses this window's earlier answer. What used
    // to be a row above the launch button is a button and a caption now, and
    // the caption is empty and hidden unless the profile has something to say
    // that changes what pressing Play does.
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
        let (refresh, page) = (switcher.refresh.clone(), page.clone());
        Rc::new(move || {
            refresh();
            page.describe();
        })
    };
    if let Some(name) = profile_button.child() {
        let page = page.clone();
        name.connect_notify_local(Some("label"), move |_, _| page.describe());
    }

    // The banner sits above the page rather than inside it, so that a queued
    // join reads as a message about the window instead of a third control in
    // the composition. It expands nothing while it is hidden, which
    // is why the launcher looks the same as it always did on every run where no
    // link arrives.
    let body = gtk::Box::new(gtk::Orientation::Vertical, 0);
    // Above the join banner: it is about the whole session and standing, where
    // a queued join is about one click. Not revealed on Wayland, so the
    // launcher there is unchanged.
    let x11_notice = crate::x11_notice::build(crate::x11_notice::running_on_x11());
    body.append(&x11_notice);
    body.append(join.banner());
    body.append(&page);
    toasts.set_child(Some(&body));

    // --- seam for the engine's surface -----------------------------------
    // This is the same window definition `cordial-runtime` builds to host the
    // engine's Wayland surface (`host_window`; ADR-011 on why there must not be
    // two). The two processes are separate, so nothing is handed over yet.
    //
    // For the T3 handoff, swap a second child in under the toolbar view (a
    // `gtk::Stack` page) rather than building another window: ADR-002 wants the
    // shell retained and hidden, not destroyed, in case the UI plugin crashes.
    // -----------------------------------------------------------------------

    // Whatever was last saved for the profile this shell is about to launch,
    // read before the window exists so a saved size reaches `HostWindow::new`
    // rather than a resize following on afterwards -- see `window_state.rs`
    // for where this is stored and why per profile. `profile::dir` refuses an
    // unusable name outright rather than sanitising it, and an unreadable name
    // here is the same as one with nothing saved: windowed, at the built-in
    // default below.
    let initial_profile = config.borrow().profile.clone();
    let initial_window = profile::dir(&initial_profile)
        .ok()
        .map(|d| window_state::load(&d, window_state::Which::Launcher))
        .unwrap_or_default();

    // Kept as a pure function, the same reason `host_window.rs`'s own
    // `fit_within` is one, so the fallback is testable without a display.
    // [`DEFAULT_WIDTH`] carries why the built-in size is the size it is, and
    // why Settings rather than this window's own content is what decides it.
    let (initial_width, initial_height) = initial_size(&initial_window);
    let host = HostWindow::new(&cordial_shell::host_window::title(), initial_width, initial_height, &toasts);

    host.header().pack_end(&primary_menu_button());
    // The profile, at the start of the header bar, opposite the menu: the
    // context the window is acting in, rather than an action on it.
    host.header().pack_start(&profile_button);
    // The page says the version. The window's real title keeps the commit too,
    // for the task switcher and for a bug report.
    host.header().set_show_title(false);
    let refresh_profile_row = follow_header_bar(&host, &page, x11_notice, join.banner().clone(), refresh_profile_row);

    let window = host.window().clone().downcast::<adw::Window>().expect("the launcher draws its own bar");
    // `HostWindow` is deliberately application-less — the runtime has no
    // `GApplication` — so the shell binary attaches its own here, which is
    // what makes the window keep `app` alive and quit with it.
    window.set_application(Some(app));

    // The other half of the joke, and the half that is actually seen: the task
    // switcher and the dock take the icon from here. `APP_ID` deliberately does
    // not change -- it is the single-instance key and has to match the desktop
    // file's own name -- so the brand rides on the window's icon rather than on
    // the application's identity. Both icons ship, so this name always
    // resolves; see `branding`, which also explains why nothing polls for the
    // date and why the repository never rebrands.
    window.set_icon_name(Some(cordial_shell::branding::current().icon()));

    // Immediately left of Settings, which is what packing it second at the end
    // produces, and always present. A control that comes and goes is hard to
    // find at the moment you want it and moves everything beside it when it
    // arrives — and this one answers "which Roblox build am I on", which is
    // worth a button whether or not anything newer exists.
    let update_button = updater::header_button(&window, config.clone());
    host.header().pack_end(&update_button);
    // Runtimes other than Android follow the same Auto update settings.
    crate::runtime_update::on_launch(
        window.upcast_ref(),
        config.clone(),
        crate::runtime_versions::updatable(config.clone(), (*config_path).clone()),
    );

    // ADR-054, decision 4. Sober's build was just copied into Cordial's store
    // by the migration, and from here its updates move when Cordial's Updates
    // run -- which does not download unasked on a metered connection (ADR-015)
    // -- instead of whenever Sober's app updated. Roblox refusing the old
    // build would then look, to this user, like Cordial breaking, so the one
    // launch that did the copy asks once whether to fetch the newest. Not
    // remembered anywhere: `offer_newest` is only true on the run that did the
    // copy, and the migration cannot do it twice.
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

    let settings_action = settings_action(&window, &config, &config_path, refresh_profile_row);
    let profile_action = profile_action(profile_button);
    let fullscreen_action = fullscreen_action(&window);
    let (launch_action, home_action, launch_vr_action) = launch_actions(&window, &toasts, &config, &join, &lifecycle);
    let join_action = join_action(&window, &toasts, &join);
    let report_action = report_action(&window, &config);
    let about_action = about_action(&window, &config);

    let closed_action = gtk::gio::SimpleAction::new("game-closed", None);
    {
        let page = page.clone();
        closed_action.connect_activate(move |_, _| page.look_again());
    }

    let actions = gtk::gio::SimpleActionGroup::new();
    actions.add_action(&closed_action);
    actions.add_action(&about_action);
    actions.add_action(&report_action);
    actions.add_action(&launch_action);
    actions.add_action(&join_action);
    actions.add_action(&home_action);
    actions.add_action(&launch_vr_action);
    actions.add_action(&settings_action);
    actions.add_action(&profile_action);
    actions.add_action(&fullscreen_action);
    window.insert_action_group("win", Some(&actions));

    // Start playing without a press, for `just dev --play` and
    // `cordial --play` (ADR-058). It goes through the `win.launch` action, so
    // that what a program starts is what the button starts. The delay lets the
    // window be presented first, or a dialog from the launch would have nothing
    // behind it. Under `--play` the window is never presented (`cli::playing`)
    // and a failure leaves through the exit status.
    if std::env::var_os("CORDIAL_AUTOSTART").is_some() || crate::cli::playing() {
        let window = window.clone();
        glib::timeout_add_local_once(Duration::from_millis(400), move || {
            WidgetExt::activate_action(&window, "win.launch", None).ok();
        });
    }
    bind_accels(&window, config.borrow().fullscreen_accel.trim());
    remember_window_state(&window, &config, &join, &lifecycle);

    // Focus starts on the thing the window is for, so that a keyboard launches
    // with Return and nothing else. Left alone it lands on the profile button,
    // which is the first focusable widget and the one control here that is not
    // the point. GTK only *draws* a focus ring once a key has been pressed, so
    // this costs nothing visually on a window nobody types into.
    // Spelled out because `GtkWindowExt` and `RootExt` both offer `set_focus`
    // and neither is more obviously meant than the other.
    GtkWindowExt::set_focus(&window, Some(page.first_focus()));
    page.attach_keys(&window);

    // Construct without mapping: browser joins only need the picker on fallback.
    // GTK remembers these state requests until an explicit presentation.
    // Before fullscreen, so that a window saved as both comes back as both and
    // leaving fullscreen drops it to maximised rather than to its floating
    // size -- which is what a user who maximised it and then fullscreened it
    // is expecting to get back.
    if initial_window.maximised {
        window.maximize();
    }
    if initial_window.fullscreen {
        window.fullscreen();
    }
    open_on_start(&window, &update_button, &page);

    // This is the shell's own launcher window, not the engine's -- the two
    // are the same *definition* per ADR-011 but separate processes with
    // separate `HostWindow`s, and the one hosting the engine's subsurface is
    // built by `cordial-run`, out of reach from here. Watching this one is
    // what proves `refresh_watch` observes a real display correctly; the
    // callback is empty because there is nothing on this side of the process
    // boundary to tell -- see `refresh_watch.rs` for where the JNI wiring
    // belongs instead.
    refresh_watch::watch(&window, |_outputs| {});

    browser_shell
}

fn primary_menu_button() -> gtk::MenuButton {
    // The primary menu, rightmost. **Settings is in this menu, not a gear
    // button beside it**: the GNOME HIG makes Preferences a primary-menu item,
    // and a first run does not need the header bar, since the first-run screen
    // has its own Download button.
    let primary_menu = gtk::gio::Menu::new();
    // The bare trailing `::` is not a typo and not a bare action name: this
    // action takes a string, and everything after `::` is its target, so an
    // empty one means "open on whatever page libadwaita shows first". Naming
    // the action without a target at all logs "can't be activated due to
    // parameter type mismatch" and does nothing, which is what the header-bar
    // button this replaced had to be wired around.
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
/// there as banners and the bar come and go. Returns `refresh_profile_row` with
/// the same re-check added to it.
fn follow_header_bar(
    host: &HostWindow,
    page: &crate::landing::Page,
    x11_notice: adw::Banner,
    join_banner: adw::Banner,
    refresh_profile_row: Rc<dyn Fn()>,
) -> Rc<dyn Fn()> {
    // The layouts chosen in Settings go up under the header bar, which has no colour
    // of its own. A banner would then be under it as well, so not while one is there.
    // The page also hears here of a waiting link, which changes what its Play does.
    host.header().add_css_class("launcher-bar");
    let under_the_bar: Rc<dyn Fn()> = {
        let (toolbar, page, banners) = (host.toolbar().clone(), page.clone(), [x11_notice, join_banner.clone()]);
        Rc::new(move || {
            let under = page.goes_under_the_bar() && !banners.iter().any(|banner| banner.is_revealed());
            toolbar.set_extend_content_to_top_edge(under);
            page.set_top(if under { toolbar.top_bar_height() } else { 0 });
            page.set_link_waiting(banners[1].is_revealed());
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
    {
        let under_the_bar = under_the_bar.clone();
        join_banner.connect_revealed_notify(move |_| under_the_bar());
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
    // An action rather than only a button handler: a launch refused for a busy
    // profile also offers Settings. `AdwWindow` has no action map, hence the
    // explicit group. The string is the page to open on, empty for the first,
    // and is what `open_on_start` uses.
    let settings_action = gtk::gio::SimpleAction::new("settings", Some(glib::VariantTy::STRING));
    let window_for_settings = window.clone();
    let (config, config_path) = (config.clone(), config_path.clone());
    settings_action.connect_activate(move |_, page| {
        let settings = settings::build_preferences_window(&window_for_settings, config.clone(), config_path.clone());
        if let Some(name) = page.and_then(|p| p.str()).filter(|n| !n.is_empty()) {
            settings.set_visible_page_name(name);
        }
        // The Version page can pin the profile the launcher row describes.
        let refresh = refresh_profile_row.clone();
        settings.connect_closed(move |_| refresh());
        // **Make room for it first, if this window has not got any.** An
        // `AdwDialog` cannot be larger than its parent, and `window_state`
        // remembers a size per profile, so a small saved size would crush
        // Settings for ever. Grown here rather than floored at startup, so a
        // deliberately small launcher stays small until Settings is opened.
        // Skipped while maximised or fullscreen, where the size is the
        // compositor's.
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
    // The same arrangement for the profile button: a launch refused because the
    // profile is busy has to be able to reach the control that chooses another
    // one. It is in this window's header bar, so the action only has to open
    // its menu.
    let profile_action = gtk::gio::SimpleAction::new("profile", None);
    // **Open the menu, do not merely focus the button.** The action once called
    // `grab_focus()` on a container around the old row: nothing visible
    // happened, so pressing "Choose a Profile" on the profile-busy dialog
    // looked exactly like pressing "Cancel". Reported on 2026-08-28 as the two
    // buttons doing the same thing -- and from outside the process they did,
    // since the only difference was where keyboard focus landed behind a dialog
    // that was disappearing.
    //
    // Deferred to an idle callback because the usual caller is that dialog's
    // response handler, and the dialog is still tearing down when it fires; a
    // popover asked to open underneath a closing modal does not.
    profile_action.connect_activate(move |_, _| {
        let button = profile_button.clone();
        button.grab_focus();
        glib::idle_add_local_once(move || button.popup());
    });
    profile_action
}

fn fullscreen_action(window: &adw::Window) -> gtk::gio::SimpleAction {
    // Fullscreen, on F11, because until now there was no way for a user to ask
    // for it at all. `HostWindow::set_fullscreen` has existed throughout and its
    // only callers were `looper.rs`'s CORDIAL_SCRIPT timeline and the probes
    // under examples/ -- instrumentation, reachable by a test and by nobody
    // playing the game. A window that can be fullscreened only by a script is
    // not a window that can be fullscreened.
    //
    // F11 rather than a header-bar button: the shell's chrome is what a
    // fullscreen player is trying to get rid of, so putting the control there
    // means it disappears at the moment it is needed to come back. The
    // compositor's own binding still works and is not replaced by this; this is
    // the one that survives being told the window is a game.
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
    // Pressing Play, as an action.
    //
    // The photograph seam again, one step further than Settings: a crash page
    // cannot be seen without a launch that fails, and a launch cannot be
    // started without pressing something. AGENTS.md rules out synthesising the
    // press, and under ADR-011's Wayland there is nothing to send it to. So
    // the press is this action, reachable by name: the Play button activates it
    // too. Not a second launch path: a seam that went somewhere else would
    // prove nothing about the button.
    let launch_action = gtk::gio::SimpleAction::new("launch", None);
    {
        let window = window.clone();
        let toasts = toasts.clone();
        let config = config.clone();
        let join = join.clone();
        let lifecycle = lifecycle.clone();
        launch_action.connect_activate(move |_, _| {
            // Re-queueing the same value is deliberate: `PendingJoin` gives
            // every queue entry a distinct `Rc`, and the account lookup uses
            // that identity to reject a late result. Do it before root
            // confirmation, build discovery or profile acquisition can return,
            // while retaining the URL for a manual retry if any of them does.
            join.invalidate_lookup(&config.borrow().profile);
            activate_roblox(&window.clone().upcast(), &toasts, &config, &join, &lifecycle, Mode::Phone);
        });
    }

    // Home, in the layouts where Play is for a game: Roblox by itself. Handed a
    // `PendingJoin` of its own, so that a waiting link is neither carried nor used
    // up. A lookup still running is told as for Play, or it would start a second
    // client when it answered.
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
            activate_roblox(&window.clone().upcast(), &toasts, &config, &join, &lifecycle, Mode::Vr);
        });
    }
    (launch_action, home_action, launch_vr_action)
}

fn join_action(window: &adw::Window, toasts: &adw::ToastOverlay, join: &PendingJoin) -> gtk::gio::SimpleAction {
    // Join what was pasted into the launcher's bar.
    //
    // **Parsed by `deep_link::from_pasted`, queued as a pending join, and
    // started through `win.launch`**, so a pasted link takes the same path as a
    // desktop one from `activate_roblox` onwards, for both runtimes, and nothing
    // here builds a command. A refusal is said in a toast and in the log; the
    // log names the place and whether a private server code rode along, and
    // never the code or the pasted text. A named action rather than a closure on
    // the bar so that `CORDIAL_SHELL_PRESENT=join=...` can drive exactly what
    // the bar does. Plugins have no route to window actions, so the join box is
    // not something one can use (ADR-003, ADR-007).
    let join_action = gtk::gio::SimpleAction::new("join", Some(glib::VariantTy::STRING));
    {
        let window = window.clone();
        let toasts = toasts.clone();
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
                    let _ = WidgetExt::activate_action(&window, "win.launch", None);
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
    // **The report screen, and the only place the diagnostics block lives.**
    //
    // The primary menu, the launcher's X11 notice and the About dialog's issue
    // row all come here. There used to be two copies of the block -- a page in
    // Settings and the About dialog's Troubleshooting page -- and a reporter who
    // found one did not know about the other. Three separate reporters could
    // not find the block at all: one typed `flatpak run cordial --diagnostic`
    // and got "Invalid id", another ran `cordial --diagnostics`, got "command
    // not found", and wrote *that* into the diagnostics field of their report.
    // A menu entry named for what they are trying to do is where they look.
    let report_action = gtk::gio::SimpleAction::new("report", None);
    {
        let window = window.clone();
        let config = config.clone();
        report_action.connect_activate(move |_, _| crate::report::present(&window, &config));
    }
    report_action
}

fn about_action(window: &adw::Window, config: &Rc<RefCell<ShellConfig>>) -> gtk::gio::SimpleAction {
    // About: what this is, who made it, and where to get help. It no longer
    // carries the diagnostics block itself -- `debug_info` is what filled the
    // Troubleshooting page, and that page duplicated the report screen. The
    // issue row below opens the report screen instead of the web form, because
    // the form asks for the block and this is where it is copied from.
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
                // The Discord, under libadwaita's own "Support Questions"
                // heading, because that is where support actually happens and
                // it was reachable from nowhere in the application. `README`
                // and `SUPPORT.md` both lead with it; somebody who has already
                // installed Cordial and hit something is reading neither.
                //
                // Deliberately *not* the developer line above. "Cordial HQ" is
                // the Discord server's name, and this is where a server name
                // belongs; the people who wrote the code are the contributors,
                // which is what a GPL notice beside a licence has to mean.
                .support_url("https://discord.gg/qJzU3Xfr9b")
                // `Gpl30`, not `Gpl30Only`: the manifest says
                // `GPL-3.0-or-later` and GTK spells that distinction in the
                // enum. Checked against LICENSE and Cargo.toml rather than
                // assumed -- a licence stated wrongly in an About dialog is
                // worse than one not stated at all, because it is believed.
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
    // Whatever the user configured, defaulting to F11 but not insisting on it —
    // see `ShellConfig::fullscreen_accel` for why a hardcoded F11 is unreachable
    // on some laptops. An empty string leaves the action registered and
    // unbound, which is the right state for somebody who would rather bind
    // GNOME's own `toggle-fullscreen` and have it work for every window.
    let Some(app) = window.application() else { return };
    use gtk::prelude::GtkApplicationExt;
    // Ctrl+comma is the platform's Preferences shortcut, and the menu item
    // displays it once it is bound here. The same spelling as the menu
    // entry, empty target and all, because an accelerator is matched
    // against the whole detailed name.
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
    // Save the fullscreen state the moment it changes, against whichever
    // profile is selected *at that moment* -- read fresh from `config` in
    // every handler below rather than captured once, so that switching the
    // profile and then pressing F11 saves against the new choice and not the
    // one this window opened with. `window_state.rs`'s own header
    // is the reasoning for why this happens unconditionally and why that is
    // safe for this window specifically -- it does not carry over to the
    // engine's own window without re-deriving it.
    {
        let config = config.clone();
        window.connect_fullscreened_notify(move |w| persist_fullscreen(&config, w));
    }
    {
        let config = config.clone();
        window.connect_maximized_notify(move |w| persist_maximised(&config, w));
    }

    // Size, debounced. GTK fires `notify::default-width`/`notify::default-height`
    // on every step of an interactive drag, and writing a file on every one of
    // those would mean tens of writes a second to a profile directory holding a
    // live session cookie next to it. `pending_size_save` is cancelled and
    // restarted on each notification, the same shape `starting_dialog`'s own
    // `pulse` timeout uses for "stop the old one before starting a new one",
    // so only the settled size after resizing stops is ever written.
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
    // Flushed on close rather than left to the debounce: quitting right after
    // a drag must not lose the last few pixels to a timer that never got to
    // fire. `Propagation::Proceed` because this only writes a file -- it must
    // never be what stands between the user and the window actually closing.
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
            // Hidden while a game runs, not destroyed (ADR-031): the next link
            // or second start presents this same window, and a destroyed one
            // comes back outside the application, which then quits under it
            // when the game ends.
            if lifecycle.active_clients.get() > 0 {
                lifecycle.closed.set(true);
                w.set_visible(false);
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
    }
}

/// The address the About dialog's issue row carries, which `connect_activate_link`
/// intercepts and turns into the report screen. Not a scheme anything else
/// handles, so a row the interception somehow missed fails visibly in the
/// portal rather than opening a page that is not the one described.
const ABOUT_REPORT_LINK: &str = "cordial-internal:report";

/// How long to wait after the last `notify::default-width`/`default-height`
/// before writing the settled size to disk. Long enough that an interactive
/// drag -- which fires this on every frame the compositor delivers -- settles
/// well before it, short enough that quitting a couple of seconds after
/// letting go of the resize still saves it without needing the close-request
/// flush at all.
const SIZE_SAVE_DEBOUNCE: Duration = Duration::from_millis(400);

/// The window size used when a profile has nothing saved.
///
/// The size the page was designed at. **The height is also what Settings
/// needs**: it is an `AdwDialog`, presented inside its parent and never larger
/// than it, and it asks for 640x720 plus the sheet's margins and shadow.
///
/// `host_window::fit_within` clamps it to the smallest monitor, and after the
/// first run the size is remembered per profile.
const DEFAULT_WIDTH: i32 = 1024;
const DEFAULT_HEIGHT: i32 = 800;

/// What a narrower launcher grows to when Settings opens: the 640 it asks for,
/// and room around it. Not the default width, which is for the page.
const SETTINGS_WIDTH: i32 = 760;

/// What size to open the window at, given what was saved for the profile it
/// is about to run. Pure and separate from the GTK call that uses it, the same
/// shape `host_window.rs`'s `fit_within` takes for the same reason: the
/// fallback is worth pinning with a test that does not need a display.
fn initial_size(state: &window_state::WindowState) -> (i32, i32) {
    (state.width.unwrap_or(DEFAULT_WIDTH), state.height.unwrap_or(DEFAULT_HEIGHT))
}

/// Save whether `window` is fullscreen right now, against whichever profile
/// `config` currently names.
///
/// Read-modify-write against the file rather than an in-memory cache, so that
/// switching the profile and then resizing, or the reverse, never writes
/// one profile's geometry into another's record. The cost is a read on every
/// toggle; `window.json` is a few dozen bytes and this fires on a keypress, not
/// in a loop.
fn persist_fullscreen(config: &Rc<RefCell<ShellConfig>>, window: &adw::Window) {
    let name = config.borrow().profile.clone();
    let Ok(dir) = profile::dir(&name) else { return };
    let mut state = window_state::load(&dir, window_state::Which::Launcher);
    state.fullscreen = window.is_fullscreen();
    if let Err(e) = window_state::save(&dir, window_state::Which::Launcher, &state) {
        tracing::warn!(target: "window", "could not save fullscreen state for {name:?}: {e}");
    }
}

/// Save the window's current default size, against whichever profile `config`
/// currently names -- unless it is fullscreen right now, in which case there
/// is no windowed size to record: GTK reports the fullscreen extent through
/// the same `default-width`/`default-height` properties while a fullscreen
/// transition is in flight, and writing that over the size someone actually
/// asked to remember would be recording the wrong number under the right
/// name, which is worse than not recording at all.
/// Maximised, saved the same way and for the same reason `persist_fullscreen`
/// is: GNOME's own list of what a window should remember is width, height,
/// maximised and fullscreen, and this was the one of the four that was missing.
fn persist_maximised(config: &Rc<RefCell<ShellConfig>>, window: &adw::Window) {
    let name = config.borrow().profile.clone();
    let Ok(dir) = profile::dir(&name) else { return };
    let mut state = window_state::load(&dir, window_state::Which::Launcher);
    state.maximised = window.is_maximized();
    if let Err(e) = window_state::save(&dir, window_state::Which::Launcher, &state) {
        tracing::warn!(target: "window", "could not save maximised state for {name:?}: {e}");
    }
}

fn persist_window_size(config: &Rc<RefCell<ShellConfig>>, window: &adw::Window) {
    // **Maximised as well as fullscreen, and this is the detail people get
    // wrong.** The size worth remembering is the one the window returns to when
    // it is *not* maximised; writing the maximised extent here would restore a
    // floating window the size of the screen, which is how an application ends
    // up opening at 3440x1440 with a title bar in the corner. GTK keeps
    // `default-width`/`default-height` at the unmaximised size once the
    // transition has settled, but reports the covering extent through them
    // while one is in flight, and the debounce cannot tell the difference.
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

/// `CORDIAL_SHELL_PRESENT=settings,settings=updates,update,report,about,launch,launch-vr,bar=<text>,join=<text>,maximise,fullscreen`
/// opens those windows at startup and puts the launcher into those states.
///
/// A test seam, for photographing windows without synthesising input at the
/// compositor, which AGENTS.md forbids. It goes through the same actions and
/// button handlers a click does.
///
/// `settings=<page>` takes the `name` of an `AdwPreferencesPage`: `roblox`,
/// `updates`, `version`, `vr`, `general`, `plugins`, `fastflags`. An unknown one
/// is left to libadwaita's warning, since falling back to the first page would
/// caption a screenshot as something it is not.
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
            // `settings` and `settings=updates` are the same action with and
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
                // Same seam, for the same reason, one property further: a
                // window-state round trip cannot be checked without putting the
                // window into a state, and maximising is not something an agent
                // may synthesise a click for.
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

/// The whole of what pressing Play does.
///
/// Split out so the instructions window's "check again" button can call exactly
/// the same thing rather than a second, similar-looking path — the failure that
/// arrangement produces is a retry button that succeeds where the row does not,
/// or the reverse, and neither is discoverable from the outside.
fn activate_roblox(
    window: &gtk::Window,
    toasts: &adw::ToastOverlay,
    config: &Rc<RefCell<ShellConfig>>,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    mode: Mode,
) {
    // Every way of starting a game comes through here. One that arrives while
    // the old client is still closing would be refused by its lock, and the
    // "already in use" dialog then outlived that client and covered the new
    // game. A link that came with it stays queued, and the launch that follows
    // takes it.
    if let Some(toast) = lifecycle.closing_toast() {
        window.present();
        toasts.add_toast(toast);
        return;
    }
    // Root gets one warning before it costs an hour. See `root_warning`: no
    // session bus means no PipeWire, and the engine calls `abort()` at
    // experience start rather than playing silence -- which presents as a
    // crash, not as an audio problem. Not a refusal: on FreeBSD's linuxulator
    // there is no other user, so refusing would refuse the platform.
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

    // Multi-instancing gets one warning, then is remembered — see
    // `multi_instance_warning`'s module comment for why this one is
    // remembered and root's above is not. Detection is deliberately blind to
    // *this* profile already running: that is same-profile contention, which
    // `profile::acquire` below refuses on its own with a message naming the
    // holder, and this warning is only about a launch that would put two
    // different profiles up at once.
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

/// How a game started from the command line says it could not start: a line on
/// stderr and an exit status, where the interactive launcher raises a dialog on a
/// window the caller never saw.
///
/// The caller is a program (ADR-058) and has no way to read a dialog, so a
/// dialog here would be a game that neither starts nor fails.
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
                    "there is no Roblox build to run; start Cordial once without --play to \
                     download one, or set CORDIAL_APK",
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
    /// The profile is held by another instance. Separated from `Failed` because
    /// it is not a fault and the answer is not "close this dialog": people
    /// reach it by double-clicking launch, and what they need is a way to run
    /// against a different profile.
    ///
    /// Carries the holder so the dialog can name it. Said "another window" once
    /// and that was the misleading part — the holder frequently has no window,
    /// which is exactly what makes this hard to recover from unaided.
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

    // "Play in VR" takes the Quest build the user imported, and nothing
    // about the phone build -- its location, its pin, the instructions for
    // getting one -- applies to it. Re-checked here rather than trusted from
    // the button, because the button's state was gathered when it was drawn.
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

    // Cordial (rosemary) (ADR-066): a kept macOS Player build, started through
    // its own runtime. Never a download from the button; with nothing kept the
    // answer points at the Version page, where the download has progress and a
    // cancel.
    if crate::launch::effective_runtime(config.borrow().game_runtime.as_deref()) == Some("rosemary") {
        // No Rosemary to run it is the same answer as no build: the first-run
        // screen's download fetches both (ADR-068). Not when the user pinned
        // CORDIAL_ROSEMARY to a missing file: nothing would fetch, so the
        // runtime's own message is the better answer than a download loop.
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

    // The profile's choice against the store: Latest unless it is pinned, and a
    // pin that cannot be honoured refuses the launch rather than quietly
    // handing back the build it was pinned away from. `CORDIAL_APK`, the
    // developer override, is answered first inside `resolve`.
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

/// Where a press of Play is in the freeze recovery (#92), and what a restart
/// has to carry over from the launch it replaces.
///
/// A relaunch is an ordinary launch of the same profile, but the link and the
/// account routing it started with were consumed by the first spawn, so the
/// restart is handed them rather than reading a `PendingJoin` that is empty by
/// then.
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
    if let Some(entry) = cordial_update::store::entry_at(lib_dir) {
        if let Some(version) = entry.file_name().and_then(|n| n.to_str()) {
            if let Ok(dir) = profile::dir(profile_name) {
                if let Err(e) = profile::record_last_roblox_version(&dir, version) {
                    tracing::warn!(target: "launch", "could not record the build {profile_name:?} last ran: {e}");
                }
            }
        }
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
    // ADR-012's claim, taken before the process exists so that a refusal
    // costs nothing. A second window on one profile is two processes writing
    // one cookie store; the message names the profile because "already open"
    // on its own does not tell anyone which one to close.
    // One lock for both builds: the Quest build's storage lives inside the
    // same profile directory, so a VR launch and an ordinary one on one
    // profile contend for the same `.lock` (ADR-053).
    let claim = match profile::acquire(profile_name) {
        Ok(claim) => claim,
        Err(profile::Error::Busy(name, holder)) => return Outcome::ProfileBusy(name, holder),
        Err(e) => return Outcome::Failed(e.to_string()),
    };

    // Account routing authenticated exact identity and cookie bytes before the
    // old client released this lock. Bind that evidence to the lock now: if the
    // saved values changed in between, the name no longer identifies the
    // session that was authenticated. Returning drops the claim before manual
    // recovery.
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

    // `SIGCHLD` through `child_watch_add_local`, not a polling timer.
    //
    // **GLib must be the only reaper.** The watch calls `waitpid`; a second
    // `try_wait` would make one of them lose with `ECHILD`, losing the status
    // the crash page reports or leaving a zombie. So `Instance` offers no wait
    // (`launch::Instance::pid`), and dropping a `Child` does not reap.
    //
    // The one-shot below only closes the dialog. The child watch closes it and
    // *then* decides about the crash page in the same callback, so the order is
    // program order and the `Cell` only makes the close idempotent.

    // A restart's status line is the only thing the user is told, so it
    // stays up long enough to be read rather than for the early-exit check.
    let linger = if notice.is_some() { RECOVERY_NOTICE } else { EARLY_EXIT_CHECK };
    let starting = StartingDialog::new(starting);
    starting.close_after(linger);

    // **Hold the application while a client runs, or closing the launcher loses
    // the game's output.** The child's stdout and stderr are pipes read by this
    // process: without it the game plays on (ADR-075), but the session file and
    // the crash page have nothing from then on (ADR-031). The child watch below
    // drops the guard when the client exits.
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
        // A closed launcher window must not pop a crash page on top of the
        // desktop the user went back to. Under ADR-012 closing it while a
        // client runs is the ordinary case. Hidden is not the test: a
        // browser-started launcher is hidden but has not been closed, see
        // `LaunchLifecycle::dismissed`. The hold above keeps the process
        // here, deliberately, holding the client's pipes open. The poll
        // this replaces returned `Break` here; a child watch has no
        // equivalent, and it does not need one -- the source removes itself
        // once the child has exited, and until then the only thing this check
        // costs is the branch.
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
        // A client the shell stopped because it froze at startup (#92) is not a
        // crash and not a clean exit, and showing either would hide what
        // happened. It is reaped by now, so the profile's lock went with it and
        // the relaunch below is an ordinary launch that can take it.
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
            tracing::error!(
                target: "launch",
                "the client froze at startup {} times; giving up",
                restarts + 1
            );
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
    // The child watch and the two pipe readers are independent sources, so
    // the reaped status can arrive before the reader thread has recorded
    // Xlib's last line. `is_crash` needs that line to tell a display
    // shutdown from a real exit 1; a short grace here costs one 50 ms
    // stall on the main loop per client exit. If it is still too short
    // the result is main's behaviour, a crash page, not a missed crash.
    std::thread::sleep(Duration::from_millis(50));
    let output = instance.recent_output();
    // Narrated either way, and deliberately without the client's output in
    // it: this line is how somebody reading a terminal learns which of the
    // two paths was taken, and the output belongs on the page and nowhere
    // else. `println!` here would be a second sink for text `launch.rs`
    // took care to keep in memory.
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
            crash::present(
                window,
                &status,
                &instance.command_line,
                &output,
                crash::pinned_hint(pinned, started_at.elapsed()),
            );
        }
        ExitPresentation::Close => {
            tracing::info!(target: "launch", "the {client} exited cleanly ({status}){clean_note}");
            // A browser launch never mapped its picker, but the registered
            // window still counts as an application window after this
            // callback releases its hold. Close only the final clean
            // client's hidden, idle launcher: another client still needs
            // its pipe lifetime, while a queued lookup still needs
            // somewhere to dispatch. `close()` is only a request and does
            // not remove a never-mapped GTK window, measured by the
            // lifecycle regression below, so quitting its application is
            // the necessary second half. The callback still owns `hold`
            // until both calls return, preserving ADR-031's pipe lifetime.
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
    tracing::warn!(target: "launch", "the client {status}");
    eprintln!("cordial: the game {status}\n{output}");
    crate::cli::set_status(status.code().map_or(1, |c| c.clamp(1, 255) as u8));
    window.close();
    if let Some(app) = window.application() {
        app.quit();
    }
}

/// From the profile's claim to a running macOS client (ADR-066).
///
/// The tail of [`start_attempt`] without the Android parts: no freeze watch
/// (it reads the Android engine's log), no build record, no restart. The
/// shell's hold and child watch are the same, because the launcher must still
/// outlive its window while it holds the client's pipes.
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
    // Read, not taken, for the same reason as the Android path: a refusal above
    // must not cost the user their link. The account the link was routed by is
    // not carried over: `spawn_rosemary` hands the client the profile's own
    // saved sign-in.
    let url = join.peek();
    let instance = match launch::spawn_rosemary(app, claim, url.as_deref()) {
        Ok(instance) => instance,
        Err(message) => return Outcome::Failed(message),
    };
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
    // Closed when the client has made its render view, which is the first real
    // sign the game is up, instead of waiting out the timer. The client's own
    // log line is the only such signal Rosemary gives (INFERRED to stay stable
    // across Roblox builds), so the timer stays as the fallback.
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

/// Read the new client's engine log until it is clearly healthy, clearly
/// frozen, or clearly never going to say (#92), and stop a frozen one.
///
/// A launcher whose window has gone is not watched: with nothing to show the
/// user and nothing to relaunch from, killing their client would only lose it.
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

/// The refusal a held profile earns, written so somebody can act on it.
///
/// Not phrased as an error: ADR-012's lock refusing a second instance is the
/// design working. Do not tell the user to close the other window, because the
/// holder may have none (a client can outlive its window and be reparented). The
/// dialog names the process and offers to stop it, or to choose another profile.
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

    // `AlertDialog`, not `MessageDialog`: it draws inside the parent window
    // rather than opening a toplevel of its own. That is what libadwaita
    // replaced `MessageDialog` with, and `root_warning` already uses it. It
    // also removes the focus problem at the source rather than working around
    // it -- a separate toplevel handed focus to whatever was behind Cordial on
    // dismissal, so closing this meant alt-tabbing back to the window you were
    // already in. A dialog that never was a window cannot do that.
    let dialog = adw::AlertDialog::builder().heading(format!("Profile {name} is already in use")).body(body).build();
    // **"Cancel", not "Close".** This dialog can carry a "Close It and Launch"
    // response beside it, and two buttons both beginning with "Close" left the
    // dismissing one ambiguous about what it closed -- the dialog, or the other
    // client. Reported as the dialog having three buttons, two of which appear
    // to do the same thing. They never did: this one only dismisses.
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

/// What the refusal says, given who is holding the profile.
///
/// Pulled out of the dialog and made pure so the wording can be pinned by
/// tests: a widget that has to be built and clicked to inspect is a widget
/// whose text drifts, and this one was wrong for months without anyone noticing.
fn busy_body(holder: Option<&profile::Holder>) -> String {
    // Short on purpose. This dialog is in the way of pressing play, and the
    // buttons under it already say what can be done -- "Close It and Launch"
    // is the whole answer for the common case. The long version explained the
    // storage model, why one client at a time, and where a stray client comes
    // from; all true, none of it changing which button to press. Someone who
    // wants that can find it on ADR-012.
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

/// Stop the client holding a profile, then launch once it is actually gone.
///
/// Waits on [`profile::Holder::has_exited`], not a fixed sleep, since a client
/// flushing storage takes as long as it takes. It escalates rather than giving
/// up: a real shutdown can outlast ten seconds. See [`escalation_for`] for the
/// thresholds and [`profile::Holder::force_stop`] for the last step.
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

    // Sampled now, before any waiting, so the warning at `STOP_WARN` has a
    // baseline to compare against rather than only the instant of the
    // warning itself — see `stuck_diagnosis` for why one sample alone cannot
    // tell a slow shutdown from a stopped one.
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

        // Each tier's action fires once, on the tick where the stage first
        // advances into it — `stage` is what makes that idempotent against a
        // timer that keeps calling this closure every `STOP_POLL` for as long
        // as the tier lasts.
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
                    // `SIGKILL` cannot be caught, deferred or blocked, so a
                    // process that is still here despite it is not merely
                    // slow — it is stuck in the kernel (uninterruptible I/O,
                    // state `D`) in a way nothing in user space can end. That
                    // is rare enough, and different enough from every other
                    // branch here, that it is worth its own honest sentence
                    // rather than folding it into the wording above.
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

/// What to do about a client that has been asked to stop and has not yet,
/// given how long ago that was asked.
///
/// Pure and separate from the timer that drives it, the same shape
/// `busy_body` and `initial_size` take for the same reason: a threshold that
/// can only be checked by starting a real client and waiting is a threshold
/// nobody re-verifies, and this one has already been wrong once — the value
/// this replaces, `STOP_GIVE_UP: Duration::from_secs(10)`, was reached by a
/// real shutdown on this developer's own machine, which is the bug report
/// this function exists to fix.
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

/// Past which point, since `SIGTERM` was sent, a client that has not stopped
/// is worth mentioning to the user rather than waiting on in silence.
///
/// The exact value of the constant this replaced: `STOP_GIVE_UP` used to be
/// ten seconds and be the *whole* budget, and this bug report is a real
/// shutdown that outlasted it. Kept as the point past which staying silent
/// stops being honest, rather than discarded — ten seconds genuinely is past
/// what a quick shutdown here takes, so it is still the right moment to say
/// something. It is simply no longer the moment to give up.
const STOP_WARN: Duration = Duration::from_secs(10);

/// Past which point a client that has not stopped is treated as unresponsive
/// rather than slow, and is sent `SIGKILL`.
///
/// Three times [`STOP_WARN`], and grounded in the one number this project
/// actually knows about a graceful shutdown's slowest scheduled step:
/// `secrets::CALL_TIMEOUT` gives a keyring write up to five seconds before it
/// gives up, because that call runs on the looper thread during a save. Even
/// a shutdown that hits a wedged keyring, waits out that timeout, and then
/// has to flush Roblox's own storage on top of it is not this slow twice
/// over. Past this point the client is not doing that; it is not doing
/// anything.
const STOP_KILL: Duration = Duration::from_secs(30);

/// Past which point, since `SIGKILL` was sent, a client that is somehow still
/// here is given up on rather than waited on further.
///
/// A runnable or ordinarily-sleeping process cannot survive `SIGKILL` for
/// more than a scheduling tick, so five seconds of grace after
/// [`STOP_KILL`] is not a race against the kernel — it exists only for the one
/// state that *can* survive a kill signal, uninterruptible I/O (`D` in
/// `ps`), which is rare and which nothing in user space can shorten. Waiting
/// longer would not change the answer; it would only make the dialog that
/// finally appears feel more like a hang than the honest report it is meant
/// to be.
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

/// What to say about a client still running past [`STOP_WARN`], from two samples
/// of [`profile::Holder::cpu_ticks`] and the kernel function its main thread is
/// blocked in, when readable.
///
/// It cannot name a source line, but CPU use separates "still doing something,
/// wait" from "probably stuck", which a backtrace alone does not.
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

/// Say something went wrong, in a dialog the user has to acknowledge.
///
/// A toast would be wrong for these: every one of them needs an action from the
/// user, and a message that fades after four seconds is barely better than no
/// message. The toast is for the good case.
pub fn alert(parent: &gtk::Window, heading: &str, body: &str) {
    // In-window, for the reason `profile_busy` gives: a toplevel dialog gives
    // focus away when it closes.
    let dialog = adw::AlertDialog::builder().heading(heading).body(body).build();
    dialog.add_response("ok", "Close");
    dialog.present(Some(parent));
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
    fn a_profile_with_nothing_saved_opens_at_the_built_in_default() {
        let state = window_state::WindowState::default();
        assert_eq!(initial_size(&state), (DEFAULT_WIDTH, DEFAULT_HEIGHT));
    }

    /// The launcher's built-in size exists to hold Settings, so it has to keep
    /// covering what Settings asks for. Without this, shrinking the launcher
    /// back for the way it looks -- which is how it got to 540x340 once
    /// already -- silently crushes every page of the dialog instead, and
    /// nothing fails until somebody opens it.
    #[test]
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
        // Should not happen from this file's own writer, which always sets
        // both together, but a hand-edited file could carry just one -- and
        // the fallback per field is simpler and no worse than refusing the
        // whole saved size over half of it.
        let state = window_state::WindowState { fullscreen: false, maximised: false, width: Some(1024), height: None };
        assert_eq!(initial_size(&state), (1024, DEFAULT_HEIGHT));
    }

    #[test]
    fn the_no_window_case_is_explained_rather_than_left_a_mystery() {
        // What must survive is the identification: which process, and how long
        // it has been up, because that is what tells somebody whether it is the
        // window in front of them or a leftover. The paragraph explaining that
        // a missing window is expected has gone -- the "Close It and Launch"
        // button makes the point without needing a window to be found at all.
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
        // The naming is the load-bearing part and it stays. The sentence about
        // not closing what Cordial did not start went with the rest of the
        // prose: the dialog simply does not offer a "Close It" button in this
        // case, which says the same thing in the place people actually look.
        assert!(body.contains("not a Cordial client"), "{body}");
        assert!(body.contains("/usr/bin/grep"), "{body}");
    }

    #[test]
    fn the_waiting_link_is_shown_escaped_and_short() {
        // Both hazards in one line of text. The `&` is not hypothetical —
        // Roblox's own links join their fields with one — and an `AdwBanner`
        // fed raw markup drops the label entirely, so the queued join would
        // become a blank grey bar: the exact "it ignored my click" this banner
        // exists to prevent, wearing the banner as a disguise.
        // The banner no longer shows the payload at all -- see
        // `deep_link::summarise`, which used to truncate to 64 characters and
        // put 24 characters of a one-time auth ticket on screen. So the first
        // thing to assert is absence.
        let line = banner_line("roblox-player://placeId=1818&launchData=<x>");
        assert!(!line.contains("placeId"), "{line}");
        assert!(!line.contains("launchData"), "{line}");
        assert!(line.contains("roblox-player:"), "{line}");
        assert!(line.contains("press Play"), "{line}");

        // The escaping stays even though nothing reaching it should now need
        // escaping. It is one call, and the failure it prevents is total: an
        // `AdwBanner` fed raw markup drops the label entirely, so the queued
        // join becomes a blank grey bar -- the exact "it ignored my click" this
        // banner exists to prevent, wearing the banner as a disguise. Belt and
        // braces on a label built from attacker-influenced input is the correct
        // amount of paranoia.
        assert!(!banner_line("roblox-player://<b>x</b>").contains("<b>"));

        // And it cannot stretch the window, whatever length Roblox's payload
        // happens to be this year.
        let long = banner_line(&format!("roblox-player://{}", "a".repeat(4000)));
        assert!(long.chars().count() < 120, "{}", long.chars().count());
    }

    #[test]
    fn an_unidentifiable_holder_says_so_instead_of_inventing_one() {
        // `holder_of` returns None for "could not tell", never for "nobody
        // holds it" -- the flock already proved somebody does. The body has to
        // preserve that distinction or it becomes a message claiming the
        // profile is both taken and free.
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
        // `/proc/<pid>/stat` can vanish out from under a read on a process
        // that exits mid-poll, or be unreadable across a mount namespace, and
        // this must not be read as either "using CPU" or "not using CPU" --
        // both are claims about a number the caller does not actually have.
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
