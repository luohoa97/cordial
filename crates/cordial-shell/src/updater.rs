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

/// The resting icon, here and on the Updates page: a package, worn whenever no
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
                        why.unwrap_or_else(|| "Auto update is Ask".into())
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
        if !checked.missing && checked.newer_announced_than_obtainable() {
            if let Some(latest) = checked.latest_major() {
                return Some((
                    format!(
                        "Roblox has published {latest}, but there is no build of it for this \
                         computer's architecture yet. You are on the newest one there is."
                    ),
                    false,
                ));
            }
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
/// those are a page in Settings and the APK picker is on the Version page.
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
        .title("Roblox Build")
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
    // Goes to the setting rather than flipping it: the Updates page is the one
    // writer and this window has no config path. The action is the main window's,
    // where Settings opens, so this modal window has to get out of its way.
    banner.connect_button_clicked(|banner| {
        let Some(window) = banner.root().and_downcast::<gtk::Window>() else { return };
        let Some(main) = window.transient_for() else { return };
        window.close();
        if let Err(e) = WidgetExt::activate_action(&main, "win.settings", Some(&"updates".to_variant())) {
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

/// "Updates", a page of its own. Its icon is the package: the other one means
/// an update is waiting.
pub fn build_update_page(config: Rc<RefCell<ShellConfig>>, config_path: Rc<PathBuf>) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("Updates")
        // The name `open_on_start` addresses the page by; without it
        // `settings=updates` shows the first page.
        .name("updates")
        .icon_name(PACKAGE_ICON)
        .build();
    page.add(&build_update_group(config.clone(), config_path));
    page.add(&build_source_group(config));
    page
}

/// Where a newer build comes from and what this connection counts as, under the
/// two switches they explain.
fn build_source_group(_config: Rc<RefCell<ShellConfig>>) -> adw::PreferencesGroup {
    let group =
        // The one place in the UI that names the mirror: a settings page is
        // where somebody looks for how things work.
        adw::PreferencesGroup::builder()
            .title("Getting a newer build")
            .description(FETCH_EXPLAINS)
            .build();

    // Switches that cannot take effect say so here, from the user's actual
    // setting.
    if let Some(why) = install::updates_blocked() {
        let row = adw::ActionRow::builder().title("Updates are off for this run").subtitle(why).build();
        group.add(&row);
    }

    group.add(&build_architecture_row());

    // The address is the user's own, and may carry an `&`.
    let source_row = adw::ActionRow::builder()
        .title("Download source")
        .subtitle(source_line(&Source::configured()))
        .use_markup(false)
        .build();
    group.add(&source_row);

    let connection_row = adw::ActionRow::builder().title("This connection").subtitle("Asking NetworkManager…").build();
    group.add(&connection_row);

    // Off the GTK thread: `metered::query` blocks on D-Bus.
    {
        let connection_row = connection_row.clone();
        on_worker(metered::current, move |m| connection_row.set_subtitle(&connection_line(m)));
    }

    group
}

/// The architecture as a person calls it.
fn architecture_name(abi: &str) -> &str {
    match abi {
        "arm64-v8a" => "arm64",
        other => other,
    }
}

/// The one line under "Roblox build". Says why there is no dropdown, because a
/// read-only row beside an updater reads as a control that has gone missing.
const BUILD_ARCHITECTURE_SUBTITLE: &str = "Other builds need translation, which Cordial cannot do yet.";

/// The architecture whose build Cordial installs. Not a dropdown: it is fixed
/// when the binary is compiled (ADR-043).
fn build_architecture_row() -> adw::ActionRow {
    let row = adw::ActionRow::builder().title("Roblox build").subtitle(BUILD_ARCHITECTURE_SUBTITLE).build();
    let value = gtk::Label::builder()
        .label(format!("{} (this computer)", architecture_name(cordial_update::apk::HOST_ABI)))
        .css_classes(["dim-label"])
        .valign(gtk::Align::Center)
        .build();
    row.add_suffix(&value);
    row
}

/// The dropdown, in the order of the enum's `index`, and the switches.
fn build_update_group(config: Rc<RefCell<ShellConfig>>, config_path: Rc<PathBuf>) -> adw::PreferencesGroup {
    // Not "Updates" — the page is called that now, and a group repeating its own
    // page's title is a heading that says nothing.
    let group = adw::PreferencesGroup::builder().title("Automatic updates").description(SETTINGS_DESCRIPTION).build();

    // Order has to match Automatic::index/from_index; the labels come from the
    // enum so the wording lives in one file rather than two.
    let model =
        gtk::StringList::new(&[Automatic::Background.label(), Automatic::Ask.label(), Automatic::Manual.label()]);
    let automatic = adw::ComboRow::builder()
        .name("automatic_updates")
        .title("Auto update")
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
        .subtitle(
            "A connection NetworkManager only guesses is unmetered counts as metered, which an \
             ordinary wired desktop often is.",
        )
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
    group
}

/// What the dropdown means, in the three sentences the modes differ by.
const AUTO_UPDATE_SUBTITLE: &str =
    "Ask opens the changelog when an update is waiting. Manual checks only when you press the \
     header-bar button.";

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
                "Asking the DevForum what Roblox has published. Auto update is {}; this request \
                 is one you asked for by opening this window.",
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

/// What NetworkManager said and what the switches make of it. A LAN desktop
/// usually answers `GUESS_NO`, which counts as metered.
fn connection_line(metered: Metered) -> String {
    let verdict = if metered.is_metered() {
        "Treated as metered, so Download on metered connection governs it. Only an explicit \
         unmetered answer takes the other branch."
    } else {
        "Treated as unmetered, so Download on metered connection does not need to be on."
    };
    format!("{}.\n{verdict}", metered.describe())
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
mod tests {
    use super::*;

    /// Closing the window leaves its download running, and the window opened
    /// again shows it and can stop it.
    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn a_download_outlives_its_window_and_can_still_be_cancelled() {
        use std::sync::atomic::{AtomicBool, Ordering};
        static FINISH: AtomicBool = AtomicBool::new(false);
        fn job() -> DownloadJob {
            Box::new(|_, cancel| {
                while !FINISH.load(Ordering::SeqCst) {
                    if cancel.stopped() {
                        return Err(Unreachable::Cancelled.to_string());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
                Ok("2.700.0.1".to_string())
            })
        }
        fn find(from: &gtk::Widget) -> Option<gtk::Button> {
            match from.downcast_ref::<gtk::Button>().filter(|b| b.has_css_class("pill")) {
                Some(button) => Some(button.clone()),
                None => std::iter::successors(from.first_child(), |c| c.next_sibling()).find_map(|c| find(&c)),
            }
        }
        adw::init().unwrap();
        let pump = |ms| glib::MainContext::default().block_on(glib::timeout_future(Duration::from_millis(ms)));
        let shown = || {
            gtk::Window::list_toplevels()
                .into_iter()
                .filter_map(|w| w.downcast::<adw::Window>().ok())
                .find(|w| w.title().as_deref() == Some("Roblox Build"))
        };
        let parent = gtk::Window::new();
        parent.present();
        // Something to download, and nothing asked of the network to learn it.
        let last = Rc::new(RefCell::new(Some(Checked {
            obtainable: Some("2.700.0.1".into()),
            missing: true,
            ..checked(None, None)
        })));
        let header = gtk::Button::new();
        let installing = Rc::new(std::cell::Cell::new(false));
        let open = || {
            let config = Rc::new(RefCell::new(ShellConfig::default()));
            present_with(&parent, config, last.clone(), header.clone(), installing.clone(), job);
            pump(200);
            let window = shown().expect("no update window");
            let action = find(window.upcast_ref()).unwrap();
            (window, action)
        };

        // When the window is closed during a download, and opened again.
        let (window, action) = open();
        action.emit_clicked();
        window.close();
        pump(200);
        assert!(installing.get() && !window.is_visible(), "closing must not stop the download");
        let (again, action) = open();
        assert!(again == window && again.is_visible());
        assert_eq!(action.label().as_deref(), Some("Cancel"));

        // Then Cancel stops it, and a closed window is gone for good.
        action.emit_clicked();
        pump(400);
        assert!(!installing.get());
        assert_eq!(action.label().as_deref(), Some(DOWNLOAD));
        again.close();
        pump(200);
        assert!(shown().is_none());
        // The last references: `OPEN` is weak and must find nothing now.
        drop((window, again));

        // A download that finishes while the window is closed takes it with it.
        let (window, action) = open();
        action.emit_clicked();
        window.close();
        FINISH.store(true, Ordering::SeqCst);
        pump(400);
        assert!(!installing.get() && shown().is_none());
    }

    /// The banner's button opens Settings in the main window, and the update
    /// window, which is modal over it, makes way.
    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn the_banners_settings_button_opens_settings_in_the_main_window() {
        adw::init().unwrap();
        let parent = gtk::Window::new();
        let asked = Rc::new(RefCell::new(None));
        let settings = gtk::gio::SimpleAction::new("settings", Some(glib::VariantTy::STRING));
        settings.connect_activate({
            let asked = asked.clone();
            move |_, page| *asked.borrow_mut() = page.and_then(|p| p.str()).map(str::to_string)
        });
        let actions = gtk::gio::SimpleActionGroup::new();
        actions.add_action(&settings);
        parent.insert_action_group("win", Some(&actions));
        parent.present();

        let config = ShellConfig { automatic_updates: Automatic::Manual, ..Default::default() };
        let last = Rc::new(RefCell::new(Some(checked(Some("2.700.0.1"), Some(700)))));
        present(&parent, Rc::new(RefCell::new(config)), last, gtk::Button::new(), Rc::default());
        let window = OPEN.with(|open| open.borrow().as_ref().and_then(glib::WeakRef::upgrade)).unwrap();
        let banner = crate::find(window.upcast_ref::<gtk::Widget>(), &|w| w.is::<adw::Banner>()).unwrap();
        let banner = banner.downcast::<adw::Banner>().unwrap();
        assert_eq!(banner.button_label().as_deref(), Some("Settings"));

        banner.emit_by_name::<()>("button-clicked", &[]);
        assert_eq!(asked.borrow().as_deref(), Some("updates"));
        assert!(!window.is_visible());
        parent.close();
    }

    /// Manual mode has no background check, so each opening asks again.
    #[test]
    #[ignore = "requires a GTK display; run alone"]
    fn reopening_the_window_in_manual_mode_checks_again() {
        adw::init().unwrap();
        let parent = gtk::Window::new();
        parent.present();
        let config = ShellConfig { automatic_updates: Automatic::Manual, ..Default::default() };
        let config = Rc::new(RefCell::new(config));
        let last = Rc::new(RefCell::new(Some(checked(Some("2.700.0.1"), Some(700)))));

        present(&parent, config, last, gtk::Button::new(), Rc::default());

        let window = OPEN.with(|open| open.borrow().as_ref().and_then(glib::WeakRef::upgrade)).unwrap();
        let action = crate::find(window.upcast_ref::<gtk::Widget>(), &|w| w.has_css_class("pill")).unwrap();
        let action = action.downcast::<gtk::Button>().unwrap();
        assert_eq!(action.label().as_deref(), Some(CHECKING));
        assert!(!action.is_sensitive());
        window.close();
        parent.close();
    }

    #[test]
    fn the_build_row_names_architectures_the_way_a_person_would() {
        // `arm64-v8a` is Android's spelling; the row shows what a user calls it,
        // and the host's own value must be one of the two this build can be.
        assert_eq!(architecture_name("arm64-v8a"), "arm64");
        assert_eq!(architecture_name("x86_64"), "x86_64");
        assert!(matches!(architecture_name(cordial_update::apk::HOST_ABI), "arm64" | "x86_64"));
    }
    use cordial_update::Sha256Hash;

    fn release(major: u32) -> Release {
        Release {
            major,
            title: format!("Release Notes for {major}"),
            id: 4763851,
            slug: format!("release-notes-for-{major}"),
            created_at: "2026-07-29T18:44:52.923Z".into(),
        }
    }

    fn notes(major: u32) -> Notes {
        Notes {
            title: format!("Release Notes for {major}"),
            created_at: "2026-07-29T18:44:52.923Z".into(),
            html: "<p>Hi all,<br>\nPleased to announce that it has landed.</p>".into(),
        }
    }

    /// The reason shown must be a reason, not the URL's `https` scheme.
    #[test]
    fn a_short_reason_is_the_status_and_not_the_url_scheme() {
        let real = "https://create.roblox.com/docs/release-notes/release-notes-736 \
                    answered HTTP 404: <!DOCTYPE html><html lang=\"en-US\">";
        assert_eq!(short_reason(real), "HTTP 404");
        assert_ne!(short_reason(real), "https");

        // No status at all: a first line, bounded, rather than a fragment cut
        // at a character that means nothing here.
        let dns = "https://create.roblox.com/x: could not resolve host";
        let short = short_reason(dns);
        assert!(!short.is_empty());
        assert!(!short.contains('\n'));

        // The bound is in characters: a multi-byte one across byte 59 panicked
        // the worker, ordinary for translated messages.
        let translated = format!("{}é rest of a translated message", "x".repeat(58));
        let short = short_reason(&translated);
        assert!(short.ends_with('…'), "{short}");
        assert_eq!(short.chars().count(), 61, "60 characters and the ellipsis");

        // And a message that is entirely multi-byte, so every boundary is one
        // the byte arithmetic would have got wrong.
        let all_wide = "ネットワークに接続できません".repeat(8);
        let short = short_reason(&all_wide);
        assert!(short.chars().count() <= 61, "{short}");
    }

    fn checked(installed: Option<&str>, latest: Option<u32>) -> Checked {
        Checked {
            metered: Metered::GuessNo,
            installed: installed.map(str::to_string),
            // By default the mirror offers what Roblox announced; at the
            // installed major it offers exactly what is installed.
            obtainable: match (installed, latest) {
                (Some(i), Some(m)) => Some(match version::major_of(i) {
                    Some(here) if here < m => format!("2.{m}.9999"),
                    _ => i.to_string(),
                }),
                (Some(i), None) => Some(i.to_string()),
                (None, Some(m)) => Some(format!("2.{m}.9999")),
                (None, None) => None,
            },
            release: match latest {
                Some(major) => Ok((release(major), notes(major))),
                None => Err(Unreachable::Transport { url: changelog::CATEGORY.into(), why: "no route to host".into() }),
            },
            // No docs table here, so the fallback to the announcement post is
            // what is tested.
            entries: None,
            // `None` rather than a reason, so these fixtures describe "nobody
            // asked" and not "the request failed" -- the second is its own
            // state and gets its own test below.
            entries_why: None,
            missing: false,
        }
    }

    /// A press of Check must leave a sentence behind in every state, or nobody
    /// can tell it ran.
    #[test]
    fn every_check_outcome_says_something() {
        // Nothing newer, and the version is known because Cordial fetched it.
        let (line, err) = check_outcome(&checked(Some("2.736.100"), Some(736)));
        assert!(line.contains("nothing newer"), "{line}");
        assert!(line.contains("736"), "{line}");
        assert!(!err);

        // The ordinary state: no installed version to compare. It must report
        // that the check happened and what it learned, and must NOT claim the
        // build is current -- that is the guess this whole module refuses.
        let (line, err) = check_outcome(&checked(None, Some(736)));
        assert!(line.contains("Checked just now"), "{line}");
        assert!(line.contains("736"), "{line}");
        assert!(!line.contains("up to date"), "{line}");
        assert!(!err);

        // The DevForum did not answer. This one is an error and says why.
        let (line, err) = check_outcome(&checked(None, None));
        assert!(line.starts_with("Could not check"), "{line}");
        assert!(err, "a failed check must be styled as one");

        // An update waiting says nothing here, because the button and the
        // banner both already say it.
        let (line, _) = check_outcome(&checked(Some("2.730.1"), Some(736)));
        assert!(line.is_empty(), "expected the button to speak for this state: {line}");
    }

    /// With no build at all the window said "You are on the newest one there is",
    /// "Not known." and "Which engine this APK is cannot be read", and offered
    /// another check.
    #[test]
    fn without_a_build_the_window_says_so_and_offers_the_download() {
        let missing = |latest| Checked { missing: true, ..checked(None, latest) };
        let there = missing(Some(736));
        assert!(!there.update_available(), "a first build is not an update, and wears no badge");
        assert_eq!(action_label(&Some(there.clone())), DOWNLOAD);
        let ahead = Checked { obtainable: Some("2.735.1".into()), ..there.clone() };
        assert_eq!(banner_text(&Some(ahead), Automatic::Background), None);
        assert_eq!(version_line(None, true), NOT_DOWNLOADED);
        assert!(check_outcome(&there).0.contains("2.736"), "{:?}", check_outcome(&there));
        for text in [check_outcome(&there).0, status_lines(&Some(there), Automatic::Background).1] {
            assert!(!text.contains("APK "), "there is no APK to speak of: {text}");
        }
        // Nothing to download: the button stays the check.
        assert_eq!(action_label(&Some(missing(None))), CHECK);
        let unlisted = Checked { obtainable: None, ..missing(Some(736)) };
        assert_eq!(action_label(&Some(unlisted.clone())), CHECK);
        assert!(check_outcome(&unlisted).1);
    }

    #[test]
    fn a_failed_check_gives_the_reason_once_and_in_plain_words() {
        let c = checked(Some("2.736.100"), None);
        let (_, card) = release_lines_full(&c.release, None);
        let (footer, _) = check_outcome(&c);
        assert!(card.contains("internet connection"), "{card}");
        for text in [&card, &footer] {
            assert!(!text.contains("http") && !text.contains("no route to host"), "{text}");
        }
        assert!(!footer.contains("forum"), "{footer}");
    }

    #[test]
    fn an_unknown_installed_version_is_not_an_old_one_nor_a_current_one() {
        // Roblox serves no version for the Android build, so claiming an update
        // or "up to date" would both be inventions.
        let c = checked(None, Some(732));
        assert!(!c.update_available());
        let (title, body) = status_lines(&Some(c), Automatic::Background);
        assert!(title.contains("cannot be established"), "{title}");
        assert!(body.contains("cannot tell which"), "{body}");
        assert!(!body.contains("up to date") || body.contains("would be a guess"), "{body}");
    }

    #[test]
    fn an_older_installed_engine_than_the_release_notes_is_an_update() {
        // The one honest route to the attention state: the changelog half works,
        // and an installed version Cordial recorded itself is a real operand.
        let c = checked(Some("0.700.1.7001000"), Some(732));
        assert!(c.update_available());
        let (title, body) = status_lines(&Some(c), Automatic::Ask);
        assert!(title.contains("732"), "{title}");
        assert!(body.contains("0.700.1.7001000"), "{body}");
        // And it still refuses to imply a fetch it cannot perform.
        assert!(body.contains("cannot fetch this build itself"), "{body}");
    }

    #[test]
    fn a_current_engine_is_reported_as_nothing_newer() {
        let c = checked(Some("0.732.23.7321040"), Some(732));
        assert!(!c.update_available());
        assert_eq!(status_lines(&Some(c), Automatic::Background).0, "Nothing newer");
    }

    #[test]
    fn a_devforum_that_did_not_answer_is_not_read_as_nothing_published() {
        // Silence here would read as Roblox having published nothing, which is
        // the shape ADR-015 rules out for the version check and is no better for
        // the half that does work.
        let c = checked(Some("0.700.1.7001000"), None);
        assert!(!c.update_available(), "an unreachable forum is not evidence of anything");
        let (title, body) = status_lines(&Some(c), Automatic::Background);
        assert_eq!(title, "Could not check");
        assert!(body.contains("forum could not be reached"), "{body}");
    }

    #[test]
    fn opening_the_window_is_itself_the_check_manual_mode_promises() {
        // Manual means no background checks, so a window opened from the button
        // is already asking and says so.
        let (title, body) = status_lines(&None, Automatic::Manual);
        assert_eq!(title, "Checking…");
        assert!(body.contains("Manual"), "{body}");
        assert!(body.contains("one you asked for"), "{body}");
    }

    /// The fetch is never offered without saying what is checked (ADR-025).
    #[test]
    fn nothing_offers_the_download_without_saying_what_is_checked() {
        for text in [SETTINGS_DESCRIPTION, FETCH_EXPLAINS] {
            assert!(text.contains("APKPure"), "{text}");
            assert!(
                text.contains("signing certificate") || text.contains("signed it"),
                "names the mirror without naming the check: {text}"
            );
        }
    }

    #[test]
    fn the_dropdown_subtitle_distinguishes_the_three_modes() {
        // Ask and Update in background differ by one behaviour — the dialog on
        // launch — and a dropdown whose options are three words is where that
        // difference goes missing.
        assert!(AUTO_UPDATE_SUBTITLE.contains("opens the changelog"), "{AUTO_UPDATE_SUBTITLE}");
        assert!(AUTO_UPDATE_SUBTITLE.contains("Manual checks only"), "{AUTO_UPDATE_SUBTITLE}");
    }

    /// When something fails, the text says what to do next.
    #[test]
    fn the_failure_text_says_what_to_do_rather_than_only_what_broke() {
        assert!(!STORES.contains("Google Play"), "{STORES}");
        assert!(!STORES.contains("Amazon"), "{STORES}");
        assert!(STORES.contains("Version page"), "{STORES}");
        assert!(STORES.contains("Try again"), "{STORES}");
    }

    #[test]
    fn the_button_says_download_only_when_there_is_something_to_download() {
        // The label is the promise: Download exactly when pressing it downloads
        // (ADR-025), and Check never says Download.
        assert_eq!(action_label(&None), CHECK);
        assert_eq!(action_label(&Some(checked(None, Some(732)))), CHECK);
        assert_eq!(action_label(&Some(checked(Some("0.732.23.7321040"), Some(732)))), CHECK);

        let available = checked(Some("0.700.1.7001000"), Some(732));
        assert!(available.update_available());
        assert_eq!(action_label(&Some(available)), DOWNLOAD);

        assert!(!CHECK.contains("Download"), "{CHECK}");
        // No ellipsis on either. GNOME's convention is that `…` means the
        // button opens something rather than doing it, and both of these now
        // do the thing they name.
        assert!(!DOWNLOAD.ends_with('…'), "{DOWNLOAD}");
        assert!(!CHECK.ends_with('…'), "{CHECK}");
    }

    /// A build not published for this architecture is not an update: announced
    /// 735 with only an ARM build must leave 2.734 quiet.
    #[test]
    fn an_announced_build_with_no_obtainable_version_is_not_an_update() {
        let mut state = checked(Some("2.734.0.917"), Some(735));
        // What the mirror can actually supply for x86-64.
        state.obtainable = Some("2.734.917".to_string());

        assert!(!state.update_available(), "the newest obtainable build is installed, so nothing is waiting");
        assert!(
            state.newer_announced_than_obtainable(),
            "and the window should still be able to explain why 735 is not on offer"
        );

        let (_, attention) = (0, dressing(&Some(state.clone()), Automatic::Ask).2);
        assert!(!attention, "no attention for an update that cannot be installed");

        // And once a 735 does appear for this architecture, it is an update again.
        state.obtainable = Some("2.735.1200".to_string());
        assert!(state.update_available());
    }

    /// The banner says the more urgent of two things, and says nothing when
    /// there is nothing to say.
    #[test]
    fn the_banner_prefers_news_over_a_standing_setting() {
        let waiting = checked(Some("2.700.1.7001000"), Some(732));
        let (text, has_button) = banner_text(&Some(waiting), Automatic::Manual).expect("a banner");
        assert!(text.contains("newer Roblox build is available"), "{text}");
        assert!(!has_button, "the window already has the Download button below it");

        // Nothing waiting, checks off: the standing condition surfaces, with
        // somewhere to go about it.
        let current = checked(Some("2.732.9999"), Some(732));
        let (text, has_button) = banner_text(&Some(current.clone()), Automatic::Manual).expect("a banner");
        assert!(text.contains("Automatic update checks are off"), "{text}");
        assert!(has_button, "a banner naming a setting must offer a way to it");

        // Nothing waiting, checks on: no banner at all.
        assert!(banner_text(&Some(current), Automatic::Ask).is_none());
    }

    /// The badge must go out once its update is installed: `Checked::installed`
    /// is a snapshot from before the download.
    #[test]
    fn installing_the_update_puts_the_badge_out() {
        let automatic = Automatic::Ask;

        // Before: behind by a major, so the button asks for attention.
        let mut state = checked(Some("0.700.1.7001000"), Some(732));
        let (icon, _, attention) = dressing(&Some(state.clone()), automatic);
        assert!(attention, "a build behind the published one must ask for attention");
        assert_eq!(icon, UPDATE_ICON);

        // After: `reread_installed` would have picked this up off disk.
        state.installed = Some("0.732.23.7321040".to_string());
        let (icon, _, attention) = dressing(&Some(state), automatic);
        assert!(!attention, "the badge must go out once the update is installed");
        assert_eq!(icon, PACKAGE_ICON, "and the icon goes back to the package");
    }

    #[test]
    fn the_header_icon_is_the_arrow_only_while_an_update_is_actually_waiting() {
        // The arrow means "update waiting" to any GNOME user, so it is not the
        // resting icon.
        assert_ne!(PACKAGE_ICON, UPDATE_ICON);
        for automatic in [Automatic::Background, Automatic::Ask, Automatic::Manual] {
            let (icon, _, attention) = dressing(&None, automatic);
            assert_eq!(icon, PACKAGE_ICON, "{automatic:?} resting");
            assert!(!attention, "{automatic:?} resting");

            let (icon, _, attention) = dressing(&Some(checked(Some("0.732.23.7321040"), Some(732))), automatic);
            assert_eq!(icon, PACKAGE_ICON, "{automatic:?} nothing newer");
            assert!(!attention, "{automatic:?} nothing newer");

            let (icon, _, attention) = dressing(&Some(checked(Some("0.700.1.7001000"), Some(732))), automatic);
            assert_eq!(icon, UPDATE_ICON, "{automatic:?} update waiting");
            assert!(attention, "{automatic:?} update waiting");
        }
    }

    #[test]
    fn the_installed_group_says_where_the_build_is_chosen_now_that_it_is_not_chosen_here() {
        // The picker lives in Settings only, and a group without one must say
        // where it is.
        assert!(INSTALLED_DESCRIPTION.contains("Version page in Settings"), "{INSTALLED_DESCRIPTION}");
    }

    #[test]
    fn an_unknown_roblox_version_says_why_rather_than_guessing() {
        let line = version_line(None, false);
        assert_eq!(line, "Not known.");
        assert!(version_line(Some("0.732.23.7321040".into()), false).contains("0.732.23.7321040"));
    }

    /// A build superseded by a chosen APK also reaches `None`, so the line must
    /// not claim nothing was ever fetched.
    #[test]
    fn the_unknown_version_line_does_not_claim_nothing_was_ever_fetched() {
        let line = version_line(None, false);
        assert!(!line.contains("has fetched none"), "the line names a specific, unverifiable cause: {line}");
    }

    /// `CORDIAL_APK` is process-wide, so the test that sets it is kept apart
    /// from any other that reads it.
    static ENV: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// While `CORDIAL_APK` names the build, the installed version is not known.
    #[test]
    fn installed_version_is_unknown_while_the_override_is_set() {
        let _g = ENV.lock().unwrap_or_else(|e| e.into_inner());
        std::env::set_var(install::APK_OVERRIDE, "/from/env/base.apk");
        let overridden = installed_version();
        std::env::remove_var(install::APK_OVERRIDE);
        assert_eq!(overridden, None);
        assert_eq!(installed_version(), install::installed_version(), "otherwise the store's newest, in one place");
    }

    #[test]
    fn the_ordinary_desktops_guess_is_shown_as_metered_and_explained() {
        // The surprise this row exists for. This machine answers GUESS_NO on an
        // ordinary LAN, which the rules treat as metered, and somebody who is
        // only told "metered" will disagree with it.
        let line = connection_line(Metered::GuessNo);
        assert!(line.contains("guess"), "{line}");
        assert!(line.contains("Treated as metered"), "{line}");
        assert!(line.contains("Download on metered connection"), "{line}");

        let plain = connection_line(Metered::No);
        assert!(plain.contains("Treated as unmetered"), "{plain}");
        assert!(plain.contains("Download on metered connection"), "{plain}");
    }

    #[test]
    fn the_source_row_reports_the_refusal_it_was_given() {
        // Not a second copy of the reasoning: whatever `Source::configured`
        // decides is what the row says, including the half-configured cases.
        let refused = source_line(&Source::configured());
        // It said "Google Play" while that was where a user had to go. The row
        // now reports where Cordial actually gets a build.
        assert!(refused.contains("APKPure"), "{refused}");

        let hash = Sha256Hash::parse(&format!("sha256:{}", "ab".repeat(32))).unwrap();
        let configured = source_line(&Source::new("https://example.invalid/base.apk", hash));
        assert!(configured.contains("https://example.invalid/base.apk"), "{configured}");
        assert!(configured.contains("does not fetch"), "{configured}");
    }

    #[test]
    fn a_fetched_changelog_shows_its_title_date_and_opening() {
        let (title, body) = release_lines_full(&Ok((release(732), notes(732))), None);
        assert_eq!(title, "Release Notes for 732 — 2026-07-29");
        assert!(body.starts_with("Hi all,"), "{body}");
    }

    #[test]
    fn a_long_set_of_notes_arrives_whole_now_that_it_has_a_window() {
        // Nothing is dropped: a truncated changelog sends people to the
        // DevForum instead.
        let long: String = (0..200).map(|i| format!("line {i}\n")).collect();
        let mut release = notes(732);
        release.html = long.clone();
        let (_, body) = release_lines_full(&Ok((self::release(732), release)), None);
        assert!(body.contains("line 199"), "the last line was dropped");
        assert!(!body.ends_with('…'), "{body}");
    }

    #[test]
    fn an_answer_from_the_worker_thread_reaches_the_main_loop() {
        // Thread, channel and main-loop source can each silently fail to
        // deliver, leaving "Checking…" for ever.
        use std::cell::Cell;
        use std::time::Instant;

        let context = glib::MainContext::default();
        let _guard = context.acquire().expect("the test thread can own the default context");
        let landed = Rc::new(Cell::new(false));
        on_worker(|| checked(Some("0.700.1.7001000"), Some(732)), {
            let landed = landed.clone();
            move |checked: Checked| {
                assert!(checked.update_available());
                landed.set(true);
            }
        });

        let started = Instant::now();
        while !landed.get() && started.elapsed() < Duration::from_secs(5) {
            context.iteration(false);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(landed.get(), "the answer never reached the main loop");
    }

    #[test]
    fn the_shell_config_becomes_the_pair_the_update_crate_plans_from() {
        // The seam between the rows and `UpdateSettings::plan`. If these stopped
        // agreeing, the settings page would be governing nothing and there would
        // be nothing on screen to say so.
        use cordial_update::settings::Plan;
        let config = ShellConfig {
            automatic_updates: Automatic::Background,
            download_on: DownloadOn { metered: false },
            ..Default::default()
        };
        // The switch off and the link metered: held, with the reason.
        match update_settings(&config).plan(Metered::GuessNo) {
            Plan::CheckAndAsk { why: Some(why) } => {
                assert!(why.contains("Download on metered connection"), "{why}");
            }
            other => panic!("a metered link with the switch off must not plan a download: {other:?}"),
        }
        // The same settings on an unmetered link download, which is what stops
        // "off" meaning "never" now that it is the only connection switch.
        assert_eq!(update_settings(&config).plan(Metered::No), Plan::CheckAndDownload);
    }

    /// The press that cancels a download is not also a press of Download. The
    /// provider is a local listener named as the proxy. Run it alone: it sets
    /// process-wide variables.
    #[test]
    #[ignore = "requires a GTK display; run alone with isolated XDG directories"]
    fn cancel_in_the_update_window_does_not_claim_a_background_install() {
        fn walk(widget: &gtk::Widget, found: &mut Vec<gtk::Widget>) {
            found.push(widget.clone());
            let mut child = widget.first_child();
            while let Some(c) = child {
                walk(&c, found);
                child = c.next_sibling();
            }
        }
        let widgets = || {
            let mut found = Vec::new();
            for top in gtk::Window::list_toplevels() {
                walk(&top, &mut found);
            }
            found
        };

        let proxy = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        std::env::set_var("HTTPS_PROXY", format!("http://{}", proxy.local_addr().unwrap()));
        std::env::remove_var("NO_PROXY");
        std::env::remove_var(install::APK_OVERRIDE);

        adw::init().unwrap();
        present(
            &gtk::Window::new(),
            Rc::new(RefCell::new(ShellConfig::default())),
            Rc::new(RefCell::new(Some(checked(Some("2.700.100"), Some(800))))),
            gtk::Button::new(),
            Rc::default(),
        );
        let action = widgets()
            .into_iter()
            .filter_map(|w| w.downcast::<gtk::Button>().ok())
            .find(|b| b.label().as_deref() == Some(DOWNLOAD))
            .expect("the window offers the download");

        action.emit_clicked();
        assert_eq!(action.label().as_deref(), Some("Cancel"));
        action.emit_clicked();
        assert_eq!(action.label().as_deref(), Some("Stopping..."));
        assert!(!action.is_sensitive());
        let said: Vec<String> =
            widgets().into_iter().filter_map(|w| w.downcast::<gtk::Label>().ok()).map(|l| l.label().into()).collect();
        assert!(!said.iter().any(|s| s.contains("already installing")), "{said:?}");
    }

    #[test]
    fn a_release_post_is_shown_as_written() {
        let shown = |release| {
            let (_, body) = release_lines_full(&release, None);
            gtk::pango::parse_markup(&body, '\0').expect("markup the label can read").1.to_string()
        };
        let mut post = notes(732);
        post.html = "<p>Fixes &lt;Frame&gt; &amp; friends</p>".into();
        assert_eq!(shown(Ok((release(732), post))), "Fixes <Frame> & friends");

        let why = Unreachable::Malformed { url: "https://x.invalid/?a=1&b=2".into(), why: "not <json>".into() };
        let said = why.to_string();
        assert_eq!(shown(Err(why)), said);
    }

    #[test]
    #[ignore = "needs a display; run alone with --ignored"]
    fn a_download_url_is_shown_as_written() {
        use cordial_update::download::{HASH_ENV, URL_ENV};
        adw::init().unwrap();
        std::env::set_var(URL_ENV, "https://example.invalid/base.apk?v=1&sig=2");
        std::env::set_var(HASH_ENV, format!("sha256:{}", "ab".repeat(32)));
        let line = source_line(&Source::configured());
        assert!(line.contains("v=1&sig=2"), "{line}");
        let group = build_source_group(Rc::new(RefCell::new(ShellConfig::default())));
        assert!(crate::shows(&group, &line));
    }
}
