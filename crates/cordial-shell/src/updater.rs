//! The Roblox-build button in the header bar and the settings that govern it
//! (`docs/design/updating-roblox.md`). It is always there, left of Settings, so
//! nothing moves when an update appears. Choosing a build lives on the Version
//! page: a second picker here would drift.
//!
//! An update is established by comparing with the build a profile on Latest
//! runs ([`cordial_update::store::latest`], ADR-054). With an empty store, or
//! while `CORDIAL_APK` names the build, the installed version is not known and
//! must not read "up to date". Roblox publishes no Android download (ADR-015);
//! the fetch is from a mirror (ADR-025).
//!
//! The check runs on its own thread once the window is up, because `http`'s
//! twenty-second timeout would freeze the GTK thread.

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::mpsc;
use std::time::Duration;

use cordial_update::changelog::{self, DocsSource, Entry, Notes, Release};
use cordial_update::download::{Refusal, Source, URL_ENV};
use cordial_update::metered::{self, Metered};
use cordial_update::settings::{Automatic, DownloadOn, Plan, UpdateSettings};
use cordial_update::version;
use cordial_update::Unreachable;

use crate::install;
use crate::runtime_versions::DownloadJob;
use crate::settings::persist;
use crate::shell_config::ShellConfig;

/// The resting icon: a package, worn whenever no
/// update is known. Themed rather than drawn like its neighbours.
const PACKAGE_ICON: &str = "package-x-generic-symbolic";

/// Worn only when an update is actually waiting.
const UPDATE_ICON: &str = "software-update-available-symbolic";

/// How long after the window is up before the check starts, so a TLS handshake
/// does not compete with the first paint.
const AFTER_WINDOW: Duration = Duration::from_millis(250);

/// How often the main loop polls the check's channel. A GTK widget is not
/// `Send`, so the answer is collected on its thread.
const POLL: Duration = Duration::from_millis(100);

/// What one check found out.
#[derive(Debug, Clone)]
pub struct Checked {
    metered: Metered,
    /// The version of the build installed here, when Cordial has any business
    /// claiming to know it. `None` is the ordinary case.
    installed: Option<String>,
    release: Result<(Release, Notes), Unreachable>,
    /// The newest build a source can supply for this architecture, which is not
    /// the newest announced: Roblox has published a release for ARM only, and
    /// comparing against the announcement then asks for attention forever.
    obtainable: Option<String>,
    /// What changed, from whichever Creator Hub page Roblox's navigation calls
    /// the current release. Allowed to fail apart from `release`: the DevForum
    /// listing gives the version number, and `None` falls back to the
    /// announcement post.
    entries: Option<Vec<Entry>>,
    /// A line about [`Self::entries`] when one is owed (the request failed, or
    /// a fallback page stood in). Kept for the window: printing it alone left a
    /// user pressing Check with no visible answer.
    entries_why: Option<String>,
    /// There is no build at all, which `installed` alone does not say: it is
    /// also `None` while `CORDIAL_APK` names the build for this run.
    missing: bool,
}

/// See [`Checked::missing`].
fn nothing_installed() -> bool {
    install::updates_blocked().is_none() && installed_version().is_none()
}

impl Checked {
    /// The newest engine major Roblox has published, if the DevForum answered.
    fn latest_major(&self) -> Option<u32> {
        self.release.as_ref().ok().map(|(r, _)| r.major)
    }

    /// Re-read the installed version after an install, or the badge stays lit.
    /// Read the same way as before, so `update_available` compares like with
    /// like.
    fn reread_installed(&mut self) {
        self.installed = install::installed_version();
        self.missing = nothing_installed();
    }

    /// Whether a newer build is established. Both operands or nothing: an
    /// unknown installed version is not an old one.
    fn update_available(&self) -> bool {
        // Against what can be installed (`obtainable`). No fallback to the
        // announced major when no source answered: a failed network is no
        // evidence of a build for this architecture.
        match (self.installed.as_deref(), self.obtainable.as_deref()) {
            (Some(here), Some(there)) => version::is_newer(there, here),
            _ => false,
        }
    }

    /// Whether the button downloads: for a newer build, and for the first one.
    fn offers_download(&self) -> bool {
        self.update_available() || (self.missing && self.obtainable.is_some())
    }

    /// Roblox announced a build newer than anything installable here, which is
    /// said so that somebody reading those notes knows why.
    fn newer_announced_than_obtainable(&self) -> bool {
        match (self.obtainable.as_deref().and_then(version::major_of), self.latest_major()) {
            (Some(have), Some(announced)) => have < announced,
            _ => false,
        }
    }
}

/// The header-bar button. No config path: nothing it leads to writes a setting.
pub fn header_button(parent: &impl IsA<gtk::Window>, config: Rc<RefCell<ShellConfig>>) -> gtk::Button {
    let parent = parent.as_ref().clone();
    let button = gtk::Button::from_icon_name(PACKAGE_ICON);
    let last: Rc<RefCell<Option<Checked>>> = Rc::new(RefCell::new(None));
    // One install per process, whichever control started it: `update_store`'s
    // flock stops only a second process, so two calls from here race and the
    // loser is told "another Cordial" is busy. Checked and set around every
    // call in this file.
    let installing: Rc<std::cell::Cell<bool>> = Rc::new(std::cell::Cell::new(false));

    let automatic = config.borrow().automatic_updates;
    dress(&button, &last.borrow(), automatic);

    // Manual does no background request of any kind — that is the whole of what
    // the setting says — so nothing is started here and the button is a refresh
    // control until somebody presses it.
    if automatic != Automatic::Manual {
        let button = button.clone();
        let last = last.clone();
        let parent = parent.clone();
        let config = config.clone();
        let installing = installing.clone();
        glib::timeout_add_local_once(AFTER_WINDOW, move || {
            check(move |checked| {
                let available = checked.update_available();
                // Asked for even when only one branch can act, so the settings
                // decide what is said.
                let plan = update_settings(&config.borrow()).plan(checked.metered);
                *last.borrow_mut() = Some(checked);
                dress(&button, &last.borrow(), automatic);
                if !available {
                    return;
                }
                match plan {
                    // Silent: a failure only prints. `plan` already turns
                    // Background into CheckAndAsk on a metered connection.
                    Plan::CheckAndDownload => {
                        let button = button.clone();
                        let last = last.clone();
                        let installing = installing.clone();
                        installing.set(true);
                        // Silent means no window, not nothing at all: the
                        // button turns into the bar for the length of it.
                        crate::download_progress::show_on_button(&button, None);
                        let header = button.clone();
                        on_worker_reporting(
                            |report: &dyn Fn(cordial_update::provider::Progress)| {
                                let cancel = cordial_update::provider::Cancel::new();
                                cordial_update::provider::update_store(
                                    &cordial_update::install::Store::live(cordial_shell::profile::all_pinned_versions),
                                    &cancel,
                                    &mut |p| report(p),
                                )
                                .map_err(|e| e.to_string())
                            },
                            move |step| crate::download_progress::show_on_button(&header, Some(&step)),
                            move |outcome| {
                                installing.set(false);
                                match outcome {
                                    Ok(version) => {
                                        tracing::info!(
                                            target: "update",
                                            "installed Roblox {version} in the background"
                                        );
                                        // The badge must go out: nothing else
                                        // re-runs the comparison.
                                        if let Some(checked) = last.borrow_mut().as_mut() {
                                            checked.reread_installed();
                                        }
                                        dress(&button, &last.borrow(), automatic);
                                    }
                                    Err(why) => {
                                        tracing::warn!(
                                            target: "update",
                                            "a background update did not install: {why}"
                                        );
                                        // The bar has to give the icon back
                                        // on this path too, or it sits there
                                        // pulsing for a download that ended.
                                        dress(&button, &last.borrow(), automatic);
                                    }
                                }
                            },
                        );
                    }
                    Plan::CheckAndAsk { why } => tracing::info!(
                        target: "update",
                        "a newer Roblox build has been published; not downloading: {}",
                        why.unwrap_or_else(|| "Roblox updates is set to Ask first".into())
                    ),
                    Plan::DoNotCheck => {}
                }
                // Ask opens the window with an Update button on launch; the
                // other modes only leave a badge.
                if automatic == Automatic::Ask {
                    present(&parent, config.clone(), last.clone(), button.clone(), installing.clone());
                }
            });
        });
    }

    {
        let last = last.clone();
        let parent = parent.clone();
        let config = config.clone();
        let button_for_click = button.clone();
        let installing = installing.clone();
        button.connect_clicked(move |_| {
            present(&parent, config.clone(), last.clone(), button_for_click.clone(), installing.clone());
        });
    }

    button
}

/// Icon, tooltip and attention state. Split from [`dress`] to be testable
/// without `gtk::init`.
fn dressing(last: &Option<Checked>, automatic: Automatic) -> (&'static str, &'static str, bool) {
    match last {
        Some(checked) if checked.update_available() => (UPDATE_ICON, "Roblox has published a newer build", true),
        Some(_) => (PACKAGE_ICON, "Roblox build", false),
        None if automatic == Automatic::Manual => (PACKAGE_ICON, "Check for a Roblox update", false),
        None => (PACKAGE_ICON, "Roblox build", false),
    }
}

/// What the banner says, if anything; split out as [`dressing`] is. A waiting
/// update outranks the standing setting.
fn banner_text(last: &Option<Checked>, automatic: Automatic) -> Option<(String, bool)> {
    if let Some(checked) = last {
        if checked.update_available() {
            return Some(("A newer Roblox build is available.".to_string(), false));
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
            // update has Download below.
            banner.set_button_label(if actionable { Some("Settings") } else { None });
            banner.set_revealed(true);
        }
        None => banner.set_revealed(false),
    }
}

/// Put the button in the state its knowledge earns, after every check.
fn dress(button: &gtk::Button, last: &Option<Checked>, automatic: Automatic) {
    let (icon, tooltip, _attention) = dressing(last, automatic);
    button.set_icon_name(icon);
    button.set_tooltip_text(Some(tooltip));
    // No accent: `.suggested-action` marks a dialog's affirmative action, not
    // state. The icon changes and the `AdwBanner` speaks.
    button.remove_css_class("suggested-action");
}

/// A transport error in one line. Not `split(':')`, whose first colon is the
/// one in the URL's `https://`: the HTTP status is kept and the rest is on
/// stdout.
fn short_reason(why: &str) -> String {
    if let Some(at) = why.find("HTTP ") {
        let tail = &why[at..];
        let end = tail.find([':', '\n']).unwrap_or(tail.len());
        return tail[..end].trim().to_string();
    }
    // No status (DNS, timeout): the first line, bounded by characters. Slicing
    // bytes panics mid-character, translated messages have them, and a panic in
    // the worker leaves the window on "Checking…" for ever.
    let line = why.lines().next().unwrap_or(why).trim();
    match line.char_indices().nth(60) {
        Some((cut, _)) => format!("{}…", &line[..cut]),
        None => line.to_string(),
    }
}

/// What a profile on Latest launches ([`install::installed_version`]); `None`
/// for an empty store or while `CORDIAL_APK` names the build. Shared by
/// [`check`] and `present`'s provisional paint.
fn installed_version() -> Option<String> {
    install::installed_version()
}

/// Ask the network and the cache off the GTK thread and hand the answer back on
/// it.
fn check(then: impl Fn(Checked) + 'static) {
    on_worker(
        move || {
            let metered = metered::current();
            let installed = installed_version();
            let release = changelog::latest().and_then(|r| changelog::notes(&r).map(|n| (r, n)));
            // The DevForum gives the announcement; the Creator Hub gives the
            // table, from the page Roblox's navigation calls current, not by
            // matching the major. Its failure is recorded and changes nothing
            // else.
            let mut entries_why = None;
            let entries = release.as_ref().ok().and_then(|_| match changelog::docs_notes() {
                Ok((DocsSource::CurrentRelease, entries)) => Some(entries),
                // The navigation named no "Current release", so the newest
                // dated page stood in.
                Ok((DocsSource::Newest { date }, entries)) => {
                    // The entries did arrive and are shown; this says only that
                    // the label was not found.
                    entries_why = Some(format!("Showing the newest notes listed, week of {date}."));
                    Some(entries)
                }
                Err(why) => {
                    tracing::warn!(target: "update", "the release-notes page did not answer: {why}");
                    entries_why = Some(format!(
                        "Changelog unavailable: Roblox's release notes ({}).",
                        short_reason(&why.to_string())
                    ));
                    None
                }
            });
            // The version list is small (about 100 kB); `metered` governs the
            // download, not this check.
            let obtainable = cordial_update::provider::newest_obtainable();
            // Whole here, because the window says it plainly: see `plainly`.
            if let Err(why) = &release {
                tracing::warn!(target: "update", "the DevForum did not answer: {why}");
            }
            Checked { metered, installed, obtainable, release, entries, entries_why, missing: nothing_installed() }
        },
        then,
    )
}

/// [`on_worker`] for work with progress to report. Progress and result are
/// drained by one timer, so they cannot arrive out of order.
pub(crate) fn on_worker_reporting<T: Send + 'static, P: Send + 'static>(
    work: impl FnOnce(&dyn Fn(P)) -> T + Send + 'static,
    progress: impl Fn(P) + 'static,
    then: impl FnOnce(T) + 'static,
) {
    let (ptx, prx) = mpsc::channel::<P>();
    let (tx, rx) = mpsc::channel::<T>();
    std::thread::spawn(move || {
        let value = work(&|update| {
            // Nobody is owed this if the window has gone.
            let _ = ptx.send(update);
        });
        let _ = tx.send(value);
    });

    let mut then = Some(then);
    glib::timeout_add_local(POLL, move || {
        // Progress first and all of it, so the last line before a result is
        // the one shown rather than one the result raced past.
        while let Ok(update) = prx.try_recv() {
            progress(update);
        }
        match rx.try_recv() {
            Ok(value) => {
                if let Some(then) = then.take() {
                    then(value);
                }
                glib::ControlFlow::Break
            }
            Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
            Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
        }
    });
}

/// The plumbing with the work as an argument, so the hand-back is testable
/// without a network. `metered::query` is a blocking D-Bus call, so settings
/// pages must not wait on it either.
pub(crate) fn on_worker<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, then: impl Fn(T) + 'static) {
    let (tx, rx) = mpsc::channel::<T>();
    std::thread::spawn(move || {
        // The window may already be closed; nobody is owed this answer.
        let _ = tx.send(work());
    });

    glib::timeout_add_local(POLL, move || match rx.try_recv() {
        Ok(checked) => {
            then(checked);
            glib::ControlFlow::Break
        }
        Err(mpsc::TryRecvError::Empty) => glib::ControlFlow::Continue,
        // Only reachable if the worker panicked. Left as a Break rather than
        // spinning forever on a channel nothing will ever send to.
        Err(mpsc::TryRecvError::Disconnected) => glib::ControlFlow::Break,
    });
}

/// Both switches and the mode, as `cordial_update` wants them.
pub fn update_settings(config: &ShellConfig) -> UpdateSettings {
    UpdateSettings { automatic: config.automatic_updates, download_on: config.download_on }
}

thread_local! {
    /// The open update window, so a launch-time check does not stack a second
    /// one. Weak, so closing it ends the entry.
    static OPEN: RefCell<Option<glib::WeakRef<adw::Window>>> = const { RefCell::new(None) };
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
fn present_with(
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
        check(move |checked| {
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
const DOWNLOAD: &str = "Download Roblox";

/// The resting label, in every mode including Automatic. Roblox publishes no
/// Android version number this can compare against, so "nothing newer" is the
/// near-permanent answer and this is the near-permanent word on the button.
const CHECK: &str = "Check for updates";

/// The button's label while the request is in flight.
const CHECKING: &str = "Checking…";

/// The button's word, decided by state rather than update mode. Download is
/// gated on a source existing, not an update: a newer engine may have no file
/// to fetch.
fn action_label(checked: &Option<Checked>) -> &'static str {
    match checked {
        // This used to ask whether a source existed and say `Update…` when
        // none did, with the ellipsis meaning "opens a panel that explains why
        // not". A source exists now, so the button does the thing it names.
        Some(checked) if checked.offers_download() => DOWNLOAD,
        _ => CHECK,
    }
}

/// The Version page's "Updates" group: when Cordial looks for a build, and on
/// which connections it fetches one unasked.
pub(crate) fn build_update_group(config: Rc<RefCell<ShellConfig>>, config_path: Rc<PathBuf>) -> adw::PreferencesGroup {
    // The one place in Settings that names the mirror and the signature check.
    let group = adw::PreferencesGroup::builder().title("Updates").description(SETTINGS_DESCRIPTION).build();

    // Switches that cannot take effect say so here, from the user's actual
    // setting.
    if let Some(why) = install::updates_blocked() {
        let row = adw::ActionRow::builder().title("Updates are off for this run").subtitle(why).build();
        group.add(&row);
    }

    // Order has to match Automatic::index/from_index; the labels come from the
    // enum so the wording lives in one file rather than two.
    let model =
        gtk::StringList::new(&[Automatic::Background.label(), Automatic::Ask.label(), Automatic::Manual.label()]);
    let automatic = adw::ComboRow::builder()
        .name("automatic_updates")
        .title("Roblox updates")
        .subtitle(AUTO_UPDATE_SUBTITLE)
        .model(&model)
        .selected(config.borrow().automatic_updates.index())
        .build();
    {
        let config = config.clone();
        let config_path = config_path.clone();
        automatic.connect_selected_notify(move |row| {
            config.borrow_mut().automatic_updates = Automatic::from_index(row.selected());
            persist(&config, &config_path);
        });
    }
    group.add(&automatic);

    // One "metered" switch, not also a "Wi-Fi" one: Cordial cannot see whether
    // a link is wireless, so both were one question.
    let metered_row = adw::SwitchRow::builder()
        .name("download_on")
        .title("Download on metered connection")
        .subtitle("Asking NetworkManager about this connection…")
        .active(config.borrow().download_on.metered)
        .build();

    {
        let config = config.clone();
        let config_path = config_path.clone();
        metered_row.connect_active_notify(move |row| {
            config.borrow_mut().download_on = DownloadOn { metered: row.is_active() };
            persist(&config, &config_path);
        });
    }
    group.add(&metered_row);
    // Off the GTK thread: `metered::query` blocks on D-Bus.
    on_worker(metered::current, move |m| metered_row.set_subtitle(&connection_line(m)));

    // Only for somebody who chose a source of their own. The address may carry
    // an `&`.
    if std::env::var_os(cordial_update::download::URL_ENV).is_some() {
        let source_row = adw::ActionRow::builder()
            .title("Download source")
            .subtitle(source_line(&Source::configured()))
            .use_markup(false)
            .build();
        group.add(&source_row);
    }
    group
}

/// What the dropdown means, in the three sentences the modes differ by.
const AUTO_UPDATE_SUBTITLE: &str = "Ask first opens the changelog. Only when I check waits for the header-bar button.";

/// Said on the settings group. One sentence, and both halves matter.
pub const SETTINGS_DESCRIPTION: &str =
    "Builds come from APKPure, and install only if Roblox's signing certificate signed them.";

/// What to do when a fetch fails. Names no app store: neither is a source
/// Cordial can use.
const STORES: &str = "Try again, or import a file on the Version page in Settings.";

/// What the fetch does. One string, because naming the mirror without the
/// signature check would read as trusting it.
const FETCH_EXPLAINS: &str = "Builds come from APKPure, and install only if Roblox's signing certificate signed them.";

/// Said on the installed-build group, naming where the picker went, so that a
/// group with no control does not read as broken (ADR-054).
const INSTALLED_DESCRIPTION: &str = "Which build a profile runs is chosen on the Version page in Settings.";

/// The top row: which of the three states this is, and why.
fn status_lines(checked: &Option<Checked>, automatic: Automatic) -> (String, String) {
    let Some(checked) = checked else {
        // Opening this window is itself a check, so there is no "not checked"
        // state here.
        return (
            "Checking…".to_string(),
            format!(
                "Asking the DevForum what Roblox has published. Roblox updates is set to {}; this \
                 request is one you asked for by opening this window.",
                automatic.label()
            ),
        );
    };

    if checked.update_available() {
        let here = checked.installed.clone().unwrap_or_default();
        let latest = checked.latest_major().unwrap_or_default();
        return (
            format!("Roblox has published engine {latest}"),
            format!(
                "The build here is {here}. Update opens what Cordial knows about getting a newer \
                 one; it cannot fetch this build itself, because Roblox publishes none to fetch."
            ),
        );
    }

    if checked.missing {
        return (NOT_DOWNLOADED.to_string(), FETCH_EXPLAINS.to_string());
    }

    match (&checked.installed, checked.latest_major()) {
        // The honest ordinary case, and the one that must not be rounded to "up
        // to date": Roblox serves no version for the Android build, so there is
        // no second operand to compare against what is installed.
        (None, Some(latest)) => (
            "Whether this build is current cannot be established".to_string(),
            format!(
                "Roblox's newest release notes are for engine {latest}. Cordial cannot tell which \
                 engine the APK here is, so saying \"up to date\" would be a guess."
            ),
        ),
        (Some(here), Some(latest)) => (
            "Nothing newer".to_string(),
            format!("This build is engine {here}, and Roblox's newest release notes are for {latest}."),
        ),
        // The DevForum did not answer. Naming it beats a blank row, which reads
        // as Roblox having published nothing.
        (_, None) => (
            "Could not check".to_string(),
            match &checked.release {
                Err(why) => plainly(why),
                Ok(_) => "The release notes carried no engine number.".to_string(),
            },
        ),
    }
}

const NOT_DOWNLOADED: &str = "Roblox is not downloaded yet.";

/// Why the DevForum did not answer, for the card where its notes would be. The
/// address and the socket's own words are in the log; here they were twice, and
/// told somebody without a network nothing they could use.
fn plainly(why: &Unreachable) -> String {
    match why {
        Unreachable::Transport { .. } => {
            "Roblox's developer forum could not be reached. Check your internet connection and try again.".into()
        }
        Unreachable::Status { status, .. } => {
            format!("Roblox's developer forum answered with an error (HTTP {status}). Try again later.")
        }
        other => other.to_string(),
    }
}

/// What a press of Check found, for the footer, and whether it is an error. It
/// must not say "up to date": an APK obtained elsewhere has no installed
/// version to compare.
fn check_outcome(checked: &Checked) -> (String, bool) {
    // An available update already shows itself: the button becomes Download and
    // the banner appears. A line repeating it would be a third thing saying one
    // thing.
    if checked.update_available() {
        return (String::new(), false);
    }

    if let (true, Some(newest)) = (checked.missing, &checked.obtainable) {
        return (format!("The newest build for this computer is {newest}."), false);
    }

    match (&checked.installed, checked.latest_major()) {
        // Why is in the card above, once.
        (_, None) if checked.release.is_err() => ("Could not check for updates.".to_string(), true),
        (_, None) => ("Could not check: the release notes carried no engine number.".to_string(), true),
        (None, Some(_)) if checked.missing => ("No build to download was found. Try again later.".to_string(), true),
        (Some(here), Some(latest)) => (
            format!(
                "Checked just now: nothing newer. This build is engine {here}, and Roblox's \
                     newest is {latest}."
            ),
            false,
        ),
        // The ordinary state, and the one that must not be rounded to "up to
        // date". It still reports that the check happened and what it learned,
        // which is the half that was missing.
        (None, Some(latest)) => (
            format!(
                "Checked just now: Roblox's newest release notes are for engine {latest}. \
                     Which engine this APK is cannot be read, so whether it is current is not \
                     something Cordial can say."
            ),
            false,
        ),
    }
}

fn version_line(recorded: Option<String>, missing: bool) -> String {
    match recorded {
        None if missing => NOT_DOWNLOADED.to_string(),
        Some(version) => format!("Roblox {version}, the newest build in Cordial's store."),
        // Not "Cordial has fetched none": a chosen APK reaches this too, so no
        // cause is named.
        None => "Not known.".to_string(),
    }
}

/// What NetworkManager said and what the switch it sits under makes of it.
fn connection_line(metered: Metered) -> String {
    let then = if metered.is_metered() {
        "Automatic downloads wait unless this is on."
    } else {
        "Automatic downloads go ahead either way."
    };
    format!("{}. {then}", metered.describe())
}

/// What the download-source row says, asked of [`Source::configured`], which
/// also refuses a URL without a hash.
fn source_line(configured: &Result<Source, Refusal>) -> String {
    match configured {
        Ok(source) => format!(
            "{URL_ENV} points Cordial at a build you chose:\n{}\nThis window does not fetch it; \
             it shows what is installed and where a build comes from.",
            source.url
        ),
        Err(refusal) => refusal.to_string(),
    }
}

/// The release-notes heading and the notes whole: this window scrolls, so
/// nothing is clipped.
fn release_lines_full(release: &Result<(Release, Notes), Unreachable>, entries: Option<&[Entry]>) -> (String, String) {
    // The card reads markup. `render_entries` escapes its own; the rest is
    // plain text off the network and is escaped here.
    let escaped = |text: &str| gtk::glib::markup_escape_text(text).to_string();
    match release {
        // The Creator Hub table, else the announcement post, which is only a
        // covering note.
        Ok((release, notes)) => {
            let body = match entries {
                Some(entries) if !entries.is_empty() => changelog::render_entries(entries),
                _ => escaped(notes.text().trim()),
            };
            (heading(release, notes), body)
        }
        Err(why) => ("Could not fetch the release notes".to_string(), escaped(&plainly(why))),
    }
}

fn heading(release: &Release, notes: &Notes) -> String {
    let when = release.created_at.split('T').next().unwrap_or_default();
    if when.is_empty() {
        notes.title.clone()
    } else {
        format!("{} — {when}", notes.title)
    }
}

#[cfg(test)]
mod tests;
