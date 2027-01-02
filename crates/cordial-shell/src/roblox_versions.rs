//! The Version page: which Roblox build this profile runs and which builds
//! Cordial keeps (ADR-033), with a row's actions to use, launch or remove it.
//! Below are the mirror's x86-64 versions not kept, listed when the page is
//! first shown. A download passes the update's signature check and becomes this
//! profile's pin, or it would be the oldest entry and pruned at the next
//! launch.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;

use cordial_shell::i18n::{fill, noop, tr};
use cordial_shell::profile;
use cordial_update::provider::{self, mirror, Available, Cancel};
use cordial_update::store::{self, Entry};
use cordial_update::Unreachable;

use crate::download_progress::{download_button, Meter, MeterRow};
use crate::shell_config::ShellConfig;

/// Said above the choice, not after a failure, because the failure it pre-empts
/// looks like Cordial breaking: Roblox refuses clients older than a minimum it
/// sets server-side, whenever it chooses, and every pin ends there eventually.
const SERVER_MINIMUM: &str =
    noop("A pinned build that stops joining games was retired by Roblox, not broken by Cordial.");

/// Said of a build on the list of ADR-106.
const KNOWN_BROKEN: &str = noop("Known not to work with this version of Cordial");

/// The line under a version number. `loaded_by` is compared with this Cordial,
/// as the record means this shim got it through `dlopen`. No record is worded
/// as unknown, not a warning: older builds have none.
pub fn describe(entry: &Entry, current: Option<&str>, this_cordial: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if entry.known_broken {
        parts.push(tr(KNOWN_BROKEN));
    }
    if current == Some(entry.version.as_str()) {
        parts.push(tr("Latest"));
    }
    match entry.loaded_by.as_deref() {
        Some(v) if v == this_cordial => parts.push(tr("Loaded by this Cordial")),
        Some(v) => parts.push(fill(&tr("Last loaded by Cordial {version}"), &[("version", &v)])),
        None => parts.push(tr("Not loaded by Cordial yet")),
    }
    if !entry.complete {
        parts.push(tr("kept without its APK, so it cannot be chosen"));
    }
    parts.push(profile::human_bytes(entry.bytes));
    parts.join(" · ")
}

/// Why a remove button is greyed out, or `None` when it is not.
pub fn removal_blocked(version: &str, current: Option<&str>, pinned_anywhere: &[String]) -> Option<&'static str> {
    if current == Some(version) {
        Some(noop("Latest cannot be removed"))
    } else if pinned_anywhere.iter().any(|p| p == version) {
        Some(noop("A profile is pinned to this build"))
    } else {
        None
    }
}

/// The row's subtitle, led by the fact that matters most when it is true.
fn subtitle(active: bool, detail: &str) -> String {
    if active {
        format!("{} · {detail}", tr("Active — used on launch"))
    } else {
        detail.to_string()
    }
}

/// The versions offered for download, minus those the store has whole. Compares
/// builds, not strings (the mirror's `2.738.1397` is the store's
/// `2.738.0.1397`). A build kept without its APK is still offered.
pub fn downloadable<'a>(offered: &'a [Available], kept: &[Entry]) -> Vec<&'a Available> {
    offered
        .iter()
        .filter(|a| !kept.iter().any(|e| e.complete && cordial_update::version::same_build(&a.name, &e.version)))
        .collect()
}

enum Offer {
    NotAsked,
    Asking,
    Listed(Vec<Available>),
    Failed(String),
}

struct View {
    config: Rc<RefCell<ShellConfig>>,
    config_path: PathBuf,
    /// The line under the runtimes about what is kept.
    note: adw::PreferencesGroup,
    /// The Android runtime's row on the Runtimes group, and everything
    /// currently inside it, so a repopulate can take it out and put it back.
    android: adw::ExpanderRow,
    android_rows: RefCell<Vec<gtk::Widget>>,
    offer: RefCell<Offer>,
    /// Download Roblox, Import from a file, Import from Sober and their meter
    /// (`settings::roblox::build_build_row`). Persistent: they own a running import's state.
    acquire: Vec<adw::ActionRow>,
    acquire_meter: gtk::Widget,
    /// Kept across repopulating rather than rebuilt with the rest, because the
    /// meter inside it is the only thing showing a download that is running.
    meter_row: gtk::ListBoxRow,
    /// The list inside the download dialog, replaced each time it opens and
    /// refilled when the mirror answers while it is open.
    download_rows: RefCell<Option<gtk::ListBox>>,
    meter: Rc<Meter>,
    busy: RefCell<Option<(String, Arc<Cancel>)>>,
}

/// The Version page, with the builds between `first` and `last`, which belong to
/// `settings::version`.
pub fn build_version_page(
    parent: &gtk::Window,
    config: Rc<RefCell<ShellConfig>>,
    config_path: PathBuf,
    first: Option<&adw::PreferencesGroup>,
    last: &adw::PreferencesGroup,
) -> adw::PreferencesPage {
    // The acquire rows redraw this page when an import lands, but exist before
    // it does, so they reach it through a cell filled in below.
    let redraw: Rc<RefCell<Option<Weak<View>>>> = Rc::new(RefCell::new(None));
    let (acquire, acquire_meter, refresh) = crate::settings::build_build_row(
        parent,
        Rc::new({
            let redraw = redraw.clone();
            move || {
                if let Some(view) = redraw.borrow().clone() {
                    repopulate_soon(&view);
                }
            }
        }),
    );
    let config_for_runtimes = config.clone();
    let config_path_for_runtimes = config_path.clone();
    let page = adw::PreferencesPage::builder()
        .title(tr("Version"))
        // The name `open_on_start` addresses it by: `settings=version`.
        .name("version")
        // Checked on disk: `symbolic/actions/` in Adwaita.
        .icon_name("document-open-recent-symbolic")
        .build();

    // The meter sits in the runtime's own row, where a running download is
    // visible, rather than in the dialog that started it (which closes). It is
    // one persistent widget: nothing else shows a download that is running.
    let meter_row = MeterRow::new();
    let (meter, meter_row) = (meter_row.meter.clone(), meter_row.row.clone());

    let android = adw::ExpanderRow::builder().title("Android").build();
    let runtimes = adw::PreferencesGroup::builder()
        .title(tr("Runtimes"))
        .description(tr("Press a runtime to see its builds. Each keeps its own."))
        .build();
    runtimes.add(&android);
    // What is kept and why, under the list once there is something in it.
    let note = adw::PreferencesGroup::builder()
        .description(
            tr("Android keeps the newest build, the one before it, the last one that loaded, any build a profile is pinned to and any a client is running. Removing one does not touch Sober's files."),
        )
        .visible(false)
        .build();
    page.add(&crate::settings::restart_card());
    if let Some(first) = first {
        page.add(first);
    }
    page.add(&runtimes);
    page.add(&note);
    page.add(last);

    let view = Rc::new(View {
        acquire,
        acquire_meter: {
            // A bare hidden box in an expander leaves an empty sliver row, so
            // the box gets a row that follows its visibility.
            let widget = acquire_meter.widget().clone();
            let row = gtk::ListBoxRow::builder().activatable(false).selectable(false).child(&widget).build();
            row.set_visible(widget.is_visible());
            widget.connect_visible_notify({
                let row = row.clone();
                move |w| row.set_visible(w.is_visible())
            });
            row.upcast()
        },
        config,
        config_path,
        note,
        android,
        android_rows: RefCell::new(Vec::new()),
        offer: RefCell::new(Offer::NotAsked),
        meter_row,
        download_rows: RefCell::new(None),
        meter,
        busy: RefCell::new(None),
    });
    *redraw.borrow_mut() = Some(Rc::downgrade(&view));
    populate(&view);
    // Every other runtime that is here gets its row beside Android's. Android
    // keeps its own bespoke rows for now (pins, the mirror list).
    for row in crate::runtime_versions::sections(config_for_runtimes, config_path_for_runtimes) {
        runtimes.add(&row);
    }

    last.add(&avoid_broken_row(&view, refresh));

    // The one strong reference to the view: row handlers hold a `Weak`, so
    // without this it drops on return. The page's signal keeps it as long as
    // the page. The mirror is asked on first showing, as most openings of
    // Settings never come here.
    let held = view.clone();
    page.connect_map(move |_| ask(&held));
    page
}

/// The switch for the list of builds known not to work (ADR-106). It belongs to the updates, and is
/// made here because the rows above change with it.
fn avoid_broken_row(view: &Rc<View>, refresh: Rc<dyn Fn()>) -> adw::SwitchRow {
    let row = adw::SwitchRow::builder()
        .name("avoid_broken_builds")
        .title(tr("Avoid builds known not to work"))
        .subtitle(tr("Gets a short list from GitHub with each check, and stays on the last build that loaded."))
        .active(view.config.borrow().avoid_broken_builds)
        .build();
    let weak = Rc::downgrade(view);
    row.connect_active_notify(move |row| {
        let Some(view) = weak.upgrade() else { return };
        view.config.borrow_mut().avoid_broken_builds = row.is_active();
        if let Err(e) = crate::shell_config::save(&view.config_path, &view.config.borrow()) {
            tracing::warn!(target: "settings", "could not save the choice to avoid broken builds: {e}");
        }
        // Turned on, it waits for the next check, like the setting above it.
        if !row.is_active() {
            cordial_update::broken::forget(&store::root());
            refresh();
        }
    });
    row
}

/// Ask the mirror which versions exist, once, off the main thread.
fn ask(view: &Rc<View>) {
    if !matches!(*view.offer.borrow(), Offer::NotAsked) {
        return;
    }
    *view.offer.borrow_mut() = Offer::Asking;
    let weak = Rc::downgrade(view);
    crate::worker::on_worker_reporting(
        |_: &dyn Fn(())| mirror::offered().map_err(|e| e.to_string()),
        |_| {},
        move |outcome| {
            if let Some(view) = weak.upgrade() {
                *view.offer.borrow_mut() = match outcome {
                    Ok(listed) => Offer::Listed(listed),
                    Err(why) => {
                        let line = crate::download_progress::loggable(&why);
                        tracing::warn!(target: "update", "could not list versions to download: {line}");
                        Offer::Failed(why)
                    }
                };
                populate(&view);
            }
        },
    );
}

/// Later, not now: every handler that changes the store runs inside a signal
/// on a widget this would remove.
fn repopulate_soon(view: &Weak<View>) {
    let view = view.clone();
    glib::idle_add_local_once(move || {
        if let Some(view) = view.upgrade() {
            populate(&view);
        }
    });
}

/// The tick on the active row, and an invisible one of the same size on every
/// other row so the titles line up in a column rather than jumping sideways.
pub(crate) fn tick(active: bool) -> gtk::Image {
    let image = gtk::Image::from_icon_name("object-select-symbolic");
    image.set_opacity(if active { 1.0 } else { 0.0 });
    image
}

pub(crate) fn icon_button(icon: &str, tooltip: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_valign(gtk::Align::Center);
    button.add_css_class("flat");
    button.set_tooltip_text(Some(tooltip));
    button
}

/// Rebuilt from disk every time, rather than patched: the store changes under
/// this page whenever a launch or an update keys a build, and a list assembled
/// once is wrong by the next one.
fn populate(view: &Rc<View>) {
    for row in view.android_rows.borrow_mut().drain(..) {
        view.android.remove(&row);
    }
    let weak = Rc::downgrade(view);

    let profile_name = view.config.borrow().profile.clone();
    let profile_dir = profile::dir(&profile_name);
    let pinned = profile_dir.as_ref().ok().and_then(|d| profile::pinned_version(d));
    let root = store::root();
    let entries = store::list();
    // What Latest runs: the newest build a launch may run, not whatever the old
    // slot happens to point at (ADR-054).
    let current = store::latest(&entries).map(|e| e.version.clone());
    let pinned_anywhere = profile::all_pinned_versions();
    let this_cordial = env!("CARGO_PKG_VERSION");

    // Nothing to choose between, so only the ways to get a build are listed. A
    // pin keeps the list: Latest is then the way back from it.
    let nothing_kept = entries.is_empty() && pinned.is_none();
    view.android.set_subtitle(&match pinned.as_ref().or(current.as_ref()) {
        Some(version) => fill(
            &tr("Roblox {version}, used by the {profile} profile"),
            &[("version", version), ("profile", &profile_name)],
        ),
        None => tr("Roblox is not downloaded yet"),
    });
    let list = Rows(view);
    if !nothing_kept {
        list.add(&adw::ActionRow::builder().title(tr("Server minimum")).subtitle(tr(SERVER_MINIMUM)).build());
    }

    let profile_dir = match profile_dir {
        Ok(dir) => dir,
        Err(e) => {
            let row = adw::ActionRow::builder().title(tr("This profile cannot hold a pin")).subtitle(e).build();
            list.add(&row);
            return;
        }
    };

    // Shown where the choice is, rather than only by the launch refusing: a
    // pin that cannot be honoured stops this profile launching at all.
    let status = crate::runtime_versions::status_row();
    // Derived from state rather than the click, because every choice
    // repopulates the page and an event's message would vanish with the rows.
    let target = pinned.clone().or_else(|| current.clone());
    if let Some(warning) = target
        .as_deref()
        .and_then(|t| profile::downgrade_warning(profile::last_roblox_version(&profile_dir).as_deref(), t))
    {
        show_status(&status, &tr("Older than this profile last ran"), &warning);
    }

    let follow = adw::ActionRow::builder()
        .title(tr("Latest"))
        .subtitle(subtitle(
            pinned.is_none(),
            &match (&current, store::held_back(&entries)) {
                (Some(v), Some(newest)) => crate::install::held_back_line(v, &newest.version),
                (Some(v), None) => {
                    fill(&tr("Roblox {version} now, and newer builds as they are downloaded"), &[("version", v)])
                }
                (None, _) => tr("The newest build Cordial has, and newer builds as they are downloaded"),
            },
        ))
        .activatable(true)
        .build();
    follow.add_prefix(&tick(pinned.is_none()));
    let play = icon_button("media-playback-start-symbolic", &tr("Use Latest and launch"));
    follow.add_suffix(&play);
    if !nothing_kept {
        list.add(&follow);
    }
    connect_use(&follow, &play, &profile_dir, None, &status, &weak);

    if let Some(pin) = pinned.as_deref().filter(|p| !entries.iter().any(|e| e.version == *p)) {
        let row = adw::ActionRow::builder()
            .title(format!("Roblox {pin}"))
            .subtitle(tr(
                "Pinned, but Cordial no longer has this build. This profile will not launch until you choose another.",
            ))
            .build();
        row.add_prefix(&tick(true));
        list.add(&row);
    }

    for entry in &entries {
        let active = pinned.as_deref() == Some(entry.version.as_str());
        let row = adw::ActionRow::builder()
            .title(format!("Roblox {}", entry.version))
            .subtitle(subtitle(active, &describe(entry, current.as_deref(), this_cordial)))
            // Not offered rather than offered and refused: an engine without
            // its own APK would run against another version's assets.
            .activatable(entry.complete)
            .build();
        row.add_prefix(&tick(active));

        let play = icon_button("media-playback-start-symbolic", &tr("Use this build and launch"));
        play.set_sensitive(entry.complete);
        row.add_suffix(&play);

        let remove = icon_button("user-trash-symbolic", &tr("Remove this build"));
        if let Some(why) = removal_blocked(&entry.version, current.as_deref(), &pinned_anywhere) {
            remove.set_sensitive(false);
            remove.set_tooltip_text(Some(&tr(why)));
        }
        let version = entry.version.clone();
        let (root, pinned_anywhere) = (root.clone(), pinned_anywhere.clone());
        let (status_for_remove, weak_for_remove) = (status.clone(), weak.clone());
        remove.connect_clicked(move |_| match store::remove_in(&root, &version, &pinned_anywhere) {
            Ok(()) => repopulate_soon(&weak_for_remove),
            Err(e) => {
                tracing::warn!(target: "update", "Roblox {version} was not removed: {e}");
                show_status(&status_for_remove, &tr("The build was not removed"), &e)
            }
        });
        row.add_suffix(&remove);

        list.add(&row);
        if entry.complete {
            connect_use(&row, &play, &profile_dir, Some(entry.version.clone()), &status, &weak);
        }
    }
    list.add(&status);

    view.note.set_visible(!entries.is_empty());

    list.add(&view.meter_row);
    // The last row, the same on every runtime's list: it opens the mirror's
    // versions as plain rows in a dialog.
    let more = adw::ActionRow::builder()
        .title(tr("Download a build…"))
        .subtitle(tr("Signature-checked before Cordial keeps it; it becomes this profile's build."))
        .activatable(true)
        .build();
    more.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
    let weak_more = weak.clone();
    more.connect_activated(move |row| {
        if let Some(view) = weak_more.upgrade() {
            open_download_dialog(&view, row);
        }
    });
    list.add(&more);
    for row in &view.acquire {
        list.add(row);
    }
    list.add(&view.acquire_meter);
    refresh_download_dialog(view);
}

/// The mirror's versions in a dialog. No architecture is named: the provider
/// already filters by the host's ABI.
fn open_download_dialog(view: &Rc<View>, from: &adw::ActionRow) {
    tracing::debug!(target: "update", "Cordial (android) download dialog opened");
    let rows = gtk::ListBox::builder().selection_mode(gtk::SelectionMode::None).build();
    rows.add_css_class("boxed-list");
    *view.download_rows.borrow_mut() = Some(rows.clone());
    refresh_download_dialog(view);

    let group = adw::PreferencesGroup::new();
    group.add(&rows);
    let page = adw::PreferencesPage::new();
    page.add(&group);
    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&adw::HeaderBar::new());
    toolbar.set_content(Some(&page));
    let dialog = adw::Dialog::builder()
        .title(tr("Download a build"))
        .content_width(480)
        .content_height(560)
        .child(&toolbar)
        .build();
    let weak = Rc::downgrade(view);
    dialog.connect_closed(move |_| {
        if let Some(view) = weak.upgrade() {
            *view.download_rows.borrow_mut() = None;
        }
    });
    dialog.present(Some(from));
}

/// Refills the dialog's list, if it is open.
fn refresh_download_dialog(view: &Rc<View>) {
    if view.download_rows.borrow().is_none() {
        return;
    }
    let Ok(profile_dir) = profile::dir(&view.config.borrow().profile) else { return };
    fill_downloads(view, &store::list(), &profile_dir);
}

/// Adds to the Android runtime's row and remembers what it added, so the next
/// `populate` can take it all out again.
struct Rows<'a>(&'a Rc<View>);

impl Rows<'_> {
    fn add(&self, widget: &impl IsA<gtk::Widget>) {
        self.0.android.add_row(widget);
        self.0.android_rows.borrow_mut().push(widget.clone().upcast());
    }
}

fn failed_listing_row(why: &str) -> adw::ActionRow {
    // `why` quotes the mirror's address, and an `&` in markup blanks the subtitle.
    adw::ActionRow::builder().title(tr("Could not list versions to download")).subtitle(why).use_markup(false).build()
}

fn fill_downloads(view: &Rc<View>, entries: &[Entry], profile_dir: &Path) {
    let Some(rows) = view.download_rows.borrow().clone() else { return };
    while let Some(child) = rows.first_child() {
        rows.remove(&child);
    }
    let weak = Rc::downgrade(view);

    let offer = view.offer.borrow();
    let listed = match &*offer {
        Offer::NotAsked | Offer::Asking => {
            let row = adw::ActionRow::builder().title(tr("Asking APKPure which versions it has…")).build();
            let spinner = gtk::Spinner::new();
            spinner.start();
            row.add_suffix(&spinner);
            rows.append(&row);
            return;
        }
        Offer::Failed(why) => {
            let row = failed_listing_row(why);
            let retry = icon_button("view-refresh-symbolic", &tr("Ask again"));
            retry.connect_clicked(move |_| {
                if let Some(view) = weak.upgrade() {
                    *view.offer.borrow_mut() = Offer::NotAsked;
                    ask(&view);
                    repopulate_soon(&Rc::downgrade(&view));
                }
            });
            row.add_suffix(&retry);
            rows.append(&row);
            return;
        }
        Offer::Listed(listed) => listed,
    };

    let offered = downloadable(listed, entries);
    if offered.is_empty() {
        let row = adw::ActionRow::builder().title(tr("Every version APKPure lists is already kept")).build();
        rows.append(&row);
        return;
    }

    let busy = view.busy.borrow();
    let broken = cordial_update::broken::kept(&store::root());
    for available in offered {
        let row = adw::ActionRow::builder().title(format!("Roblox {}", available.name)).build();
        if broken.lists(&available.name) {
            row.set_subtitle(&tr(KNOWN_BROKEN));
        }
        let running = match &*busy {
            Some((name, cancel)) if *name == available.name => Some(cancel.clone()),
            _ => None,
        };
        let download = download_button(&tr("Download this build and use it"), running.clone(), busy.is_some());
        if running.is_none() {
            let (available, profile_dir, weak) = (available.clone(), profile_dir.to_path_buf(), weak.clone());
            download.connect_clicked(move |button| {
                // The meter is in the runtime's row, so the dialog's job is done.
                if let Some(dialog) = button.ancestor(adw::Dialog::static_type()).and_downcast::<adw::Dialog>() {
                    dialog.close();
                }
                if let Some(view) = weak.upgrade() {
                    start_download(&view, available.clone(), profile_dir.clone());
                }
            });
        }
        row.add_suffix(&download);
        rows.append(&row);
    }
}

fn start_download(view: &Rc<View>, version: Available, profile_dir: PathBuf) {
    if view.busy.borrow().is_some() {
        return;
    }
    let cancel = Arc::new(Cancel::new());
    *view.busy.borrow_mut() = Some((version.name.clone(), cancel.clone()));
    view.meter_row.set_visible(true);
    view.meter.start();
    repopulate_soon(&Rc::downgrade(view));

    let (meter, finished, weak) = (view.meter.clone(), view.meter.clone(), Rc::downgrade(view));
    crate::worker::on_worker_reporting(
        move |report: &dyn Fn(provider::Progress)| {
            provider::obtain_into_store(&version, &store::root(), &cancel, &mut |p| report(p))
        },
        move |step| meter.step(&step),
        move |outcome: Result<String, Unreachable>| {
            // The pin is written whether or not the page is still open. A
            // download that finishes after Settings closed is otherwise an
            // unpinned old build, and the next launch prunes it.
            match outcome {
                Ok(version) => match profile::set_pinned_version(&profile_dir, Some(&version)) {
                    Ok(()) => finished.finish(&version),
                    Err(e) => finished.failed(&format!(
                        "Roblox {version} was downloaded, but could not be made this profile's build: {e}"
                    )),
                },
                Err(Unreachable::Cancelled) => finished.stopped(),
                Err(e) => finished.failed(&e.to_string()),
            }
            if let Some(view) = weak.upgrade() {
                *view.busy.borrow_mut() = None;
                populate(&view);
            }
        },
    );
}

fn show_status(status: &adw::ActionRow, title: &str, detail: &str) {
    status.set_title(title);
    status.set_subtitle(detail);
    status.set_visible(true);
}

/// Clicking the row makes it this profile's build; play also launches. Play
/// writes the pin: ADR-033 left a per-launch override out on purpose.
fn connect_use(
    row: &adw::ActionRow,
    play: &gtk::Button,
    profile_dir: &Path,
    version: Option<String>,
    status: &adw::ActionRow,
    view: &Weak<View>,
) {
    let choose = {
        let (profile_dir, version, status, view) =
            (profile_dir.to_path_buf(), version.clone(), status.clone(), view.clone());
        move || -> bool {
            match profile::set_pinned_version(&profile_dir, version.as_deref()) {
                Ok(()) => {
                    // A row in this runtime's list launches this runtime, whatever
                    // the Settings picker said last: the button sits inside it.
                    if let Some(view) = view.upgrade() {
                        let changed = view.config.borrow_mut().game_runtime.take().is_some();
                        if changed && let Err(e) = crate::shell_config::save(&view.config_path, &view.config.borrow()) {
                            tracing::warn!(target: "settings", "could not save the runtime choice: {e}");
                        }
                    }
                    repopulate_soon(&view);
                    true
                }
                Err(e) => {
                    tracing::warn!(target: "settings", "could not save the Roblox version choice: {e}");
                    show_status(&status, &tr("The choice was not saved"), &e);
                    false
                }
            }
        }
    };
    let choose = Rc::new(choose);

    let on_row = choose.clone();
    row.connect_activated(move |_| {
        on_row();
    });

    play.connect_clicked(move |button| {
        // Taken before the dialog closes: once it has, this button is no
        // longer inside the launcher window and `win.launch` cannot be found
        // from it.
        let window = button.root().and_downcast::<gtk::Window>();
        if !choose() {
            return;
        }
        if let Some(dialog) = button.ancestor(adw::Dialog::static_type()).and_downcast::<adw::Dialog>() {
            dialog.close();
        }
        if let Some(window) = window {
            let _ = window.activate_action("win.launch", None);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn entry(version: &str, loaded_by: Option<&str>, complete: bool) -> Entry {
        Entry {
            version: version.into(),
            dir: PathBuf::from("/nonexistent"),
            loaded_by: loaded_by.map(Into::into),
            bytes: 118_732_400,
            complete,
            // No fixture here has a real engine on disk to hash; `None` is
            // exactly what `ensure_content_hash` reports for the same reason.
            content_hash: None,
            signer: None,
            provenance: None,
            version_code: None,
            known_broken: false,
        }
    }

    #[test]
    fn a_build_nothing_has_loaded_is_unknown_rather_than_broken() {
        let line = describe(&entry("2.738.0.1397", None, true), None, "0.14.0");
        assert_eq!(line, "Not loaded by Cordial yet · 118.7 MB");
    }

    #[test]
    fn the_current_build_loaded_by_this_cordial_says_both() {
        let line = describe(&entry("2.738.0.1397", Some("0.14.0"), true), Some("2.738.0.1397"), "0.14.0");
        assert_eq!(line, "Latest · Loaded by this Cordial · 118.7 MB");
    }

    #[test]
    fn an_engine_without_its_apk_says_why_it_cannot_be_chosen() {
        let line = describe(&entry("2.734.0.917", Some("0.13.0"), false), None, "0.14.0");
        assert!(line.contains("Last loaded by Cordial 0.13.0"), "{line}");
        assert!(line.contains("cannot be chosen"), "{line}");
    }

    #[test]
    fn remove_is_withheld_from_the_current_build_and_a_pinned_one_only() {
        let pins = vec!["2.0".to_string()];
        assert!(removal_blocked("3.0", Some("3.0"), &pins).is_some());
        assert!(removal_blocked("2.0", Some("3.0"), &pins).is_some());
        assert_eq!(removal_blocked("1.0", Some("3.0"), &pins), None);
    }

    /// The mirror's three-component name against the store's four, for one
    /// build. With a string comparison the kept build would be offered again.
    #[test]
    fn a_kept_build_is_not_offered_again_under_the_mirrors_spelling() {
        let offered = vec![
            Available { name: "2.738.1397".into(), code: 2 },
            Available { name: "2.734.917".into(), code: 1 },
            Available { name: "2.730.790".into(), code: 0 },
        ];
        let kept = vec![entry("2.738.0.1397", None, true), entry("2.734.0.917", None, false)];
        let names: Vec<&str> = downloadable(&offered, &kept).iter().map(|a| a.name.as_str()).collect();
        // 734 is kept without its APK, so downloading it is still useful.
        assert_eq!(names, ["2.734.917", "2.730.790"]);
    }

    #[test]
    fn the_active_row_leads_with_being_active() {
        assert_eq!(subtitle(true, "118.7 MB"), "Active — used on launch · 118.7 MB");
        assert_eq!(subtitle(false, "118.7 MB"), "118.7 MB");
    }

    #[test]
    #[ignore = "needs a display; run alone with --ignored"]
    fn why_listing_failed_is_shown_as_written() {
        adw::init().unwrap();
        let why = "could not reach https://m.example.invalid/app_version?hl=en-US&package_name=x";
        assert!(crate::shows(&failed_listing_row(why), why));
    }
}
