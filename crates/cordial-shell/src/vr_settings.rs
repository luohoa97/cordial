//! Settings → VR: Play in VR, the Quest build and the OpenXR runtime.
//!
//! The launcher carries only the Roblox button, so this page is where VR is
//! started from (ADR-053, decision 7). Below the button, two groups for the two
//! things "Play in VR" needs that a user supplies. The Quest build comes from the user's own headset -- Cordial
//! ships no Roblox code and downloads no Quest build from anywhere -- either
//! as an APK file they already have or pulled over `adb`. The runtime is
//! chosen here and handed to one launch at a time; the system's active runtime
//! is read and never written.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;

use crate::settings::{choose_file, persist};
use crate::shell_config::ShellConfig;
use cordial_shell::vr;
use cordial_update::quest;

pub fn build_vr_page(
    dialog: &adw::PreferencesDialog,
    parent: &gtk::Window,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("VR")
        .name("vr")
        .icon_name("view-dual-symbolic")
        .description(
            "Play in VR runs Roblox's Meta Quest build on this computer and shows it in your headset \
             through an OpenXR runtime such as WiVRn. Text entry, haptics and leaving a game are not \
             finished yet; use an alt account.",
        )
        .build();
    let (play, refresh_play) = build_play_group(dialog, parent, config.clone());
    page.add(&play);
    page.add(&build_quest_group(dialog, parent, refresh_play.clone()));
    let (runtime_group, fill_runtimes) = build_runtime_group(parent, config.clone(), config_path, refresh_play.clone());
    page.add(&runtime_group);

    // **The machine scan runs on a worker, not while Settings is built.** It
    // asks `flatpak info` where WiVRn lives, a subprocess that takes anywhere
    // from nothing to seconds, and it ran on the GTK thread every time the
    // dialog was built, so opening Settings hung for as long as Flatpak took.
    // Nothing on this page may look at `Places` before this has answered: the
    // answer is cached per process, and a GTK-thread call that arrived first
    // would block on that cache while the worker was still filling it.
    let setting = config.borrow().vr_openxr_runtime.clone();
    crate::updater::on_worker_reporting(
        move |_: &dyn Fn(())| {
            let places = vr::Places::of_this_machine();
            choices(setting.as_deref(), &places)
        },
        |_| {},
        move |options| {
            fill_runtimes(options);
            refresh_play();
        },
    );
    page
}

/// "Play in VR", with the reason under it when it cannot start.
///
/// A row with the sentence on screen rather than a bare insensitive button,
/// because an unavailable control that cannot say why is the failure
/// `settings::detail` exists to avoid. The returned closure re-reads the
/// Quest build, the runtime and WiVRn's server; the other groups call it after
/// they change one of those, so the button never describes a page that has
/// since moved on.
fn build_play_group(
    dialog: &adw::PreferencesDialog,
    parent: &gtk::Window,
    config: Rc<RefCell<ShellConfig>>,
) -> (adw::PreferencesGroup, Rc<dyn Fn()>) {
    let group = adw::PreferencesGroup::new();
    let row = adw::ActionRow::builder()
        .title("Play in VR")
        .use_markup(false)
        .build();
    let button = gtk::Button::builder()
        .label("Play in VR")
        .valign(gtk::Align::Center)
        .css_classes(["suggested-action"])
        .build();
    row.add_suffix(&button);
    group.add(&row);

    {
        let dialog = dialog.clone();
        let parent = parent.clone();
        button.connect_clicked(move |_| {
            // Closed first: the launch reports its failures as toasts and
            // alerts on the main window, which a Settings dialog would cover.
            // The same action the launcher button called, so there is still
            // one launch path (`win.launch-vr`).
            dialog.close();
            let _ = parent.activate_action("win.launch-vr", None);
        });
    }

    // With a Quest build the readiness scan has to wait for the page's worker
    // (see `build_vr_page`); the row says so meanwhile rather than blocking.
    let waiting_for_scan = quest::current().is_some();
    if waiting_for_scan {
        button.set_sensitive(false);
        row.set_subtitle("Checking this computer for an OpenXR runtime…");
    }
    let refresh: Rc<dyn Fn()> = Rc::new(move || {
        // Without a Quest build nothing else can make the button usable, so a
        // machine that has never been set up for VR stops here: no scan for
        // OpenXR runtimes and no `flatpak info` subprocess on the GTK thread.
        if quest::current().is_none() {
            button.set_sensitive(false);
            // Not `vr::NO_QUEST_BUILD`, which points at this very page.
            row.set_subtitle("Import the Quest build of Roblox from your headset first, below.");
            return;
        }
        let readiness = vr::Readiness::gather(config.borrow().vr_openxr_runtime.as_deref());
        let missing = readiness.missing();
        button.set_sensitive(missing.is_empty());
        row.set_subtitle(&match missing.first() {
            Some(first) => first.clone(),
            None => readiness.summary(),
        });
    });
    if !waiting_for_scan {
        refresh();
    }
    (group, refresh)
}

fn quest_status() -> String {
    match quest::current() {
        Some(e) => format!("Roblox {}, imported", e.version),
        None => "Not imported yet".into(),
    }
}

fn build_quest_group(
    dialog: &adw::PreferencesDialog,
    parent: &gtk::Window,
    refresh_play: Rc<dyn Fn()>,
) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("Quest build")
        .description(
            "The Roblox app from your own Quest. Cordial never downloads it; it checks that Roblox \
             signed it, then keeps it with the other Roblox builds.",
        )
        .build();

    let status = adw::ActionRow::builder()
        .title("Quest build")
        .subtitle(quest_status())
        .build();
    group.add(&status);

    // First and recommended: the steps that copy it off the headset, which is
    // where the user's own copy is.
    // The same steps update it. Roblox stops accepting an old build after it
    // updates, and the fix is always the same: update on the headset, copy
    // again. Said here because no signal for it reaches Cordial (ADR-053).
    let pull = adw::ActionRow::builder()
        .title("Get It from Your Quest")
        .subtitle(if quest::current().is_some() {
            "Also how to update it. When Roblox updates, an old version can stop being playable: \
             update Roblox on your Quest from the Meta Horizon Store, then copy it again here."
        } else {
            "Recommended. Copies Roblox off your headset over a USB cable, step by step."
        })
        .activatable(true)
        .build();
    let start = gtk::Button::builder()
        .label("Start")
        .valign(gtk::Align::Center)
        .css_classes(["suggested-action"])
        .build();
    pull.add_suffix(&start);
    pull.set_activatable_widget(Some(&start));
    group.add(&pull);
    {
        let dialog = dialog.clone();
        let status = status.clone();
        let refresh_play = refresh_play.clone();
        start.connect_clicked(move |_| {
            let status = status.clone();
            let refresh_play = refresh_play.clone();
            crate::quest_wizard::open(
                &dialog,
                Rc::new(move |version: String| {
                    status.set_subtitle(&format!("Roblox {version}, imported"));
                    refresh_play();
                }),
            );
        });
    }

    // The photograph seam (`window::open_on_start`): `vr-pull=<step>` in
    // `CORDIAL_SHELL_PRESENT` opens the steps at that one.
    if let Some(at) = std::env::var("CORDIAL_SHELL_PRESENT").ok().and_then(|v| {
        v.split(',')
            .find_map(|p| p.trim().strip_prefix("vr-pull=").map(str::to_string))
    }) {
        let dialog = dialog.clone();
        glib::timeout_add_local_once(std::time::Duration::from_millis(400), move || {
            crate::quest_wizard::open_at(&dialog, Rc::new(|_| {}), &at);
        });
    }

    let import = adw::ActionRow::builder()
        .title("I Have the APK File")
        .subtitle("A Quest build of Roblox you copied off your own headset yourself.")
        .build();
    let choose = gtk::Button::builder()
        .label("Choose…")
        .valign(gtk::Align::Center)
        .build();
    import.add_suffix(&choose);
    group.add(&import);
    {
        let parent = parent.clone();
        let status = status.clone();
        let refresh_play = refresh_play.clone();
        choose.connect_clicked(move |b| {
            let status = status.clone();
            let refresh_play = refresh_play.clone();
            let b = b.clone();
            choose_file(&parent, "Choose the Quest APK", false, move |path| {
                b.set_sensitive(false);
                status.set_subtitle("Checking Roblox's signature and filing the build…");
                let status = status.clone();
                let refresh_play = refresh_play.clone();
                let b = b.clone();
                // A 140 MB copy and a hash of a 110 MB engine: about a second,
                // and not on the main thread.
                crate::updater::on_worker_reporting(
                    move |_: &dyn Fn(())| {
                        quest::import(
                            &path,
                            &quest::root(),
                            &cordial_update::apk_signature::pinned_quest(),
                        )
                        .map_err(|e| e.to_string())
                    },
                    |_| {},
                    move |result| {
                        b.set_sensitive(true);
                        status.set_subtitle(&match result {
                            Ok(version) => format!("Roblox {version}, imported"),
                            Err(why) => format!("{}\n{why}", quest_status()),
                        });
                        refresh_play();
                    },
                );
            });
        });
    }
    group
}

/// The runtime choices, in combo order: the system's, each detected runtime,
/// and a manifest the user picked if it is not one of those.
fn choices(setting: Option<&str>, places: &vr::Places) -> Vec<(String, Option<String>)> {
    let system = match vr::system_active(places) {
        Some(r) => format!("System default ({})", r.name),
        None => "System default (none active)".into(),
    };
    let mut out = vec![(system, None)];
    for r in vr::detect(places) {
        out.push((format!("{} — {}", r.name, r.manifest.display()), Some(r.id)));
    }
    if let Some(path) = setting.filter(|s| s.starts_with('/')) {
        if !out.iter().any(|(_, id)| id.as_deref() == Some(path)) {
            out.push((
                format!("{} — {path}", vr::manifest_name(std::path::Path::new(path))),
                Some(path.to_string()),
            ));
        }
    }
    out
}

/// Combo labels with the runtime id each one stores.
type RuntimeChoices = Vec<(String, Option<String>)>;

fn build_runtime_group(
    parent: &gtk::Window,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
    refresh_play: Rc<dyn Fn()>,
) -> (adw::PreferencesGroup, Box<dyn Fn(RuntimeChoices)>) {
    let group = adw::PreferencesGroup::builder()
        .title("OpenXR runtime")
        .description(
            "Given to the game for each launch only. Cordial never changes which runtime your \
             computer uses for everything else.",
        )
        .build();
    let setting = config.borrow().vr_openxr_runtime.clone();
    // Filled by `build_vr_page` once its worker has scanned the machine; the
    // combo is inert until then so nothing can be chosen from a list that is
    // not there yet.
    let combo = adw::ComboRow::builder()
        .title("Runtime")
        .model(&gtk::StringList::new(&["Looking for OpenXR runtimes…"]))
        .sensitive(false)
        .build();
    group.add(&combo);

    let server = adw::ActionRow::builder().title("WiVRn server").build();
    group.add(&server);
    // What the chosen runtime needs, said on the rows themselves: a runtime
    // whose library is gone on the combo, WiVRn's server on its own row.
    let show_status = {
        let server = server.clone();
        let combo = combo.clone();
        let config = config.clone();
        Rc::new(move || {
            let places = vr::Places::of_this_machine();
            let readiness = vr::Readiness::gather_in(
                config.borrow().vr_openxr_runtime.as_deref(),
                &places,
                None,
                vr::wivrn_server_running,
            );
            combo.set_subtitle(match &readiness.runtime {
                vr::Chosen::Missing(why) => why,
                _ => "",
            });
            server.set_visible(readiness.wivrn_server.is_some());
            server.set_subtitle(&match readiness.wivrn_server {
                Some(true) => "Running".to_string(),
                _ => format!(
                    "Not running. Start WiVRn, or run: {}",
                    vr::wivrn_start_command(&places)
                ),
            });
        })
    };
    server.set_visible(false);

    // Shared with the picker below, which rebuilds the list: the handler must
    // read the ids of the model it is looking at, not the one it was built with.
    let ids: Rc<RefCell<Vec<Option<String>>>> = Rc::new(RefCell::new(Vec::new()));
    // Set while the list is being swapped in. Filling selects a row, and that
    // is not the user choosing it: a saved runtime that has since gone would
    // otherwise be written back as "system default" by the fill itself.
    let filling = Rc::new(std::cell::Cell::new(true));
    {
        let config = config.clone();
        let config_path = config_path.clone();
        let ids = ids.clone();
        let show_status = show_status.clone();
        let refresh_play = refresh_play.clone();
        let filling = filling.clone();
        combo.connect_selected_notify(move |row| {
            if filling.get() {
                return;
            }
            let id = ids.borrow().get(row.selected() as usize).cloned().flatten();
            config.borrow_mut().vr_openxr_runtime = id;
            persist(&config, &config_path);
            show_status();
            refresh_play();
        });
    }

    let other = adw::ActionRow::builder()
        .title("Another runtime")
        .subtitle("Choose an OpenXR runtime manifest (.json) that is not listed above.")
        .sensitive(false)
        .build();
    let fill = {
        let (combo, other) = (combo.clone(), other.clone());
        let (ids, show_status) = (ids.clone(), show_status.clone());
        move |options: RuntimeChoices| {
            filling.set(true);
            *ids.borrow_mut() = options.iter().map(|(_, id)| id.clone()).collect();
            let labels: Vec<&str> = options.iter().map(|(l, _)| l.as_str()).collect();
            combo.set_model(Some(&gtk::StringList::new(&labels)));
            let selected = options.iter().position(|(_, id)| id.as_deref() == setting.as_deref()).unwrap_or(0);
            combo.set_selected(selected as u32);
            combo.set_sensitive(true);
            other.set_sensitive(true);
            filling.set(false);
            show_status();
        }
    };

    let choose = gtk::Button::builder()
        .label("Choose…")
        .valign(gtk::Align::Center)
        .build();
    other.add_suffix(&choose);
    group.add(&other);
    {
        let parent = parent.clone();
        choose.connect_clicked(move |_| {
            let config = config.clone();
            let config_path = config_path.clone();
            let combo = combo.clone();
            let ids = ids.clone();
            let show_status = show_status.clone();
            let refresh_play = refresh_play.clone();
            choose_file(
                &parent,
                "Choose an OpenXR runtime manifest",
                false,
                move |path| {
                    let path = path.display().to_string();
                    // Rebuilt rather than patched: the list is short, and one
                    // construction site cannot disagree with itself. The ids go
                    // first, so the selection handler that `set_model` and
                    // `set_selected` fire reads the new list.
                    let options = choices(Some(&path), &vr::Places::of_this_machine());
                    *ids.borrow_mut() = options.iter().map(|(_, id)| id.clone()).collect();
                    let labels: Vec<&str> = options.iter().map(|(l, _)| l.as_str()).collect();
                    combo.set_model(Some(&gtk::StringList::new(&labels)));
                    let at = options
                        .iter()
                        .position(|(_, id)| id.as_deref() == Some(path.as_str()))
                        .unwrap_or(0);
                    combo.set_selected(at as u32);
                    // Written whatever the notifications did: `set_selected` to the
                    // index already selected fires nothing.
                    config.borrow_mut().vr_openxr_runtime = Some(path.clone());
                    persist(&config, &config_path);
                    show_status();
                    refresh_play();
                },
            );
        });
    }
    (group, Box::new(fill))
}
