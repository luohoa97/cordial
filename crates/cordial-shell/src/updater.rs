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

mod window;
mod settings_group;
use window::present;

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

#[cfg(test)]
mod tests;
