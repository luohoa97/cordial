//! One expandable row per runtime on the Version page, from a small trait: what
//! the runtime is, the builds it keeps, how to fetch one and make it Play's.
//! Android predates the trait and keeps its own rows in `roblox_versions.rs`. A
//! runtime list from a manifest scanner (ADR-052) is to fill this; for now
//! `sections` names the ones Cordial ships.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::prelude::*;

use cordial_shell::i18n::{fill as filled, noop, tr, trn};
use cordial_update::provider::{Cancel, Progress};

use crate::download_progress::{download_button, Meter, MeterRow};
use crate::roblox_versions::{icon_button, tick};
use crate::shell_config::ShellConfig;

/// One kept build, as a row.
pub struct Build {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub active: bool,
    /// Whether Play can use this exact build. A runtime that always plays its
    /// newest build says `false` for the rest rather than offering a button
    /// that would run something else.
    pub playable: bool,
    /// `Err(why)` withholds the trash button and says why in its tooltip.
    pub removable: Result<(), String>,
}

pub type DownloadJob = Box<dyn FnOnce(&dyn Fn(Progress), &Cancel) -> Result<String, String> + Send>;

pub trait Runtime {
    /// Display name, also the row title.
    fn title(&self) -> String;
    /// The version Play runs, for the line under the title.
    fn version(&self) -> Option<String>;
    /// Whether this runtime can be launched here. A row that offered builds
    /// nothing could run is worse than no row.
    fn detected(&self) -> bool;
    fn builds(&self) -> Vec<Build>;
    /// Subtitle of the Latest row, `None` for no such row.
    fn latest(&self) -> Option<String>;
    /// What the empty list says, in the same row Android uses for it.
    fn empty_hint(&self) -> String;
    /// Make `build` (or Latest, for `None`) what Play runs, and make this the
    /// runtime Play uses. Saved before it returns.
    fn choose(&self, build: Option<&str>) -> Result<(), String>;
    fn remove(&self, id: &str) -> Result<(), String>;
    /// The download row's title, `None` for a runtime with nothing to fetch.
    fn download_title(&self) -> Option<String>;
    /// The fetch, as a closure that runs on a worker and returns the id of the
    /// build it kept. `Send` because the runtime itself, which holds widgets'
    /// state, stays on the main thread.
    fn download_job(&self) -> DownloadJob;
    /// The title of a row that gets a build some way other than a download, such
    /// as copying one off a headset. `None` for a runtime that has no such step.
    fn acquire_title(&self) -> Option<String> {
        None
    }
    /// Starts that step. `dialog` is the Settings dialog the row sits in, for a
    /// step that pushes pages onto it; `done` asks the list to redraw once a
    /// build has arrived.
    fn acquire(&self, _dialog: &adw::PreferencesDialog, _done: Rc<dyn Fn()>) {}
    /// Which version of the runtime itself is installed, as a line for its
    /// section. `None` for a runtime that has no version of its own to show.
    fn runtime_line(&self) -> Option<String> {
        None
    }
    /// How to ask whether a newer release of the runtime exists. Only for a copy
    /// Cordial manages: one the user supplied is theirs to update.
    fn check_update(&self) -> Option<UpdateCheck> {
        None
    }
    /// Installs the newest release, once the settings or the user said so.
    fn update_job(&self) -> Option<DownloadJob> {
        None
    }
}

pub use crate::runtime_update::UpdateCheck;

/// What the launch check needs of a runtime, owned so it can leave the main
/// thread.
pub struct UpdatableRuntime {
    pub title: String,
    pub label: String,
    pub check: UpdateCheck,
    pub install: DownloadJob,
}

/// Every runtime with something to update, for the check at launch.
pub fn updatable(config: Rc<RefCell<ShellConfig>>, config_path: PathBuf) -> Vec<UpdatableRuntime> {
    let roblox = macos_roblox(&config.borrow(), &config_path);
    all(config, config_path)
        .into_iter()
        .filter(|r| r.detected())
        .filter_map(|r| {
            Some(UpdatableRuntime {
                title: r.title(),
                label: r.runtime_line()?,
                check: r.check_update()?,
                install: r.update_job()?,
            })
        })
        .chain(roblox)
        .collect()
}

/// What a waiting macOS Roblox build is filed under in `runtime_update`.
const MACOS_ROBLOX: &str = "Roblox for macOS";

/// Roblox's macOS client, whose own updater Cordial removes
/// (`mac::install::remove_updater`), so nothing else would fetch a new one. Only
/// when Play would run what is fetched: with Cordial (rosemary) chosen, a build
/// kept and none pinned. The first download is the Play button's.
fn macos_roblox(config: &ShellConfig, config_path: &std::path::Path) -> Option<UpdatableRuntime> {
    let root = cordial_update::store::macos_root();
    let playing = crate::launch::effective_runtime(config.game_runtime.as_deref()) == Some("rosemary");
    let using = macos_build_followed(playing, config.rosemary_build.as_deref(), &root)?;
    let config_path = config_path.to_path_buf();
    Some(UpdatableRuntime {
        title: MACOS_ROBLOX.into(),
        label: format!("Build {using}"),
        check: Box::new(|| {
            cordial_update::mac::newer_than_kept(&cordial_update::store::macos_root())
                .map(|found| found.map(|v| v.version))
                .map_err(|e| e.to_string())
        }),
        install: Box::new(move |report, cancel| {
            let upload = rosemary_download_job()(report, cancel)?;
            // Read again: a build may have been pinned while this one downloaded.
            let pinned = crate::shell_config::load(&config_path).rosemary_build;
            cordial_update::mac::install::filed_automatically(
                &cordial_update::store::macos_root(),
                &upload,
                pinned.as_deref(),
            );
            Ok(format!("Updated to {upload}. The next Play uses it."))
        }),
    })
}

/// The newest kept build, if that is what Play runs.
fn macos_build_followed(playing: bool, pinned: Option<&str>, root: &std::path::Path) -> Option<String> {
    let newest = cordial_update::mac::install::kept(root).pop()?;
    let used = cordial_update::mac::install::playable(root, pinned)?;
    (playing && pinned != Some(used.as_str())).then_some(newest)
}

/// The expander rows for every runtime here, other than Android.
pub fn sections(config: Rc<RefCell<ShellConfig>>, config_path: PathBuf) -> Vec<adw::ExpanderRow> {
    all(config, config_path).into_iter().filter(|r| r.detected()).map(section).collect()
}

fn all(config: Rc<RefCell<ShellConfig>>, config_path: PathBuf) -> Vec<Rc<dyn Runtime>> {
    vec![
        Rc::new(Rosemary { config: config.clone(), config_path: config_path.clone() }),
        Rc::new(AndroidVr { config, config_path }),
    ]
}

struct Section {
    runtime: Rc<dyn Runtime>,
    row: adw::ExpanderRow,
    rows: RefCell<Vec<gtk::Widget>>,
    meter: Rc<Meter>,
    /// The meter's own row, hidden until a download runs: a bare hidden box in
    /// an expander still leaves an empty sliver row, which reads as a double
    /// separator.
    meter_row: gtk::ListBoxRow,
    busy: RefCell<Option<Arc<Cancel>>>,
    status: adw::ActionRow,
}

fn section(runtime: Rc<dyn Runtime>) -> adw::ExpanderRow {
    let row = adw::ExpanderRow::builder().title(runtime.title()).build();
    let MeterRow { meter, row: meter_row } = MeterRow::new();
    let status = status_row();
    let state = Rc::new(Section {
        runtime,
        row: row.clone(),
        rows: RefCell::new(Vec::new()),
        meter,
        meter_row,
        busy: RefCell::new(None),
        status,
    });
    fill(&state);
    // The one strong reference to the section: handlers hold a `Weak`, so
    // without it every button does nothing. Released on the row's destroy,
    // because the section holds the row back.
    let held = RefCell::new(Some(state));
    row.connect_destroy(move |_| drop(held.take()));
    row
}

/// Where a build list says what went wrong.
pub(crate) fn status_row() -> adw::ActionRow {
    // Errors land here, with addresses and paths in them.
    adw::ActionRow::builder().visible(false).use_markup(false).build()
}

fn add(state: &Rc<Section>, widget: &impl IsA<gtk::Widget>) {
    state.row.add_row(widget);
    state.rows.borrow_mut().push(widget.clone().upcast());
}

fn show_status(state: &Section, title: &str, detail: &str) {
    state.status.set_title(title);
    state.status.set_subtitle(detail);
    state.status.set_visible(true);
}

/// Rebuilt from disk every time rather than patched, as the Android rows are.
fn fill(state: &Rc<Section>) {
    for widget in state.rows.borrow_mut().drain(..) {
        state.row.remove(&widget);
    }
    let weak = Rc::downgrade(state);
    let builds = state.runtime.builds();
    let kept = match builds.len() {
        0 => tr("No builds kept yet"),
        n => filled(&trn("{n} build kept", "{n} builds kept", n as u64), &[("n", &n)]),
    };
    state.row.set_subtitle(&match state.runtime.version() {
        Some(version) => format!("{version} · {kept}"),
        None => kept,
    });

    if let Some(latest) = state.runtime.latest() {
        let follow =
            adw::ActionRow::builder().title(tr("Latest")).subtitle(latest).activatable(!builds.is_empty()).build();
        follow.add_prefix(&tick(builds.iter().any(|b| b.active)));
        let play = icon_button("media-playback-start-symbolic", &tr("Use Latest and launch"));
        play.set_sensitive(!builds.is_empty());
        follow.add_suffix(&play);
        connect_use(&follow, &play, None, &weak);
        add(state, &follow);
    }

    if let Some(line) = state.runtime.runtime_line() {
        add(state, &runtime_row(state, &weak, &line));
    }

    if builds.is_empty() {
        let row =
            adw::ActionRow::builder().title(tr("No builds kept yet")).subtitle(state.runtime.empty_hint()).build();
        add(state, &row);
    }

    for build in &builds {
        let row = adw::ActionRow::builder().title(build.title.as_str()).subtitle(build.subtitle.as_str()).build();
        row.add_prefix(&tick(build.active));
        let play = icon_button("media-playback-start-symbolic", &tr("Use this build and launch"));
        play.set_sensitive(build.playable);
        row.add_suffix(&play);
        let remove = icon_button("user-trash-symbolic", &tr("Remove this build"));
        if let Err(why) = &build.removable {
            remove.set_sensitive(false);
            remove.set_tooltip_text(Some(why));
        }
        let (id, weak_remove) = (build.id.clone(), weak.clone());
        remove.connect_clicked(move |_| {
            let Some(state) = weak_remove.upgrade() else { return };
            match state.runtime.remove(&id) {
                Ok(()) => glib_idle(&state),
                Err(e) => {
                    tracing::warn!(target: "update", "build {id} was not removed: {e}");
                    show_status(&state, &tr("The build was not removed"), &e)
                }
            }
        });
        row.add_suffix(&remove);
        if build.playable {
            row.set_activatable(true);
            connect_use(&row, &play, Some(build.id.clone()), &weak);
        }
        add(state, &row);
    }

    if let Some(title) = state.runtime.download_title() {
        let download = adw::ActionRow::builder().title(title).activatable(true).build();
        let running = state.busy.borrow().clone();
        let button = download_button(&tr("Download this build"), running.clone(), false);
        if running.is_none() {
            let weak_download = weak.clone();
            button.connect_clicked(move |_| {
                if let Some(state) = weak_download.upgrade() {
                    start(&state);
                }
            });
        }
        download.add_suffix(&button);
        if running.is_none() {
            let weak_row = weak.clone();
            download.connect_activated(move |_| {
                if let Some(state) = weak_row.upgrade() {
                    start(&state);
                }
            });
        }
        add(state, &download);
        add(state, &state.meter_row);
    }
    if let Some(title) = state.runtime.acquire_title() {
        let row = adw::ActionRow::builder().title(title).activatable(true).build();
        let button = gtk::Button::builder()
            .label(tr("Start"))
            .valign(gtk::Align::Center)
            .css_classes(["suggested-action"])
            .build();
        row.add_suffix(&button);
        row.set_activatable_widget(Some(&button));
        let weak_acquire = weak.clone();
        button.connect_clicked(move |button| {
            let Some(state) = weak_acquire.upgrade() else { return };
            let Some(dialog) =
                button.ancestor(adw::PreferencesDialog::static_type()).and_downcast::<adw::PreferencesDialog>()
            else {
                show_status(
                    &state,
                    &tr("Could not start the import"),
                    &tr("This row is not inside the Settings window."),
                );
                return;
            };
            let again = Rc::downgrade(&state);
            state.runtime.acquire(
                &dialog,
                Rc::new(move || {
                    if let Some(state) = again.upgrade() {
                        glib_idle(&state);
                    }
                }),
            );
        });
        add(state, &row);
    }
    add(state, &state.status);
}

/// The runtime's own version, whether a newer release is waiting, and the two
/// ways to act on that: ask again, and install it.
fn runtime_row(state: &Rc<Section>, weak: &std::rc::Weak<Section>, line: &str) -> adw::ActionRow {
    let title = state.runtime.title();
    let pending = crate::runtime_update::pending(&title);
    let row = adw::ActionRow::builder().title(tr("Runtime")).build();
    row.set_subtitle(&match &pending {
        Some(v) => format!("{line}\n{}", filled(&tr("Update available: {version}"), &[("version", v)])),
        None => line.to_string(),
    });
    let busy = state.busy.borrow().is_some();
    if let Some(check) = state.runtime.check_update() {
        let button = gtk::Button::builder()
            .label(tr("Check"))
            .valign(gtk::Align::Center)
            .css_classes(["flat"])
            .sensitive(!busy)
            .build();
        let (weak, check) = (weak.clone(), RefCell::new(Some(check)));
        button.connect_clicked(move |button| {
            let Some(state) = weak.upgrade() else { return };
            // One question at a time; the row is rebuilt when the answer lands.
            let Some(check) = check.borrow_mut().take() else { return };
            button.set_sensitive(false);
            button.set_label(&tr("Checking…"));
            let title = state.runtime.title();
            let weak = Rc::downgrade(&state);
            crate::worker::on_worker(check, move |found| {
                let Some(state) = weak.upgrade() else { return };
                match found {
                    Ok(version) => {
                        // Said out loud: a check that finds nothing changed no
                        // row, and a button that gives no answer looks broken.
                        if version.is_none() {
                            let none = filled(&tr("No newer {name} was found."), &[("name", &title)]);
                            show_status(&state, &tr("You're up to date"), &none);
                        } else {
                            state.status.set_visible(false);
                        }
                        crate::runtime_update::set_pending(&title, version);
                    }
                    Err(why) => {
                        tracing::warn!(target: "update", "{title}: the update check failed: {why}");
                        show_status(&state, &tr("The update check failed"), &why)
                    }
                }
                glib_idle(&state);
            });
        });
        row.add_suffix(&button);
    }
    if pending.is_some()
        && !busy
        && let Some(job) = state.runtime.update_job()
    {
        let button = gtk::Button::builder()
            .label(tr("Update"))
            .valign(gtk::Align::Center)
            .css_classes(["suggested-action"])
            .build();
        let (weak, job) = (weak.clone(), RefCell::new(Some(job)));
        button.connect_clicked(move |_| {
            if let (Some(state), Some(job)) = (weak.upgrade(), job.borrow_mut().take()) {
                start_job(&state, job, true);
            }
        });
        row.add_suffix(&button);
    }
    row
}

/// Later, not now: the handler that asked runs inside a signal on a widget the
/// repopulate removes.
fn glib_idle(state: &Rc<Section>) {
    let weak = Rc::downgrade(state);
    libadwaita::glib::idle_add_local_once(move || {
        if let Some(state) = weak.upgrade() {
            fill(&state);
        }
    });
}

/// Clicking a row makes it what Play runs; play does that and then launches.
fn connect_use(row: &adw::ActionRow, play: &gtk::Button, build: Option<String>, weak: &std::rc::Weak<Section>) {
    let choose = {
        let (build, weak) = (build.clone(), weak.clone());
        Rc::new(move || -> bool {
            let Some(state) = weak.upgrade() else { return false };
            match state.runtime.choose(build.as_deref()) {
                Ok(()) => {
                    glib_idle(&state);
                    true
                }
                Err(e) => {
                    tracing::warn!(target: "settings", "could not save the runtime version choice: {e}");
                    show_status(&state, &tr("The choice was not saved"), &e);
                    false
                }
            }
        })
    };
    let on_row = choose.clone();
    row.connect_activated(move |_| {
        on_row();
    });
    play.connect_clicked(move |button| {
        // Taken before the dialog closes: afterwards this button is no longer
        // inside the launcher window and `win.launch` cannot be found from it.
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

fn start(state: &Rc<Section>) {
    start_job(state, state.runtime.download_job(), false);
}

/// Runs `job` with the section's meter. `runtime_update` is a runtime's own
/// release rather than a build: it reports in its own words and clears the
/// pending update when it lands.
fn start_job(state: &Rc<Section>, job: DownloadJob, runtime_update: bool) {
    tracing::debug!(target: "update", "download started for {}", state.runtime.title());
    let cancel = Arc::new(Cancel::new());
    *state.busy.borrow_mut() = Some(cancel.clone());
    state.meter_row.set_visible(true);
    state.meter.start();
    // Later, not now: this runs inside the click on a button `fill` removes.
    glib_idle(state);

    let title = state.runtime.title();
    let (meter, finished, weak) = (state.meter.clone(), state.meter.clone(), Rc::downgrade(state));
    crate::worker::on_worker_reporting(
        move |report: &dyn Fn(Progress)| job(report, &cancel),
        move |step| meter.step(&step),
        move |outcome: Result<String, String>| {
            match outcome {
                Ok(id) if runtime_update => {
                    crate::runtime_update::set_pending(&title, None);
                    finished.finish_with(&id)
                }
                Ok(id) => finished.finish(&id),
                // A stop is not a failure. The macOS fetch words it "download failed: Download stopped."
                Err(why) if why.ends_with(&cordial_update::Unreachable::Cancelled.to_string()) => finished.stopped(),
                Err(why) => finished.failed(&why),
            }
            if let Some(state) = weak.upgrade() {
                *state.busy.borrow_mut() = None;
                fill(&state);
            }
        },
    );
}

/// Cordial (rosemary): Roblox's macOS client run by Rosemary (ADR-066). Roblox
/// serves only its current Player, so rolling back means keeping what was
/// fetched; Play runs the pinned build, else the newest.
struct Rosemary {
    config: Rc<RefCell<ShellConfig>>,
    config_path: PathBuf,
}

/// Save the settings with `edit` made to them. If they cannot be saved they stay as
/// they were here too, since the row says that the choice was not made.
fn change(
    config: &RefCell<ShellConfig>,
    path: &std::path::Path,
    edit: impl FnOnce(&mut ShellConfig),
) -> Result<(), String> {
    let mut changed = config.borrow().clone();
    edit(&mut changed);
    crate::shell_config::save(path, &changed).map_err(|e| e.to_string())?;
    config.replace(changed);
    Ok(())
}

impl Runtime for Rosemary {
    fn title(&self) -> String {
        "Rosemary".into()
    }

    /// Rosemary's own: Roblox's macOS builds are known by an upload's hash.
    fn version(&self) -> Option<String> {
        let version = || cordial_update::rosemary::current_version(&cordial_update::rosemary::root());
        managed_rosemary().then(version).flatten().map(|v| filled(&tr("Version {version}"), &[("version", &v)]))
    }

    fn detected(&self) -> bool {
        crate::launch::rosemary_launchable()
    }

    fn builds(&self) -> Vec<Build> {
        let root = cordial_update::store::macos_root();
        let kept = cordial_update::mac::install::kept(&root);
        let (pinned, playing) = {
            let c = self.config.borrow();
            (c.rosemary_build.clone(), c.game_runtime.as_deref() == Some("rosemary"))
        };
        let used = cordial_update::mac::install::playable(&root, pinned.as_deref());
        let newest = kept.last().cloned();
        kept.iter()
            .rev()
            .map(|upload| {
                let is_used = used.as_ref() == Some(upload);
                let subtitle =
                    match (is_used, pinned.as_deref() == Some(upload.as_str()), newest.as_ref() == Some(upload)) {
                        (true, true, _) => noop("Pinned · used when you press Play with Rosemary"),
                        (true, false, _) => noop("Latest · used when you press Play with Rosemary"),
                        (false, _, true) => noop("Newest kept. Not used while another build is pinned."),
                        _ => noop("Kept. Use it to pin Play to this build."),
                    };
                Build {
                    id: upload.clone(),
                    title: format!("Roblox macOS {upload}"),
                    subtitle: tr(subtitle),
                    active: is_used && playing,
                    playable: true,
                    removable: Ok(()),
                }
            })
            .collect()
    }

    fn latest(&self) -> Option<String> {
        let root = cordial_update::store::macos_root();
        Some(match cordial_update::mac::install::kept(&root).last() {
            Some(upload) if crate::runtime_update::pending(MACOS_ROBLOX).is_some() => {
                let text = tr("Roblox macOS {version}. A newer build is available: use Download a build below.");
                filled(&text, &[("version", upload)])
            }
            Some(upload) => {
                filled(&tr("Roblox macOS {version}, and newer builds as they are downloaded"), &[("version", upload)])
            }
            None => tr("The newest build Cordial has, and newer builds as they are downloaded"),
        })
    }

    fn empty_hint(&self) -> String {
        tr("Cordial keeps a build here once you download one with the row below. Roblox only serves its current macOS build.")
    }

    fn choose(&self, build: Option<&str>) -> Result<(), String> {
        if let Some(id) = build {
            let root = cordial_update::store::macos_root();
            if cordial_update::mac::install::installed_app(&root, id).is_none() {
                return Err("that build is no longer kept".into());
            }
        }
        change(&self.config, &self.config_path, |config| {
            config.rosemary_build = build.map(str::to_string);
            config.game_runtime = Some("rosemary".into());
        })
    }

    fn remove(&self, id: &str) -> Result<(), String> {
        let root = cordial_update::store::macos_root();
        cordial_update::mac::install::remove(&root, id).map_err(|e| e.to_string())?;
        // A pin to a build that is gone would silently mean Latest; say so by
        // clearing it.
        if self.config.borrow().rosemary_build.as_deref() != Some(id) {
            return Ok(());
        }
        change(&self.config, &self.config_path, |config| config.rosemary_build = None)
    }

    fn download_title(&self) -> Option<String> {
        Some(tr("Download a build…"))
    }

    fn download_job(&self) -> DownloadJob {
        rosemary_download_job()
    }

    fn runtime_line(&self) -> Option<String> {
        let root = cordial_update::rosemary::root();
        Some(match (cordial_update::rosemary::current_version(&root), cordial_update::rosemary::present_now()) {
            (Some(v), _) => format!("Rosemary {v}"),
            (None, Some(_)) => tr("A Rosemary from CORDIAL_ROSEMARY or PATH. Cordial does not update it."),
            (None, None) => return None,
        })
    }

    fn check_update(&self) -> Option<UpdateCheck> {
        // Only the copy Cordial manages, and only when no other Rosemary is
        // named: that one is what runs, so updating this one would change nothing.
        managed_rosemary().then(|| Box::new(cordial_update::rosemary::check_live) as UpdateCheck)
    }

    fn update_job(&self) -> Option<DownloadJob> {
        managed_rosemary().then(|| {
            Box::new(|report: &dyn Fn(Progress), cancel: &Cancel| {
                cordial_update::rosemary::install_update_live(cancel, &mut |p| report(p))
                    .map(|got| format!("Updated to Rosemary {}. The previous version is kept.", got.version))
            }) as DownloadJob
        })
    }
}

/// Whether the Rosemary Play runs is the one Cordial installed and may update.
fn managed_rosemary() -> bool {
    let root = cordial_update::rosemary::root();
    cordial_update::rosemary::current_version(&root).is_some()
        && cordial_update::rosemary::present_now().as_deref()
            == cordial_update::rosemary::current_appimage(&root).as_deref()
}

/// The macOS build download, shared by the Version page and the first-run
/// screen that Play shows when nothing is kept.
pub fn rosemary_download_job() -> DownloadJob {
    Box::new(|report, cancel| {
        // Rosemary first, only when there is none to use: one on PATH or in
        // CORDIAL_ROSEMARY is the user's choice (ADR-068). Failure stops the
        // job.
        if cordial_update::rosemary::present_now().is_none() && cordial_update::rosemary::fetchable() {
            let got = cordial_update::rosemary::ensure_live(cancel, &mut |p| report(p))?;
            tracing::info!(target: "update", "{}", got.summary());
        }
        // A managed copy that is already installed is not touched here: updating
        // it follows the update settings and has its own row.
        report(Progress::Asking { provider: "roblox" });
        let version = cordial_update::mac::latest_player().map_err(|e| e.to_string())?;
        let root = cordial_update::store::macos_root();
        cordial_update::mac::install::install_player(&root, &version, cancel, &mut |done, total| {
            report(Progress::Fetching { file: "RobloxPlayer.zip".into(), done, total })
        })
        .map_err(|e| e.to_string())
        .map(|installed| {
            pretranslate_shaders(&installed.app);
            crate::runtime_update::set_pending(MACOS_ROBLOX, None);
            installed.upload
        })
    })
}

/// Translate the build's Metal shaders now rather than mid-game. Never fails
/// the install: they are translated at use otherwise, as with a Rosemary
/// lacking the command (0.5.31).
fn pretranslate_shaders(app: &std::path::Path) {
    use cordial_update::mac::shaders;
    if !shaders::enabled() {
        return;
    }
    let Some(rosemary) = cordial_update::rosemary::present_now() else {
        return;
    };
    match shaders::pretranslate(&rosemary, app) {
        Ok(summary) => tracing::debug!(target: "update", "shaders translated ahead: {summary}"),
        Err(why) => tracing::info!(target: "update", "shaders not translated ahead, the first game will do it: {why}"),
    }
}

/// Cordial (android VR): the Meta Quest build under the translator in an OpenXR
/// session (ADR-053). A runtime like the others, so choosing it makes Play
/// start VR. Its builds are imports from the headset, as Roblox serves the
/// Quest build only to a Quest.
struct AndroidVr {
    config: Rc<RefCell<ShellConfig>>,
    config_path: PathBuf,
}

/// The `game_runtime` value that makes Play start the Quest build.
pub const ANDROID_VR_ID: &str = "android-vr";

impl Runtime for AndroidVr {
    fn title(&self) -> String {
        "Android VR".into()
    }

    fn version(&self) -> Option<String> {
        cordial_update::quest::current().map(|e| format!("Roblox Quest {}", e.version))
    }

    fn detected(&self) -> bool {
        cordial_shell::vr::HOST_SUPPORTED
    }

    fn builds(&self) -> Vec<Build> {
        let playing = self.config.borrow().game_runtime.as_deref() == Some(ANDROID_VR_ID);
        let kept = cordial_update::quest::list_in(&cordial_update::quest::root());
        let newest = kept.iter().find(|e| e.complete).map(|e| e.version.clone());
        kept.iter()
            .map(|entry| {
                let is_newest = newest.as_deref() == Some(entry.version.as_str());
                Build {
                    id: entry.version.clone(),
                    title: format!("Roblox Quest {}", entry.version),
                    subtitle: if !entry.complete {
                        tr("Incomplete: the APK is missing, so Play cannot run it.")
                    } else if is_newest {
                        tr("Newest · used when you press Play with Android VR")
                    } else {
                        tr("Kept. Play runs the newest build, so this one is not used.")
                    },
                    active: is_newest && playing,
                    playable: false,
                    removable: Ok(()),
                }
            })
            .collect()
    }

    fn latest(&self) -> Option<String> {
        Some(match cordial_update::quest::current() {
            Some(e) => filled(&tr("Roblox Quest {version}, and the build you import next"), &[("version", &e.version)]),
            None => tr("The newest Quest build you have imported"),
        })
    }

    fn empty_hint(&self) -> String {
        tr("Roblox does not serve the Quest build to a computer. Copy it off your own headset with the row below.")
    }

    fn choose(&self, build: Option<&str>) -> Result<(), String> {
        if build.is_some() {
            return Err("Play runs the newest build".into());
        }
        change(&self.config, &self.config_path, |config| config.game_runtime = Some(ANDROID_VR_ID.into()))
    }

    fn remove(&self, id: &str) -> Result<(), String> {
        cordial_update::store::remove_in(&cordial_update::quest::root(), id, &[])
    }

    fn download_title(&self) -> Option<String> {
        None
    }

    fn download_job(&self) -> DownloadJob {
        Box::new(|_, _| Err("The Quest build cannot be downloaded; import it from your headset.".into()))
    }

    fn acquire_title(&self) -> Option<String> {
        Some(tr("Get the Quest build from your headset"))
    }

    fn acquire(&self, dialog: &adw::PreferencesDialog, done: Rc<dyn Fn()>) {
        crate::quest_wizard::open(dialog, Rc::new(move |_version: String| done()));
    }
}

#[cfg(test)]
mod tests {
    use super::macos_build_followed;

    #[test]
    fn macos_roblox_is_only_updated_for_someone_who_plays_the_newest_kept_build() {
        let root = std::env::temp_dir().join(format!("cordial-mac-followed-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(macos_build_followed(true, None, &root), None, "the first download is Play's");
        let build = "version-0123456789abcdef";
        std::fs::create_dir_all(root.join(build).join("RobloxPlayer.app/Contents/MacOS")).unwrap();
        std::fs::write(root.join(build).join("RobloxPlayer.app/Contents/MacOS/RobloxPlayer"), b"x").unwrap();
        std::fs::write(root.join(build).join("verified"), b"").unwrap();
        assert_eq!(macos_build_followed(true, None, &root).as_deref(), Some(build));
        assert_eq!(macos_build_followed(true, Some("version-ff"), &root).as_deref(), Some(build), "a pin that is gone");
        assert_eq!(macos_build_followed(true, Some(build), &root), None, "pinned");
        assert_eq!(macos_build_followed(false, None, &root), None, "another runtime is played");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    #[ignore = "needs a display; run alone with --ignored"]
    fn why_a_build_action_failed_is_shown_as_written() {
        use super::status_row;
        use libadwaita as adw;
        use libadwaita::prelude::*;
        adw::init().unwrap();
        let row = status_row();
        let why = "could not reach https://x.invalid/releases?page=1&per_page=1";
        row.set_subtitle(why);
        assert!(crate::shows(&row, why));
    }
}
