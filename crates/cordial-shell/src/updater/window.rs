//! The update window: what is new, the download and its progress.

use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::{glib, gtk};
use std::cell::RefCell;
use std::rc::Rc;

use cordial_update::settings::Automatic;

use super::wording::{check_outcome, release_lines_full, status_lines, version_line, INSTALLED_DESCRIPTION, STORES};
use super::{check, dress, installed_version, nothing_installed, Checked, OPEN};
use crate::install;
use crate::runtime_versions::DownloadJob;
use crate::shell_config::ShellConfig;
use crate::worker::on_worker_reporting;

/// What the banner says, if anything; split out as `dressing` is. A waiting
/// update outranks the standing setting.
pub(super) fn banner_text(last: &Option<Checked>, automatic: Automatic) -> Option<(String, bool)> {
    if let Some(checked) = last {
        if checked.update_available() {
            return Some(("A newer Roblox build is available.".to_string(), false));
        }
        if let Some(line) = checked.held_back() {
            return Some((line, true));
        }
        // Roblox published something this architecture has no build of. Said,
        // or release notes for a version the user cannot have look like Cordial
        // is broken. Not without a build, when "the newest one there is" is not
        // here.
        if !checked.missing
            && checked.newer_announced_than_obtainable()
            && let Some(latest) = checked.latest_major()
        {
            return Some((
                format!(
                    "Roblox has published {latest}, but there is no build of it for this \
                         computer's architecture yet. You are on the newest one there is."
                ),
                false,
            ));
        }
    }
    if automatic == Automatic::Manual {
        return Some((
            "Automatic update checks are off. Cordial will not look for new Roblox builds \
             on its own."
                .to_string(),
            true,
        ));
    }
    None
}

fn dress_banner(banner: &adw::Banner, last: &Option<Checked>, automatic: Automatic) {
    match banner_text(last, automatic) {
        Some((text, actionable)) => {
            banner.set_title(&text);
            // A button only where there is somewhere to send them: a waiting
            // update has Download below. A build held back can be chosen there.
            banner.set_button_label(if actionable { Some("Settings") } else { None });
            banner.set_revealed(true);
        }
        None => banner.set_revealed(false),
    }
}

/// Raise the update window if it is already open. Returns whether it did.
fn raise_if_open() -> bool {
    OPEN.with(|open| {
        let Some(existing) = open.borrow().as_ref().and_then(glib::WeakRef::upgrade) else {
            return false;
        };
        existing.present();
        true
    })
}

/// The window behind the button: which build is here, what Roblox has published,
/// and one control. One window for all three states, and no settings on it:
/// those and the APK picker are on the Version page in Settings.
pub fn present(
    parent: &gtk::Window,
    config: Rc<RefCell<ShellConfig>>,
    last: Rc<RefCell<Option<Checked>>>,
    button: gtk::Button,
    installing: Rc<std::cell::Cell<bool>>,
) {
    present_with(parent, config, last, button, installing, crate::instructions::download_job)
}

/// `job` makes what a press of Download runs. An argument so that a test can
/// hold a download open without a network.
pub(super) fn present_with(
    parent: &gtk::Window,
    config: Rc<RefCell<ShellConfig>>,
    last: Rc<RefCell<Option<Checked>>>,
    button: gtk::Button,
    installing: Rc<std::cell::Cell<bool>>,
    job: fn() -> DownloadJob,
) {
    if raise_if_open() {
        return;
    }
    let automatic = config.borrow().automatic_updates;
    let changelog = Changelog::new();
    let (footer, status_line, meter, action) = update_footer();
    let window = update_window(parent);
    let banner = updates_banner();
    let ui = Rc::new(UpdateWindow {
        window: window.downgrade(),
        banner: banner.clone(),
        changelog,
        status_line,
        meter,
        action: action.clone(),
        badge: button,
        last,
        installing,
        running: Rc::default(),
        automatic,
        config,
        job,
    });
    // Setup and the Version page install without this window, so what the last
    // check saw on this disk may be out of date.
    if let Some(checked) = ui.last.borrow_mut().as_mut() {
        checked.reread_installed();
    }
    ui.paint(&ui.last.borrow());
    ui.connect(&window);
    // Manual checks only when asked, and opening the window is asking: an
    // earlier answer is not a new one. The other modes checked at startup.
    if ui.last.borrow().is_none() || automatic == Automatic::Manual {
        ui.check();
    }

    let header = adw::HeaderBar::new();
    header.pack_end(&ui.changelog.open);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.add_top_bar(&banner);
    toolbar.set_content(Some(&ui.changelog.scroller));
    // A bottom bar rather than the last child of the scrolled pane: the button
    // has to stay put while a long changelog moves under it, or the control
    // this window exists to offer scrolls off the bottom of it.
    toolbar.add_bottom_bar(&footer);
    window.set_content(Some(&toolbar));
    // The button, not the changelog — see `notes_body.set_can_focus(false)`.
    GtkWindowExt::set_focus(&window, Some(&action));
    crate::window::close_on_escape(&window);
    OPEN.with(|open| *open.borrow_mut() = Some(window.downgrade()));
    window.present();
}

/// The update window's widgets and state, which its check and its download
/// both act on.
struct UpdateWindow {
    window: glib::WeakRef<adw::Window>,
    banner: adw::Banner,
    changelog: Changelog,
    status_line: gtk::Label,
    meter: Rc<crate::download_progress::Meter>,
    action: gtk::Button,
    /// The header-bar button and the knowledge behind it, so a finished
    /// download can put both right.
    badge: gtk::Button,
    last: Rc<RefCell<Option<Checked>>>,
    installing: Rc<std::cell::Cell<bool>>,
    /// What a press stops while this window's download runs. The one handler
    /// reads it: a second handler for Cancel ran after this one, so each
    /// cancel also reported a background install that did not exist.
    running: Rc<RefCell<Option<std::sync::Arc<cordial_update::provider::Cancel>>>>,
    automatic: Automatic,
    /// Read at each check: this window can outlast a visit to Settings.
    config: Rc<RefCell<ShellConfig>>,
    job: fn() -> DownloadJob,
}

impl UpdateWindow {
    /// Everything the answer touches, in one place, so a check started from
    /// this dialog and one started at launch put the window into the same state.
    fn paint(&self, checked: &Option<Checked>) {
        // Which build is here, not a verdict: Roblox serves no version for the
        // Android build, so "Up to date" would be a guess.
        dress_banner(&self.banner, checked, self.automatic);
        let (_, subtitle) = status_lines(checked, self.automatic);
        let installed = match checked {
            Some(checked) => version_line(checked.installed.clone(), checked.missing),
            // Before the first check has landed: the same gate `check`'s
            // worker applies, so this provisional line and the one that
            // replaces it once the check answers cannot disagree.
            None => version_line(installed_version(), nothing_installed()),
        };
        self.status_line.set_label(&installed);
        self.action.set_tooltip_text(Some(&format!("{subtitle}\n\n{INSTALLED_DESCRIPTION}")));
        let available = checked.as_ref().is_some_and(Checked::offers_download);
        self.action.set_label(action_label(checked));
        self.action.set_sensitive(true);
        // Removed too, as a check can turn this window back to nothing newer.
        if available {
            self.action.add_css_class("suggested-action");
        } else {
            self.action.remove_css_class("suggested-action");
        }

        self.changelog.show(checked);
        dress(&self.badge, checked, self.automatic);
    }

    /// Check once, now. Serves both the Check Now button and the window opening
    /// with nothing known, so the two cannot differ.
    fn check(self: &Rc<Self>) {
        // The progress goes on the control that started it, rather than on
        // a line above it that then has to be put back. One thing changes,
        // and it is the thing you just pressed.
        self.action.set_sensitive(false);
        self.action.set_label(CHECKING);
        // A finished download leaves the bar full and reading "Installed
        // Roblox <version>", which is the right receipt for that download
        // and the wrong thing to leave sitting under the next check.
        self.meter.widget().set_visible(false);
        let ui = self.clone();
        let avoid_broken = self.config.borrow().avoid_broken_builds;
        check(avoid_broken, move |checked| {
            *ui.last.borrow_mut() = Some(checked);
            ui.paint(&ui.last.borrow());
            // After `paint`, which owns this label and would overwrite it.
            ui.show_check_outcome();
        });
    }

    fn show_check_outcome(&self) {
        let Some(checked) = self.last.borrow().as_ref().cloned() else { return };
        let (outcome, is_error) = check_outcome(&checked);
        let mut text = version_line(checked.installed.clone(), checked.missing);
        if !outcome.is_empty() {
            text.push('\n');
            text.push_str(&outcome);
        }
        // A degraded check is not a failed one: the version number arrived,
        // only the changelog carries a caveat, which `entries_why` holds.
        if let Some(why) = &checked.entries_why {
            text.push('\n');
            text.push_str(why);
        }
        self.status_line.set_label(&text);
        self.status_line.set_visible(true);
        if is_error {
            self.status_line.add_css_class("error");
        } else {
            self.status_line.remove_css_class("error");
        }
    }

    fn connect(self: &Rc<Self>, window: &adw::Window) {
        // Closing the window does not stop a download: it is hidden, keeping
        // bar and Cancel for reopening, and dies with the launcher so it cannot
        // keep the application alive.
        window.set_destroy_with_parent(true);
        window.connect_close_request({
            let running = self.running.clone();
            move |window| {
                if running.borrow().is_none() {
                    return glib::Propagation::Proceed;
                }
                window.set_visible(false);
                glib::Propagation::Stop
            }
        });
        let ui = self.clone();
        self.action.connect_clicked(move |_| ui.press());
    }

    fn press(self: &Rc<Self>) {
        // What the one button does follows from state: Check asks the DevForum,
        // Download fetches the build, here rather than in another dialog.
        if let Some(cancel) = self.running.borrow().as_ref() {
            cancel.stop();
            self.action.set_sensitive(false);
            self.action.set_label("Stopping...");
            return;
        }
        if !self.last.borrow().as_ref().is_some_and(Checked::offers_download) {
            self.check();
            return;
        }

        // Refused before a byte moves: a download would not be used.
        if let Some(why) = install::updates_blocked() {
            self.status_line.set_visible(true);
            self.status_line.set_label(why);
            self.status_line.add_css_class("error");
            return;
        }

        // Background mode may already be in `update_store`, whose flock stops
        // only a second process, so refuse here.
        if self.installing.get() {
            self.status_line.set_visible(true);
            self.status_line.set_label(
                "Cordial is already installing a build in the background. Wait for it to \
                     finish, then try again.",
            );
            self.status_line.add_css_class("error");
            return;
        }
        self.installing.set(true);
        self.download();
    }

    fn download(self: &Rc<Self>) {
        // The button stays and becomes Cancel, the only way out of a 229 MB
        // fetch on a slow line; the bar takes the status line's place
        // (`crate::download_progress`).
        let cancel = std::sync::Arc::new(cordial_update::provider::Cancel::new());
        self.status_line.set_visible(false);
        self.meter.start();
        // And the header button, which outlives this window: close it
        // mid-download and the bar in the header bar is what is left.
        crate::download_progress::show_on_button(&self.badge, None);
        self.action.set_label("Cancel");
        self.action.remove_css_class("suggested-action");
        *self.running.borrow_mut() = Some(cancel.clone());
        let job = (self.job)();
        let ui = self.clone();
        on_worker_reporting(
            move |report: &dyn Fn(cordial_update::provider::Progress)| job(report, &cancel),
            {
                let header = self.badge.clone();
                let meter = self.meter.clone();
                move |step| {
                    crate::download_progress::show_on_button(&header, Some(&step));
                    meter.step(&step);
                }
            },
            move |outcome| ui.download_finished(outcome),
        );
    }

    fn download_finished(&self, outcome: Result<String, String>) {
        // Whatever happened, this attempt is over and the next
        // press -- from this window or a future background check
        // -- must not find the flag still set.
        self.installing.set(false);
        // Whatever happened, the button stops being Cancel.
        self.running.borrow_mut().take();
        self.action.set_sensitive(true);
        match outcome {
            Ok(version) => {
                self.meter.finish(&version);
                // The badge is cleared here: nothing else re-runs the
                // comparison.
                if let Some(checked) = self.last.borrow_mut().as_mut() {
                    checked.reread_installed();
                }
                dress(&self.badge, &self.last.borrow(), self.automatic);
                // And this window: `paint` is what puts the installed-build
                // line on screen.
                self.paint(&self.last.borrow());
                // Closed while it ran, and there is nothing left
                // to say. A failure stays, to be read on reopening.
                if let Some(window) = self.window.upgrade().filter(|w| !w.is_visible()) {
                    window.destroy();
                }
            }
            Err(why) if why == cordial_update::Unreachable::Cancelled.to_string() => {
                // A cancel is not a failure: no red text, no advice about what
                // to do.
                self.meter.stopped();
                dress(&self.badge, &self.last.borrow(), self.automatic);
                self.action.set_label(DOWNLOAD);
                self.action.add_css_class("suggested-action");
                self.status_line.set_visible(true);
            }
            Err(why) => {
                // Verbatim, then what to do about it. A mirror being
                // down and a machine having no network look identical
                // from in here and only one is the user's to fix.
                self.meter.failed(&format!("{why}\n\n{STORES}"));
                dress(&self.badge, &self.last.borrow(), self.automatic);
                self.action.set_label(DOWNLOAD);
                self.action.add_css_class("suggested-action");
                self.status_line.set_visible(true);
            }
        }
    }
}

/// What Roblox published: the release notes, and the link to read them at the
/// source.
struct Changelog {
    scroller: gtk::ScrolledWindow,
    title: gtk::Label,
    body: gtk::Label,
    open: gtk::LinkButton,
}

impl Changelog {
    fn new() -> Self {
        // `title-2` rather than `title-1`: at this window's width a full release
        // heading on one line is most of the card, and the larger size wrapped it
        // across two before the notes had said anything.
        let notes_title =
            gtk::Label::builder().xalign(0.0).wrap(true).css_classes(["title-2"]).label("Fetching…").build();

        // Selectable so a line can be quoted into an issue. `use_markup`
        // because `changelog::render_entries` returns Pango markup and escapes
        // what it interpolates.
        let notes_body = gtk::Label::builder()
            .xalign(0.0)
            .yalign(0.0)
            .wrap(true)
            .selectable(true)
            .use_markup(true)
            .label("Roblox's release notes, from the DevForum.")
            .build();

        // Or the selectable label takes focus and opens with everything
        // selected. Selection is also cleared after each new text, which
        // re-selects it.
        notes_body.set_can_focus(false);

        // A `card` sets the notes apart from the status caption; it has no
        // padding, hence the inner margins.
        let notes_inner = gtk::Box::new(gtk::Orientation::Vertical, 12);
        notes_inner.set_margin_top(16);
        notes_inner.set_margin_bottom(16);
        notes_inner.set_margin_start(16);
        notes_inner.set_margin_end(16);
        notes_inner.append(&notes_title);
        notes_inner.append(&notes_body);

        let notes_card = gtk::Box::new(gtk::Orientation::Vertical, 0);
        notes_card.add_css_class("card");
        notes_card.append(&notes_inner);

        let notes_box = gtk::Box::new(gtk::Orientation::Vertical, 0);
        notes_box.set_margin_top(18);
        notes_box.set_margin_bottom(6);
        notes_box.set_margin_start(18);
        notes_box.set_margin_end(18);
        notes_box.append(&notes_card);

        let scroller = gtk::ScrolledWindow::builder()
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vexpand(true)
            .child(&notes_box)
            .build();

        // The DevForum link, out of the notes row and into the header bar. It is a
        // second way to read what is already on screen, which does not deserve to
        // sit beside the button that does something.
        let open = gtk::LinkButton::with_label("https://devforum.roblox.com/c/updates/release-notes", "Read");
        open.set_visible(false);
        Changelog { scroller, title: notes_title, body: notes_body, open }
    }

    fn show(&self, checked: &Option<Checked>) {
        match checked {
            Some(checked) => {
                let (title, body) = release_lines_full(&checked.release, checked.entries.as_deref());
                self.title.set_label(&title);
                self.body.set_markup(&body);
                // Setting the text of a selectable label selects all of it.
                self.body.select_region(0, 0);
                if let Ok((release, _)) = &checked.release {
                    self.open.set_uri(&release.web_url());
                    self.open.set_visible(true);
                }
            }
            None => {
                self.title.set_label("Fetching…");
                self.body.set_text("Roblox's release notes, from the DevForum.");
                self.body.select_region(0, 0);
                self.open.set_visible(false);
            }
        }
    }
}

/// The bar under the changelog: a status line, the download meter and the one
/// button.
fn update_footer() -> (gtk::Box, gtk::Label, Rc<crate::download_progress::Meter>, gtk::Button) {
    // One button relabelled by state, so that a check turns this window from
    // one state into the other. Not `Install`: it is Check or `DOWNLOAD`.
    let action = gtk::Button::with_label(CHECK);
    action.add_css_class("pill");
    action.set_hexpand(true);
    action.set_height_request(48);

    // Without this line a changelog and a button imply "up to date", which
    // cannot be established.
    let status_line = gtk::Label::builder().xalign(0.0).wrap(true).css_classes(["dim-label", "caption"]).build();

    let footer = gtk::Box::new(gtk::Orientation::Vertical, 12);
    footer.set_margin_top(12);
    footer.set_margin_bottom(18);
    // Level with the card above it: a full-width button inset differently from
    // the thing it sits under reads as belonging to a different window.
    footer.set_margin_start(18);
    footer.set_margin_end(18);
    let meter = crate::download_progress::Meter::new();
    footer.append(&status_line);
    footer.append(meter.widget());
    footer.append(&action);
    (footer, status_line, meter, action)
}

fn update_window(parent: &gtk::Window) -> adw::Window {
    let window = adw::Window::builder()
        .transient_for(parent)
        .modal(true)
        .title("Roblox build")
        // About a system updater's measure for prose.
        .default_width(460)
        // The height stayed: this is how much release note is worth having on
        // screen before the scrollbar takes over.
        .default_height(660)
        .build();
    cordial_shell::host_window::disable_gtk_inspector(&window);
    window
}

fn updates_banner() -> adw::Banner {
    // A banner, not an accented header button. It shows whichever matters more:
    // a waiting update, or that automatic updates are off (not an error; Manual
    // is a choice).
    let banner = adw::Banner::new("");
    banner.set_revealed(false);
    // Goes to the setting rather than flipping it: the Version page is the one
    // writer and this window has no config path. The action is the main window's,
    // where Settings opens, so this modal window has to get out of its way.
    banner.connect_button_clicked(|banner| {
        let Some(window) = banner.root().and_downcast::<gtk::Window>() else { return };
        let Some(main) = window.transient_for() else { return };
        window.close();
        if let Err(e) = WidgetExt::activate_action(&main, "win.settings", Some(&"version".to_variant())) {
            tracing::warn!(target: "update", "could not open Settings: {e}");
        }
    });
    banner
}

/// The label once a check says there is something newer.
pub(super) const DOWNLOAD: &str = "Download Roblox";

/// The resting label, in every mode including Automatic. Roblox publishes no
/// Android version number this can compare against, so "nothing newer" is the
/// near-permanent answer and this is the near-permanent word on the button.
pub(super) const CHECK: &str = "Check for updates";

/// The button's label while the request is in flight.
pub(super) const CHECKING: &str = "Checking…";

/// The button's word, decided by state rather than update mode. Download is
/// gated on a source existing, not an update: a newer engine may have no file
/// to fetch.
pub(super) fn action_label(checked: &Option<Checked>) -> &'static str {
    match checked {
        Some(checked) if checked.offers_download() => DOWNLOAD,
        _ => CHECK,
    }
}
