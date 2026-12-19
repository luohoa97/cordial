//! The minimal settings fallback ADR-002 requires.
//!
//! Not the settings surface — the UI plugin owns that once it takes over at
//! T3. This exists purely for the recoverability argument ADR-002 makes: if
//! the UI plugin is broken (bad update, protocol mismatch after a Cordial
//! upgrade), the user still needs a way to see what is installed and turn
//! the offending one off, plus enough of Cordial's own appearance and
//! graphics preference to be usable, without a terminal.
//!
//! `AdwPreferencesDialog` with several `AdwPreferencesPage`s — Roblox, Updates,
//! Version, General, Plugins, FastFlags — each becomes its own tab/sidebar entry for free;
//! that is libadwaita's own page-switcher, not something built here. Appearance
//! used to be its own page; its two groups live inside General now, and
//! `build_preferences_window`'s own comment explains why.
//!
//! The Roblox page is newer than the argument above and is here for a different
//! reason: nothing in Cordial used to record where a Roblox build lived, so the
//! chooser had no target and the only way to run the client was a hand-typed
//! command line. That is configuration rather than a fallback, and it belongs
//! in the shell because the shell is what has to work when nothing else does.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;

use std::collections::BTreeSet;

use cordial_plugins::capability::Capability;
use cordial_plugins::consent;
use cordial_plugins::denials;
use cordial_plugins::enablement;
use cordial_plugins::grants;
use cordial_plugins::plugin_data;
use cordial_plugins::manifest::{self, Plugin};
use cordial_plugins::marketplace;
use cordial_plugins::registry::Entry;
use cordial_plugins::resolve;
use cordial_plugins::sign;
use cordial_plugins::source::LocalFileSource;
use cordial_plugins::unpack;

use crate::audio_devices;
use crate::install;
use crate::shell_config::{self, AppearanceScheme, AudioInput, AudioOutput, ShellConfig, ThrottleWhen};

/// What a plugin asks for, and what this profile has actually given it.
///
/// Both halves are read from disk every time the page is built. There used to be
/// a `DemoRegistry` here instead: three hand-written manifests, including one
/// claiming `assets.override` and one claiming `presence.set`, parsed against a
/// directory spelled `/nonexistent/demo-plugin-dir`. It rendered on a screen
/// whose entire job is telling somebody what has been granted what, on a machine
/// where `~/.local/share/cordial/plugins` is empty. ADR-003's default-deny means
/// nothing if the surface that displays it is fiction, and "this plugin may
/// change your assets and talk to Discord for you" is not a sentence to invent.
///
/// Three states, kept apart because somebody debugging a plugin that is doing
/// nothing has to be able to tell which one they are in.
///
/// *Enabled and granted something* is the one that runs. *Enabled and granted
/// nothing* also does not run, and collapsing it into "off" would hide the only
/// thing that would fix it — nobody has approved anything yet, which is where
/// ADR-003's default deny leaves every freshly installed plugin. *Disabled* does
/// not run whatever its grants say, and its grants are still shown, because they
/// are still there: turning something off does not cost the approvals.
/// **One line now, and it used to be three.** It listed "Requests:", then
/// "Granted:", then the state, on every row, so a page with four plugins on it
/// opened as twelve lines of protocol vocabulary before the user had touched
/// anything. The three things it must still never do are unchanged and are why
/// this is not simply the word "On": it must not describe an unapproved plugin
/// as switched off, it must not suggest that switching one off took its
/// approvals away, and it must never print a capability the plugin merely
/// asked for as though it had been allowed. The detail lives one click down,
/// in the expander, where a switch per capability says the same thing and can
/// act on it.
pub fn capability_summary(
    plugin: &Plugin,
    granted: Option<&BTreeSet<Capability>>,
    enabled: bool,
) -> String {
    let names = |set: &BTreeSet<Capability>| -> String {
        set.iter().copied().map(Capability::name).collect::<Vec<_>>().join(", ")
    };
    let empty = BTreeSet::new();
    let granted = granted.unwrap_or(&empty);
    let allowed: BTreeSet<Capability> =
        plugin.requested.iter().copied().filter(|c| granted.contains(c)).collect();
    let withheld: BTreeSet<Capability> =
        plugin.requested.iter().copied().filter(|c| !granted.contains(c)).collect();

    if !enabled {
        // Named separately from "Off" alone, because the fear this answers is
        // that turning something off quietly revoked what you had allowed it.
        return if allowed.is_empty() {
            "Off".to_string()
        } else {
            "Off. What you allowed it to do is kept.".to_string()
        };
    }
    if plugin.requested.is_empty() {
        return "On. It asks for no permissions.".to_string();
    }
    if allowed.is_empty() {
        // Says where to go, because the switches are inside the expander and
        // the row gives no sign of it. Reported as "the plugin doesnt work" by
        // somebody looking at a plugin that was installed, enabled, and had
        // simply never been granted anything -- which is ADR-003's default
        // deny working exactly as intended and reading as a broken plugin.
        return "On, but you have not allowed it to do anything yet. Open this row to choose."
            .to_string();
    }
    if withheld.is_empty() {
        format!("On. Allowed: {}.", names(&allowed))
    } else {
        format!("On. Allowed: {}. Not allowed: {}.", names(&allowed), names(&withheld))
    }
}

/// The two tiers, split, with the no-shadowing rule already applied.
///
/// Discovery is per-root and the rule between the roots lives here rather than
/// in `cordial-plugins`, because it is the settings window that has to *show*
/// the collision: `cordial_runtime::flags::collect` resolves the same conflict
/// by printing a line to a stdout nobody opening this window is reading. A user
/// whose plugin silently did not appear has no way to find out why, and "it is
/// not in the list" is indistinguishable from "it did not install".
///
/// Takes both roots rather than calling `manifest::plugin_root` and
/// `manifest::system_plugin_root` itself so this is testable on scratch
/// directories, with no display and no environment variables -- the same reason
/// `host_window.rs`'s `fit_within` is a pure function.
fn discover_tiers(system_root: &Path, user_root: &Path) -> (Vec<Plugin>, Vec<Plugin>, Vec<String>) {
    let system = manifest::discover(system_root);
    let claimed: BTreeSet<String> = system.iter().map(|p| p.manifest.id.clone()).collect();
    let mut user = Vec::new();
    let mut shadowed = Vec::new();
    for plugin in manifest::discover(user_root) {
        if claimed.contains(&plugin.manifest.id) {
            shadowed.push(plugin.manifest.id.clone());
        } else {
            user.push(plugin);
        }
    }
    (system, user, shadowed)
}

/// Which of the two directories a plugin was found in.
///
/// Only two things differ, and both are about the directory rather than the
/// plugin: a built-in one has no Remove button because its files are read-only
/// and not the user's to delete, and it cannot be replaced by a same-id user
/// directory. It can be switched off exactly like any other, which is the whole
/// reason enablement is a separate file from grants.
///
/// A third kind is a folder somebody is writing a plugin in, loaded from where
/// it lives (`unpacked_plugins`). It is listed with the installed ones and
/// marked, but it is not *in* either directory: nothing can be uninstalled from
/// an archive, there is no update, and "remove" means forgetting the folder.
#[derive(Clone, Copy, PartialEq)]
enum Tier {
    BuiltIn,
    User,
    Development,
}

/// "Appearance" — Cordial's own theme preference, independent of anything
/// else on the desktop. `AppearanceScheme::apply` is what makes this take
/// effect immediately; this function only wires the row to it and to disk.
/// Appearance's two groups, added to a page somebody else owns.
///
/// **This was its own tab and did not deserve one.** Reported as "why are there
/// so many tabs": Settings had seven, and two of them held two groups between
/// them. A preferences window is a place people arrive at knowing what they
/// want to change and leave again; a tab per group makes them hunt through
/// seven pages to find the one row they came for.
fn add_appearance_groups(page: &adw::PreferencesPage, config: Rc<RefCell<ShellConfig>>, config_path: Rc<PathBuf>) {
    // Cloned up front: the theme row's closure below takes ownership of both,
    // and the title bar row further down needs them too.
    let config_for_bar = config.clone();
    let config_path_for_bar = config_path.clone();

    // No group description. What used to be here explained that this is
    // Cordial's own preference rather than the desktop's, that System reads
    // `org.freedesktop.appearance` and updates live, that it falls back to dark
    // when nothing answers the portal, and that Light and Dark stay put
    // regardless. All of that is true and none of it is why anyone opened this
    // page: they came to change the theme. The one consequence a user can act
    // on -- that System tracks the desktop -- is on the row below, and the rest
    // is here, next to the code, which is where this project keeps its
    // reasoning.
    let group = adw::PreferencesGroup::builder().title("Theme").build();

    // Order has to match AppearanceScheme::index/from_index.
    let model = gtk::StringList::new(&["Light", "Dark", "System"]);
    let row = adw::ComboRow::builder()
        .title("Theme")
        .subtitle("System follows the desktop.")
        .model(&model)
        .selected(config.borrow().appearance.index())
        .build();

    row.connect_selected_notify(move |row| {
        let scheme = AppearanceScheme::from_index(row.selected());
        scheme.apply();
        config.borrow_mut().appearance = scheme;
        if let Err(e) = crate::shell_config::save(&config_path, &config.borrow()) {
            eprintln!("shell: could not save {}: {e}", config_path.display());
        }
    });

    group.add(&row);
    page.add(&group);

    // ---- which runtime Play starts (ADR-066) --------------------------------
    //
    // Listed only when Cordial (rosemary) can actually be launched: its runtime
    // next to the shell and a Rosemary on PATH or in CORDIAL_ROSEMARY. A row that
    // offered a runtime Play would then refuse is worse than no row. The stored
    // value is applied at the next Play, and anything unknown falls back to Android.
    if crate::launch::rosemary_launchable() || cordial_shell::vr::HOST_SUPPORTED {
        let runtime_group = adw::PreferencesGroup::builder().title("Runtime").build();
        // (stored value, label), in combo order. Android is stored as nothing.
        // A runtime is listed only when it can run here.
        let mut choices: Vec<(Option<&'static str>, &'static str)> = vec![(None, "Cordial (android)")];
        if crate::launch::rosemary_launchable() {
            choices.push((Some("rosemary"), "Cordial (rosemary, experimental)"));
        }
        if cordial_shell::vr::HOST_SUPPORTED {
            choices.push((Some(crate::runtime_versions::ANDROID_VR_ID), "Cordial (android VR)"));
        }
        let runtime_model = gtk::StringList::new(&choices.iter().map(|(_, label)| *label).collect::<Vec<_>>());
        let stored = config_for_bar.borrow().game_runtime.clone();
        let selected = choices.iter().position(|(value, _)| *value == stored.as_deref()).unwrap_or(0) as u32;
        // What Cordial (rosemary) does not do yet, said where the choice is made
        // rather than row by row: the runtime declares every live setting
        // unsupported (ADR-066), so a row left unlabelled would save a value
        // and change nothing, which is a stub that reports success.
        const APPLIES_NEXT_PLAY: &str = "Applies the next time you press Play.";
        const ROSEMARY_LIMITS: &str = "Experimental, and off unless you choose it. Applies the next time you press Play. Settings Cordial (rosemary) cannot use yet are greyed out below with the reason. MangoHUD, shaders, plugins and quit when you leave a game apply to it.";
        const VR_NOTE: &str = "Play starts Roblox's Quest build in an OpenXR session. Import the build on the Version page first. Text entry, haptics and leaving a game are not finished; use an alt account.";
        let subtitle_for = |value: Option<&str>| match value {
            Some("rosemary") => ROSEMARY_LIMITS,
            Some(_) => VR_NOTE,
            None => APPLIES_NEXT_PLAY,
        };
        let runtime_row = adw::ComboRow::builder()
            .title("Game runtime")
            .subtitle(subtitle_for(choices.get(selected as usize).and_then(|c| c.0)))
            .model(&runtime_model)
            .selected(selected)
            .build();
        runtime_row.set_subtitle_lines(6);
        {
            let config = config_for_bar.clone();
            let config_path = config_path_for_bar.clone();
            runtime_row.connect_selected_notify(move |row| {
                let value = choices.get(row.selected() as usize).and_then(|c| c.0);
                row.set_subtitle(subtitle_for(value));
                if let Some(dialog) = row.ancestor(adw::PreferencesDialog::static_type()) {
                    apply_runtime_support(&dialog, value);
                }
                config.borrow_mut().game_runtime = value.map(str::to_string);
                if let Err(e) = crate::shell_config::save(&config_path, &config.borrow()) {
                    eprintln!("shell: could not save the runtime choice: {e}");
                }
            });
        }
        runtime_group.add(&runtime_row);
        page.add(&runtime_group);
    }

    // ---- the game window's chrome ------------------------------------------
    //
    // Named choices avoid clipped controls from arbitrary pixel heights.
    // Hidden removes chrome without asking the compositor for fullscreen.
    let window_group = adw::PreferencesGroup::builder().title("Game window").build();
    // Order has to match TitleBar::index/from_index.
    let bar_model = gtk::StringList::new(crate::shell_config::TitleBar::LABELS);
    let bar_row = adw::ComboRow::builder()
        .title("Title bar")
        .model(&bar_model)
        .selected(config_for_bar.borrow().title_bar.index())
        .build();
    {
        let config = config_for_bar.clone();
        let config_path = config_path_for_bar.clone();
        bar_row.connect_selected_notify(move |row| {
            let choice = crate::shell_config::TitleBar::from_index(row.selected());
            config.borrow_mut().title_bar = choice;
            // Reported rather than swallowed, and the row is not put back:
            // unlike a switch, a combo that snapped back would hide which value
            // is actually stored. Saying so is the honest half.
            if let Err(e) = crate::shell_config::save(&config_path, &config.borrow()) {
                eprintln!("shell: could not save the title bar choice: {e}");
            }
        });
    }
    bar_row.set_subtitle("Hidden removes the title bar without fullscreen.");
    bar_row.add_suffix(&detail(
        "Hidden also removes the window controls. Use your desktop's window shortcuts to move or close the game.",
    ));
    window_group.add(&bar_row);
    page.add(&window_group);

}

/// Mark a row whose setting a running game does not pick up.
///
/// Live settings say nothing (ADR-044); a row that changes nothing until the
/// client restarts has to say so, or it is a control that appears to do nothing.
/// The key is checked against `live::CLASSIFICATION` so a row cannot claim to be
/// next-launch while the table says it is live, or the reverse.
fn next_launch(row: &impl IsA<adw::ActionRow>, key: &str) {
    debug_assert_eq!(
        crate::live::classify(key),
        Some(crate::live::Applies::NextLaunch),
        "{key} is not a next-launch setting"
    );
    let row = row.upcast_ref::<adw::ActionRow>();
    let base = row.subtitle().map(|s| s.to_string()).unwrap_or_default();
    row.set_subtitle(&if base.is_empty() {
        NEXT_LAUNCH.to_string()
    } else {
        format!("{base} {NEXT_LAUNCH}")
    });
    // A row limited to N lines is limited to N+1 now; without this the note is
    // the first thing ellipsised.
    let lines = row.subtitle_lines();
    if lines > 0 {
        row.set_subtitle_lines(lines + 1);
    }
}

const NEXT_LAUNCH: &str = "Applies at next launch.";

/// The small `i` button that carries what a row cannot afford to say in its
/// subtitle.
///
/// **Every long subtitle in this file was defensible on its own and the sum of
/// them was not.** Each one is commented "the half that would be misleading if
/// omitted", and each was right: the acceleration row really would be read
/// backwards without its second sentence, and the identity row really would
/// imply a frame-rate claim nothing here has measured. What none of them
/// accounted for is that a subtitle is a fixed number of lines. Four sentences
/// squeeze the row's own control into a corner, and past
/// `set_subtitle_lines` they are not even shown -- the MangoHUD row was
/// reported as five lines ending in an ellipsis, which is a paragraph nobody
/// can read attached to a switch nobody can see.
///
/// So the sentence that changes what you pick stays on the row, and the
/// sentence that explains it moves in here. Nothing is deleted: it is one
/// click away and it is legible when it arrives, which is more than it was.
///
/// **Only for a row that is sensitive.** GTK insensitivity propagates to
/// children and a child cannot opt out, so a detail button on a greyed-out row
/// is a control that cannot be pressed. Those rows -- MangoHUD with no layer
/// installed, the device picker with no PipeWire session -- keep their reason
/// in the subtitle, shortened instead of hidden.
fn detail(text: &str) -> gtk::MenuButton {
    let label = gtk::Label::builder()
        .label(text)
        .wrap(true)
        // Roughly the width of the popover GNOME's own help buttons produce.
        // Left-aligned rather than centred: this is prose, and centred prose
        // in a tooltip-sized box is harder to read than the same words in a
        // ragged-right block.
        .max_width_chars(40)
        .xalign(0.0)
        .margin_top(12)
        .margin_bottom(12)
        .margin_start(12)
        .margin_end(12)
        .build();
    let popover = gtk::Popover::builder().child(&label).build();
    gtk::MenuButton::builder()
        .icon_name("help-about-symbolic")
        .popover(&popover)
        .valign(gtk::Align::Center)
        // Flat, or every row grows a raised button and the page reads as a
        // toolbar. This is the styling GNOME's own inline help buttons use.
        .css_classes(["flat"])
        .tooltip_text("Details")
        .build()
}

/// Save, and say so on stderr rather than swallowing the error.
///
/// A settings window that accepts a choice and silently fails to keep it is the
/// worst of the three possible behaviours, because the user finds out one
/// launch later and blames the launch.
pub fn persist(config: &Rc<RefCell<ShellConfig>>, path: &Rc<PathBuf>) {
    if let Err(e) = shell_config::save(path, &config.borrow()) {
        eprintln!("shell: could not save {}: {e}", path.display());
    }
}

/// The two lines under "Roblox build": which build a profile on Latest runs, and
/// how it came to be in the store -- a fact read off the entry, not a guess.
///
/// `overridden` is `CORDIAL_APK`, which replaces the store for a run and is said
/// first because it changes what the rest of the line means.
fn build_subtitle(latest: Option<&cordial_update::store::Entry>, overridden: bool) -> String {
    let mut lines = Vec::new();
    if overridden {
        lines.push("CORDIAL_APK names the build for this run. The store is not used while it is set.".to_string());
    }
    match latest {
        Some(entry) => {
            lines.push(format!("Roblox {} runs on profiles set to Latest", entry.version));
            if let Some(p) = &entry.provenance {
                lines.push(p.label());
            }
        }
        None => lines.push("No build yet. Press Download Roblox.".to_string()),
    }
    lines.join("\n")
}

/// The build row: what Latest runs, how to get a newer one, and the two imports.
///
/// Returns the progress meter as well, for the caller to put in the group under
/// the row: it is a separate widget because a bar inside an `AdwActionRow`
/// fights the suffix buttons for the width.
///
/// **Recomputed by one closure, `refresh`**, which every action calls when it
/// ends. The row used to be built once and left, which was harmless while
/// nothing on this page could change what the build was. A download does, and a
/// row that went on saying "No build yet" beside a finished install is the
/// stale-label failure this crate keeps rediscovering.
///
/// A file or Sober's build is *imported* into the store, never followed
/// (ADR-054): verified like a download, copied, filed with where it came from,
/// and forgotten. **Import from Sober is offered only when Sober's directory
/// holds a build the store does not**, and nothing on the page says Cordial
/// depends on Sober.
pub(crate) fn build_build_row(
    window: &gtk::Window,
    on_changed: Rc<dyn Fn()>,
) -> (Vec<adw::ActionRow>, Rc<crate::download_progress::Meter>) {
    let row = adw::ActionRow::builder().title("Roblox build").build();
    row.set_subtitle_lines(4);

    // Three rows, not three buttons on one: a row's suffixes are not given the
    // width they ask for before its title and subtitle are, and with three
    // buttons beside them the build's own line wrapped to one word a row.
    let download = gtk::Button::with_label("Download Roblox");
    download.set_valign(gtk::Align::Center);
    row.add_suffix(&download);

    let file_row = adw::ActionRow::builder()
        .title("Import from a file")
        .subtitle("Copy an APK you already have into Cordial. It is checked like a download.")
        .build();
    file_row.set_subtitle_lines(3);
    let import_file = gtk::Button::with_label("Import…");
    import_file.set_valign(gtk::Align::Center);
    file_row.add_suffix(&import_file);

    let sober_row = adw::ActionRow::builder()
        .title("Import from Sober")
        .subtitle(
            "Sober has a Roblox build Cordial does not. Copying it does not change Sober's files, \
             and Cordial does not follow Sober's updates.",
        )
        .build();
    sober_row.set_subtitle_lines(3);
    let import_sober = gtk::Button::with_label("Import…");
    import_sober.set_valign(gtk::Align::Center);
    sober_row.add_suffix(&import_sober);

    let meter = crate::download_progress::Meter::new();
    meter.widget().set_margin_top(8);
    meter.widget().set_margin_bottom(8);
    meter.widget().set_margin_start(12);
    meter.widget().set_margin_end(12);

    let refresh: Rc<dyn Fn()> = {
        let (row, download, import_sober, import_file, sober_row) =
            (row.clone(), download.clone(), import_sober.clone(), import_file.clone(), sober_row.clone());
        Rc::new(move || {
            let entries = cordial_update::store::list();
            let latest = cordial_update::store::latest(&entries);
            // Escaped: the subtitle is Pango markup.
            row.set_subtitle(&glib::markup_escape_text(&build_subtitle(
                latest,
                install::override_apk().is_some(),
            )));
            let blocked = install::updates_blocked().is_some();
            download.set_sensitive(!blocked);
            import_file.set_sensitive(!blocked);
            sober_row.set_visible(cordial_update::provider::import::sober_offer(&entries).is_some());
            import_sober.set_sensitive(!blocked);
            // The list of what is kept changes when this row's answer does.
            on_changed();
        })
    };
    refresh();

    // One flag for every action on the row: they all write the store's one
    // install directory, and the second would be refused by its lock with a
    // sentence about "another Cordial".
    let busy: Rc<std::cell::Cell<bool>> = Rc::new(std::cell::Cell::new(false));

    // One handler, two meanings, decided by whether a download is running --
    // `Some` while it is, holding the token that stops it. Two handlers (one to
    // start, one connected later to cancel) both fire on the second press, and
    // the first of them starts another download.
    let running: Rc<RefCell<Option<Arc<cordial_update::provider::Cancel>>>> = Rc::new(RefCell::new(None));
    {
        let (meter, refresh, busy) = (meter.clone(), refresh.clone(), busy.clone());
        let (import_sober, import_file) = (import_sober.clone(), import_file.clone());
        download.connect_clicked(move |button| {
            if let Some(cancel) = running.borrow().as_ref() {
                cancel.stop();
                button.set_sensitive(false);
                button.set_label("Stopping...");
                return;
            }
            if busy.get() {
                return;
            }
            busy.set(true);
            let cancel = Arc::new(cordial_update::provider::Cancel::new());
            *running.borrow_mut() = Some(cancel.clone());
            meter.start();
            button.set_label("Cancel");
            import_sober.set_sensitive(false);
            import_file.set_sensitive(false);

            let (button, meter_done, refresh, running, busy) =
                (button.clone(), meter.clone(), refresh.clone(), running.clone(), busy.clone());
            let meter_step = meter.clone();
            crate::updater::on_worker_reporting(
                move |report: &dyn Fn(cordial_update::provider::Progress)| {
                    // `Newest`, the same as the Updates page. The mirror is the
                    // only source (ADR-054): pressing this downloads the newest
                    // build and never copies Sober's.
                    cordial_update::provider::update_store(
                    &cordial_update::install::Store::live(cordial_shell::profile::all_pinned_versions()),
                    &cancel,
                    &mut |p| report(p),
                )
                    .map_err(|e| e.to_string())
                },
                move |step| meter_step.step(&step),
                move |outcome| {
                    *running.borrow_mut() = None;
                    busy.set(false);
                    button.set_sensitive(true);
                    button.set_label("Download Roblox");
                    match outcome {
                        Ok(version) => meter_done.finish(&version),
                        // A stop is not a failure and must not be drawn as one;
                        // `updater.rs` makes the same distinction.
                        Err(why) if why == cordial_update::Unreachable::Cancelled.to_string() => {
                            meter_done.stopped()
                        }
                        Err(why) => meter_done.failed(&why),
                    }
                    // After the outcome either way: a failed install can still
                    // have left the row's answer different from what it was.
                    refresh();
                },
            );
        });
    }

    // Both imports end the same way and differ only in what they file.
    let import: Rc<dyn Fn(Box<dyn FnOnce() -> Result<String, String> + Send>)> = {
        let (meter, refresh, busy) = (meter.clone(), refresh.clone(), busy.clone());
        let buttons = [download.clone(), import_sober.clone(), import_file.clone()];
        Rc::new(move |work| {
            if busy.get() {
                return;
            }
            busy.set(true);
            meter.start();
            for b in &buttons {
                b.set_sensitive(false);
            }
            let (meter_done, refresh, busy, buttons) =
                (meter.clone(), refresh.clone(), busy.clone(), buttons.clone());
            let meter_step = meter.clone();
            crate::updater::on_worker_reporting(
                move |report: &dyn Fn(cordial_update::provider::Progress)| {
                    let _ = report;
                    work()
                },
                move |step| meter_step.step(&step),
                move |outcome| {
                    busy.set(false);
                    for b in &buttons {
                        b.set_sensitive(true);
                    }
                    match outcome {
                        Ok(version) => meter_done.finish(&version),
                        Err(why) => meter_done.failed(&why),
                    }
                    refresh();
                },
            );
        })
    };
    {
        let import = import.clone();
        import_sober.connect_clicked(move |_| {
            import(Box::new(|| {
                let found = cordial_update::provider::import::detect_sober()
                    .ok_or_else(|| "Sober's package directory holds no Roblox build any more.".to_string())?;
                cordial_update::provider::import_and_tidy(
                    &found,
                    cordial_update::store::Source::Sober,
                    &cordial_update::install::Store::live(cordial_shell::profile::all_pinned_versions()),
                    &cordial_update::provider::Cancel::new(),
                    &mut |_| {},
                )
                .map_err(|e| e.to_string())
            }));
        });
    }
    {
        let (import, window) = (import.clone(), window.clone());
        import_file.connect_clicked(move |_| {
            let import = import.clone();
            choose_file(&window, "Choose the Roblox APK", false, move |path| {
                import(Box::new(move || {
                    let found = cordial_update::provider::import::from_file(&path)?;
                    cordial_update::provider::import_and_tidy(
                        &found,
                        cordial_update::store::Source::for_path(&path),
                        &cordial_update::install::Store::live(cordial_shell::profile::all_pinned_versions()),
                        &cordial_update::provider::Cancel::new(),
                        &mut |_| {},
                    )
                    .map_err(|e| e.to_string())
                }));
            });
        });
    }

    (vec![row, file_row, sober_row], meter)
}

/// "Roblox" — where the build is.
///
/// The whole reason `cordial-shell` could not launch anything: nothing
/// persisted where a Roblox build lived, so the only route to a running client
/// was a hand-typed command line. Both rows here are *overrides* — left empty,
/// which is the normal state, `install::locate` looks for a build every time,
/// because a remembered "yes it is installed" goes stale the moment somebody
/// moves it.
fn build_roblox_page(
    parent: &impl IsA<gtk::Window>,
    config: Rc<RefCell<ShellConfig>>,
) -> adw::PreferencesPage {
    let _ = parent;
    let page =
        adw::PreferencesPage::builder()
            .title("Roblox")
            .name("roblox")
            .icon_name("applications-games-symbolic")
            .build();

    // The build rows (download, import from a file, import from Sober) and the
    // list of builds live on the Version page now, inside the Cordial (android)
    // row, so there is one place for everything about a build.

    // The update settings were a group on this page, on the argument that they
    // govern the build the two rows above point at. They are a page of their own
    // now, and the argument did not survive what it produced: a dropdown, two
    // switches, a conditional warning row and six lines of description sitting
    // on top of the two path rows this page exists for, so that "where is my
    // Roblox build" and "when does Cordial look for a new one" were answered by
    // one scroll. Two questions, two tabs, and libadwaita draws the tab.

    // The profile used to be a third row here, a text entry, and it is
    // deliberately not replaced by anything. It lives in the header bar now —
    // see `profile_switcher.rs` — because choosing one is a thing done on the
    // way to launching rather than a setting to go and find, and because two
    // controls writing `ShellConfig.profile` would be two things to keep
    // agreeing with each other.

    // ---- stored data --------------------------------------------------------
    //
    // Here rather than in General because it is Roblox's data, not Cordial's,
    // and because this page is where somebody already goes to think about the
    // build.
    let data_group = adw::PreferencesGroup::builder()
        .title("Stored data")
        .description(
            "Roblox keeps its downloaded assets, caches and local storage in this profile. \
             Clearing it does not sign you out and does not touch your plugins.",
        )
        .build();

    let sign_in_storage = adw::ActionRow::builder()
        .title("Saved sign-in")
        .subtitle(match std::env::var("CORDIAL_SECRET_STORE").as_deref() {
            Ok("file") => "Profile file, by request. Browser Play routing reads the same file.",
            Ok("keyring") => "Desktop Secret Service only. A locked or unavailable keyring is left signed out.",
            Ok("auto") | Err(_) => "Desktop Secret Service when available, otherwise a private profile file. Browser Play routing uses the selected backend.",
            Ok(_) => "Profile file, because the configured secret backend is not recognised.",
        })
        .build();
    sign_in_storage.set_subtitle_lines(3);
    data_group.add(&sign_in_storage);

    let profile_name = config.borrow().profile.clone();
    let profile_dir = cordial_shell::profile::dir(&profile_name).ok();
    let bytes = profile_dir.as_ref().map(|d| cordial_shell::profile::engine_data_bytes(d)).unwrap_or(0);

    let clear_row = adw::ActionRow::builder()
        .title("Clear Roblox's stored data")
        .subtitle(if bytes == 0 {
            format!("Nothing stored for the {profile_name} profile yet.")
        } else {
            format!(
                "{} for the {profile_name} profile. It is downloaded again as you use Roblox.",
                cordial_shell::profile::human_bytes(bytes)
            )
        })
        .build();
    clear_row.set_subtitle_lines(2);

    let clear = gtk::Button::with_label("Clear");
    clear.set_valign(gtk::Align::Center);
    clear.add_css_class("destructive-action");
    // Nothing to clear is not a reason to draw a button that cannot work, the
    // same rule the plugin gear and the remove-dialog checkbox already follow.
    clear.set_sensitive(bytes > 0 && profile_dir.is_some());
    clear_row.add_suffix(&clear);
    {
        let window = parent.as_ref().clone();
        let dir = profile_dir.clone();
        let name = profile_name.clone();
        let row = clear_row.clone();
        let clear_btn = clear.clone();
        clear.connect_clicked(move |_| {
            let Some(dir) = dir.clone() else { return };
            // A client holding the profile has these files open, and deleting
            // them under it is how a profile gets half-removed while something
            // is still writing to it. ADR-012's lock is what answers "is
            // anything using this", so ask it rather than guessing from a
            // process list.
            if let Err(e) = cordial_shell::profile::acquire(&name) {
                let busy = adw::AlertDialog::builder()
                    .heading("Roblox is open")
                    .body(format!(
                        "Close the client using the {name} profile first, then clear its data.

{e}"
                    ))
                    .build();
                busy.add_response("ok", "OK");
                busy.present(Some(&window));
                return;
            }

            let dialog = adw::AlertDialog::builder()
                .heading("Clear Roblox's stored data?")
                .body(
                    "Its downloaded assets, caches and local storage for this profile are deleted, and downloaded again as you use Roblox.

You stay signed in, and your plugins and what you allowed them to do are untouched.",
                )
                .build();
            dialog.add_response("cancel", "Cancel");
            dialog.add_response("clear", "Clear");
            dialog.set_response_appearance("clear", adw::ResponseAppearance::Destructive);
            dialog.set_default_response(Some("cancel"));
            dialog.set_close_response("cancel");

            let row = row.clone();
            let clear_btn = clear_btn.clone();
            let name = name.clone();
            dialog.connect_response(None, move |dialog, response| {
                if response == "clear" {
                    match cordial_shell::profile::clear_engine_data(&dir) {
                        Ok(freed) => {
                            row.set_subtitle(&format!(
                                "Cleared {}. Nothing stored for the {name} profile now.",
                                cordial_shell::profile::human_bytes(freed)
                            ));
                            clear_btn.set_sensitive(false);
                        }
                        // Said on the row rather than only to stderr: this is a
                        // destructive control and "did it work" is the only
                        // question the person pressing it has.
                        Err(e) => row.set_subtitle(&format!("Could not clear it: {e}")),
                    }
                }
                dialog.close();
            });
            dialog.present(Some(&window));
        });
    }
    data_group.add(&clear_row);
    page.add(&data_group);

    page
}

/// A file or folder picker, portal-backed under Flatpak.
///
/// `GtkFileDialog` rather than `GtkFileChooserNative`: the latter is deprecated
/// as of GTK 4.10, which is this project's floor anyway.
pub(crate) fn choose_file(
    parent: &gtk::Window,
    title: &str,
    directory: bool,
    on_chosen: impl Fn(PathBuf) + 'static,
) {
    let dialog = gtk::FileDialog::builder().title(title).modal(true).build();
    let handle = move |result: Result<gtk::gio::File, glib::Error>| {
        // A dismissed dialog arrives here as an error, and it is the common
        // case rather than a fault — reporting it would mean an error message
        // every time somebody changes their mind.
        if let Ok(file) = result {
            if let Some(path) = file.path() {
                on_chosen(path);
            }
        }
    };
    if directory {
        dialog.select_folder(Some(parent), gtk::gio::Cancellable::NONE, handle);
    } else {
        dialog.open(Some(parent), gtk::gio::Cancellable::NONE, handle);
    }
}

/// "Performance" — the two host-side switches, which are not engine flags.
///
/// Separate from the Graphics group above because they are a different kind of
/// thing: the renderer preference is written into `flags.json` and read by the
/// engine, whereas these two are environment the shell sets on the client
/// process and neither of them is Roblox's business.
///
/// **The MangoHUD row is insensitive when MangoHUD is not installed, and says
/// so.** That is the whole reason this function is longer than it looks like it
/// should be. `MANGOHUD=1` with no layer installed is not an error — the client
/// starts, nothing appears, and nothing anywhere says why — so a switch offered
/// unconditionally would be a control that reports success and does not act.
/// The plugins page in this same window exists in its current form because that
/// exact defect shipped here twice.
/// "Session" — what Cordial does with the client, as opposed to how it runs.
///
/// **One row, and it is in its own group rather than under Performance
/// because it is not one.** It was, briefly, and the correction is the reason
/// this group exists: Performance is GameMode, the background throttle and
/// MangoHUD -- how hard the machine is driven. When to stop is a preference
/// about behaviour, and filing it under Performance would have somebody
/// looking for it in the wrong place and finding the wrong things while they
/// looked.
///
/// A group of one is thin and is the honest shape today. What belongs beside
/// it later is the rest of "what happens around a session" rather than
/// anything about frames.
fn build_session_group(
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("Session").build();

    let close_on_leave = adw::SwitchRow::builder()
        .title("Quit when you leave a game")
        // Says which moment it acts on, because the obvious worry is that it
        // fires on a network blip. It does not -- the engine's own "returned
        // to the home screen" is a different log line from any disconnect, and
        // a teleport between places is a disconnect.
        .subtitle("Leaving a server or being disconnected mid-game does not count.")
        .active(config.borrow().close_on_leave)
        .build();
    close_on_leave.set_subtitle_lines(2);
    {
        let config = config.clone();
        let config_path = config_path.clone();
        close_on_leave.connect_active_notify(move |row| {
            config.borrow_mut().close_on_leave = row.is_active();
            persist(&config, &config_path);
        });
    }
    group.add(&close_on_leave);

    // **In Session rather than anywhere else**, because it is about what
    // happens when a launch arrives rather than about graphics or plugins.
    let ticket = adw::SwitchRow::builder()
        .title("Forward browser sign-in tickets to the engine")
        // The row says what it does; the two reasons it is off by default are
        // behind the detail button, and both still have to be somewhere. It
        // moves a credential, which is why somebody might say no, and it is
        // unverified, which is why it might do nothing. A row that promised
        // the feature and silently failed would be the stub-that-lies shape in
        // an interface.
        .subtitle("For manual browser launches; engine support is unverified.")
        .active(config.borrow().carry_launch_ticket)
        .build();
    ticket.set_subtitle_lines(2);
    ticket.add_suffix(&detail(
        "Roblox puts a one-time sign-in ticket in a play link, and this passes it \
         through to the engine.\n\nOff by default for two separate reasons: it moves a \
         credential, and it is not yet confirmed that this engine accepts one, so it \
         may simply do nothing.\n\nAutomatic account matching uses the ticket separately \
         and removes it before launch. Set CORDIAL_BROWSER_ACCOUNT_ROUTING=0 to disable \
         automatic matching.",
    ));
    {
        let config = config.clone();
        let config_path = config_path.clone();
        ticket.connect_active_notify(move |row| {
            config.borrow_mut().carry_launch_ticket = row.is_active();
            persist(&config, &config_path);
        });
    }
    group.add(&ticket);
    group
}

fn build_performance_group(
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
) -> adw::PreferencesGroup {
    // No group description here or on Audio below: Graphics, the first group
    // on this same page, already says "takes effect the next time you press
    // Roblox", and this page has no search (search_enabled(false)), so every
    // reader meets that sentence before reaching this one. Saying it a third
    // time in a row is the exact restated-boilerplate the Appearance group's
    // own history argues against.
    let group = adw::PreferencesGroup::builder().title("Performance").build();

    let gamemode = adw::SwitchRow::builder()
        .title("Feral GameMode")
        // The caveat stays and the inventory goes. Which four knobs gamemoded
        // turns is its business; that the switch silently does nothing without
        // it installed is the surprise, and a switch that hides that is the
        // "stub that returns success" shape in an interface.
        .subtitle("Performance governor and no screensaver while you play. Needs gamemoded installed.")
        .active(config.borrow().gamemode)
        .build();
    gamemode.set_subtitle_lines(2);
    {
        let config = config.clone();
        let config_path = config_path.clone();
        gamemode.connect_active_notify(move |row| {
            config.borrow_mut().gamemode = row.is_active();
            persist(&config, &config_path);
        });
    }
    group.add(&gamemode);


    // Order has to match ThrottleWhen::index/from_index.
    let throttle_model = gtk::StringList::new(&[
        "When the window is not visible",
        "When the window is not focused",
        "Never",
    ]);
    let throttle = adw::ComboRow::builder()
        .title("Slow the game down in the background")
        // Six sentences became one, and the one that survived is the
        // misleading-if-omitted half: **Roblox is told the window lost focus
        // whichever option is chosen**, so "Never" does not mean the engine
        // never learns it is in the background. Someone who read only a tidy
        // label would pick Never expecting that and be wrong. The rest -- that
        // the three options trade battery against a second-monitor window
        // staying live, and why "not visible" is the default -- is a design
        // rationale, and the option names carry enough of it to choose by.
        .subtitle("Roblox is told when the window loses focus either way; this is only what Cordial does about it.")
        .model(&throttle_model)
        .selected(config.borrow().throttle.index())
        .build();
    throttle.set_subtitle_lines(3);
    {
        let config = config.clone();
        let config_path = config_path.clone();
        throttle.connect_selected_notify(move |row| {
            config.borrow_mut().throttle = ThrottleWhen::from_index(row.selected());
            persist(&config, &config_path);
        });
    }
    group.add(&throttle);

    // Order has to match PointerAcceleration::index/from_index.
    //
    // Two options rather than three, and the missing one is "never". While the
    // cursor is unlocked Cordial is handed an absolute position the compositor
    // has already accelerated, so there is no unaccelerated absolute to fall
    // back to and the desktop's setting applies regardless. A "never" entry
    // would be a menu item that silently does nothing, which is the interface
    // shape of a stub that returns success. Naming the default after what
    // actually happens -- the cursor follows the system, the camera does not --
    // says the true thing in the same space.
    let accel_model = gtk::StringList::new(&["Only the cursor", "Cursor and camera"]);
    let accel = adw::ComboRow::builder()
        .title("Use system mouse acceleration settings")
        // The half that is misleading if omitted: this is not an "add
        // acceleration" switch. It decides whether the desktop's own pointer
        // profile reaches the camera, so somebody who has already turned
        // acceleration off system-wide will find it changes only speed. Said
        // here because the obvious reading of the title is that turning it on
        // introduces acceleration from nowhere.
        .subtitle("Cursor and camera by default. Choose Only the cursor for raw camera movement.")
        .model(&accel_model)
        .selected(config.borrow().pointer_acceleration.index())
        .build();
    accel.set_subtitle_lines(2);
    accel.add_suffix(&detail(
        "This is not an \"add acceleration\" switch. It decides whether your desktop's \
         own pointer profile reaches the camera as well as the cursor.\n\nSo if you have \
         already turned acceleration off system-wide, choosing both changes only speed.",
    ));
    {
        let config = config.clone();
        let config_path = config_path.clone();
        accel.connect_selected_notify(move |row| {
            config.borrow_mut().pointer_acceleration =
                crate::shell_config::PointerAcceleration::from_index(row.selected());
            persist(&config, &config_path);
        });
    }
    group.add(&accel);

    let layer = crate::launch::mangohud_layer();
    let mangohud = adw::SwitchRow::builder()
        .title("MangoHUD overlay")
        .subtitle(match &layer {
            Some(_) => "Frame rate, frame times and CPU/GPU load, drawn over the game.".to_string(),
            // Named as the reason the switch is dead, with the fix. A row that
            // was simply greyed out would leave somebody toggling it and
            // wondering what they had done wrong.
            //
            // **The one row whose explanation cannot move into a `detail`
            // popover**, because the row is insensitive and a button inside an
            // insensitive row cannot be pressed. So the hint was shortened
            // instead -- see `launch::mangohud_install_hint`, which used to run
            // to four lines and was reported truncated mid-sentence, which is
            // the worst of both.
            None => format!(
                "Not available: MangoHUD's Vulkan layer is not installed.\n{}",
                crate::launch::mangohud_install_hint()
            ),
        })
        // A stale `true` in shell.json must not read as on when the layer has
        // since been uninstalled, because at launch it would not be on.
        .active(config.borrow().mangohud && layer.is_some())
        .sensitive(layer.is_some())
        .build();
    mangohud.set_subtitle_lines(3);
    // Only when the row is offering the switch; the other subtitle is an
    // explanation of why it is dead, and "applies at next launch" to a switch
    // that cannot be pressed is noise.
    if layer.is_some() {
        next_launch(&mangohud, "mangohud");
    }
    // Only when it is there to describe: see `detail`, and the comment above.
    if let Some(path) = &layer {
        mangohud.add_suffix(&detail(&format!(
            "Drawn by MangoHUD's Vulkan layer, which this machine has at\n{}\n\nWhat the \
             overlay shows and where it sits is MangoHUD's own configuration, not \
             Cordial's.",
            path.display()
        )));
    }
    {
        let config = config.clone();
        let config_path = config_path.clone();
        mangohud.connect_active_notify(move |row| {
            config.borrow_mut().mangohud = row.is_active();
            persist(&config, &config_path);
        });
    }
    group.add(&mangohud);

    // Same shape as the MangoHUD row immediately above, for the same reason:
    // an implicit Vulkan layer Cordial does not implement, so the switch is
    // only offered when the layer is actually there. See
    // `launch::vkbasalt_layer` and ADR-041.
    let vkbasalt_layer = crate::launch::vkbasalt_layer();
    let vkbasalt = adw::SwitchRow::builder()
        .title("Shaders (vkBasalt)")
        .subtitle(match &vkbasalt_layer {
            Some(_) => {
                "Sharpening and anti-aliasing, drawn over the game by vkBasalt's Vulkan layer."
                    .to_string()
            }
            // Same reason the MangoHUD row below states its own dead-switch
            // wording inline rather than in a `detail` popover: a button
            // inside an insensitive row cannot be pressed.
            None => format!(
                "Not available: vkBasalt's Vulkan layer is not installed.\n{}",
                crate::launch::vkbasalt_install_hint()
            ),
        })
        // A stale `true` in shell.json must not read as on once the layer has
        // been uninstalled, because at launch it would not be.
        .active(config.borrow().vkbasalt && vkbasalt_layer.is_some())
        .sensitive(vkbasalt_layer.is_some())
        .build();
    vkbasalt.set_subtitle_lines(3);
    if vkbasalt_layer.is_some() {
        next_launch(&vkbasalt, "vkbasalt");
    }
    if let Some(path) = &vkbasalt_layer {
        let profile = config.borrow().profile.clone();
        let config_note = match crate::launch::vkbasalt_config_path(&profile) {
            Ok(p) => format!(
                "Its own settings live at\n{}\nwritten the first time this switch is turned on, \
                 and never overwritten once it exists.",
                p.display()
            ),
            Err(e) => format!("Its config could not be located: {e}"),
        };
        vkbasalt.add_suffix(&detail(&format!(
            "Drawn by vkBasalt's Vulkan layer, which this machine has at\n{}\n\n{}\n\nThe \
             effects, sharpening strength and toggle key are vkBasalt's own configuration, \
             not Cordial's.",
            path.display(),
            config_note
        )));
    }
    {
        let config = config.clone();
        let config_path = config_path.clone();
        vkbasalt.connect_active_notify(move |row| {
            config.borrow_mut().vkbasalt = row.is_active();
            persist(&config, &config_path);
        });
    }
    group.add(&vkbasalt);

    group
}

/// The entries an output picker should show, and which one is selected.
///
/// Split out from the widget so the awkward case can be checked without a
/// window: **a device that has gone away must keep its row**. Somebody who
/// chose their USB headset and then unplugged it must not open settings, see
/// "System default" selected, close it again, and have quietly lost the
/// choice — which is what a naive "look the name up in the live list" would
/// do. So a stored name the session no longer has is appended as its own
/// entry, labelled as not connected, and selected.
///
/// Returns the labels in row order and the `node.name` behind each row after
/// the leading "System default", which is what `AudioOutput::index_in` and
/// `AudioOutput::from_index` are indexed against.
fn output_picker_rows(
    sinks: &[audio_devices::Sink],
    chosen: &AudioOutput,
) -> (Vec<String>, Vec<String>) {
    let mut labels = vec!["System default".to_string()];
    let mut names = Vec::with_capacity(sinks.len());
    for sink in sinks {
        labels.push(audio_devices::row_label(sink));
        names.push(sink.node_name.clone());
    }

    if !chosen.is_system_default() && !names.iter().any(|n| n == chosen.0.trim()) {
        // Named by its `node.name` rather than by a remembered description,
        // because no description was ever stored -- see `AudioOutput`, which
        // explains why storing one would have been the wrong thing to persist.
        // A routing name is not pretty, and it is the true answer to "which
        // device did I pick?" when the device is not there to say.
        labels.push(format!("{} (not connected)", chosen.0.trim()));
        names.push(chosen.0.trim().to_string());
    }
    (labels, names)
}

/// "Audio" — which output Roblox plays through.
fn build_audio_group(
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
) -> adw::PreferencesGroup {
    // No description: the Graphics group is first on the General page this
    // group is added to, and it already carries "takes effect the next time
    // you press Roblox" -- with no search on this dialog
    // (search_enabled(false)), every reader meets that sentence before this
    // group, so repeating it here is the boilerplate the Appearance group's
    // own history argues against.
    let group = adw::PreferencesGroup::builder().title("Audio").build();

    // **Listed off the GTK thread.** Enumerating devices connects to PipeWire,
    // walks its registry and disconnects, once for outputs and once for inputs,
    // and each connect waits up to three seconds for a session that is not
    // answering (a Flatpak without the socket, a wedged daemon). Done inline,
    // that was most of the stall before the Settings window first appeared.
    // The rows exist straight away, insensitive, and are replaced when the
    // lists arrive.
    let placeholder_out = adw::ActionRow::builder()
        .title("Output device")
        .subtitle("Looking for audio devices\u{2026}")
        .sensitive(false)
        .build();
    let placeholder_in = adw::ActionRow::builder()
        .title("Microphone")
        .subtitle("Looking for audio devices\u{2026}")
        .sensitive(false)
        .build();
    group.add(&placeholder_out);
    group.add(&placeholder_in);

    let group_weak = group.downgrade();
    crate::updater::on_worker(
        || (audio_devices::sinks(), audio_devices::sources()),
        move |(sinks, sources)| {
            // The window may have been closed while PipeWire was thinking.
            let Some(group) = group_weak.upgrade() else { return };
            group.remove(&placeholder_out);
            group.remove(&placeholder_in);
            group.add(&build_output_row(&sinks, config.clone(), config_path.clone()));
            group.add(&build_microphone_row(&sources, config.clone(), config_path.clone()));
        },
    );
    group
}

/// The Output device row, built once the sink list has arrived.
fn build_output_row(
    sinks: &[audio_devices::Sink],
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
) -> gtk::Widget {
    let chosen = config.borrow().audio_output.clone();
    let (labels, names) = output_picker_rows(sinks, &chosen);

    // Nothing to choose between, and the reason is not the user's fault. An
    // empty list means no PipeWire session was reachable, which is the same
    // condition under which Roblox gets no audio at all -- so the row says
    // that rather than offering a menu with one entry that would not work
    // either.
    if sinks.is_empty() {
        let row = adw::ActionRow::builder()
            .title("Output device")
            // Insensitive, so this cannot move behind a `detail` button and is
            // shortened in place instead. The half that is kept is the one
            // that redirects: the problem is not this setting.
            .subtitle("No PipeWire devices found, so Roblox has nowhere to send sound either.")
            .sensitive(false)
            .build();
        row.set_subtitle_lines(2);
        return row.upcast();
    }

    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let model = gtk::StringList::new(&label_refs);
    let row = adw::ComboRow::builder()
        .title("Output device")
        // The half that is misleading if omitted, twice over. First: this is
        // Cordial's routing, not Roblox's own device list -- the in-game
        // picker is FMOD's and cannot be filled from here (see `AudioOutput`).
        // Second: "System default" is a standing instruction rather than a
        // snapshot, so somebody who switches their desktop's default while
        // playing will find the game follows, which is what they want and not
        // what a picker usually implies.
        .subtitle("Where Roblox's sound goes. Nothing else on the desktop moves with it.")
        .model(&model)
        .selected(chosen.index_in(&names))
        .build();
    row.set_subtitle_lines(2);
    row.add_suffix(&detail(
        "System default is a standing instruction rather than a snapshot: change your \
         desktop's default while playing and the game follows.\n\nThis is Cordial's \
         routing, not Roblox's own device list. The in-game picker belongs to the \
         engine's audio library and cannot be filled from here.",
    ));

    {
        let config = config.clone();
        let config_path = config_path.clone();
        // Moved into the closure: the model outlives this function and the row
        // is indexed against exactly the list it was built from, including the
        // "not connected" entry. Re-reading the live sinks on selection would
        // reindex against a different list.
        let names = names.clone();
        row.connect_selected_notify(move |row| {
            config.borrow_mut().audio_output = AudioOutput::from_index(row.selected(), &names);
            persist(&config, &config_path);
        });
    }
    row.upcast()
}

/// The Microphone row beside the output one: which input Roblox's voice chat
/// records from. The rows, the stored form and the "not connected" rule are the
/// output picker's, through [`output_picker_rows`] and `AudioInput`, so the two
/// cannot disagree about what a missing device looks like.
///
/// **Listing the microphones opens none.** `audio_devices::sources` walks the
/// registry and nothing else, which `audio_devices.rs` pins with a test, so
/// opening Settings does not light the desktop's recording indicator.
fn build_microphone_row(
    sources: &[audio_devices::Source],
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
) -> gtk::Widget {
    let chosen = config.borrow().audio_input.clone();
    let (labels, names) = output_picker_rows(sources, &chosen);

    if sources.is_empty() {
        let row = adw::ActionRow::builder()
            .title("Microphone")
            .subtitle("No microphones found.")
            .sensitive(false)
            .build();
        return row.upcast();
    }

    let label_refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let model = gtk::StringList::new(&label_refs);
    let row = adw::ComboRow::builder()
        .title("Microphone")
        .subtitle("Where Roblox's voice chat records from. Choosing one does not turn it on.")
        .model(&model)
        .selected(chosen.index_in(&names))
        .build();
    row.set_subtitle_lines(2);
    row.add_suffix(&detail(
        "The microphone is opened only while Roblox is recording, and closed again when it \
         stops. Choosing a device here does not open it.\n\nSystem default follows your \
         desktop's default microphone. This is Cordial's routing, not Roblox's own device \
         list. A change takes effect straight away if you are already in voice chat.",
    ));
    {
        let names = names.clone();
        row.connect_selected_notify(move |row| {
            config.borrow_mut().audio_input = AudioInput::from_index(row.selected(), &names);
            persist(&config, &config_path);
        });
    }
    row.upcast()
}

/// "General" — ordinary client settings.
///
/// Resolution and monitor placement are genuine `cordial-run` options and are
/// still not offered here: `CORDIAL_MONITOR` and `CORDIAL_FULLSCREEN` are read
/// only by the X11 backend and do nothing on the Wayland one the launcher asks
/// for, so a row for either would be a control that changes nothing — which is
/// exactly what the Renderer row turned out to be until this change.
/// "Running now": what the game that is open says about how it takes these
/// settings.
///
/// **The runtime's word, not this window's.** The rows below say "Applies at
/// next launch" from a table the shell keeps; this group reads the declaration
/// the running runtime sent in `settings.get` (ADR-044, ADR-055), so a runtime
/// that takes a setting differently is described as it is. Hidden when nothing
/// is running, which is every time the window is opened before a game is
/// started, and refreshed while it is open because a game can start or exit
/// under it.
fn add_running_group(page: &adw::PreferencesPage) {
    let row = adw::ActionRow::builder().build();
    let group = adw::PreferencesGroup::builder().title("Running now").visible(false).build();
    group.add(&row);
    page.add(&group);
    let refresh = {
        let (group, row) = (group.downgrade(), row.downgrade());
        move || {
            let (Some(group), Some(row)) = (group.upgrade(), row.upgrade()) else { return glib::ControlFlow::Break };
            match crate::live::running_summary() {
                Some(r) => {
                    row.set_title(&glib::markup_escape_text(&r.title));
                    row.set_subtitle(&glib::markup_escape_text(&r.detail));
                    group.set_visible(true);
                }
                None => group.set_visible(false),
            }
            glib::ControlFlow::Continue
        }
    };
    refresh();
    glib::timeout_add_seconds_local(2, refresh);
}

fn build_general_page(
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
) -> adw::PreferencesPage {
    let page = adw::PreferencesPage::builder()
        .title("General")
        .name("general")
        .icon_name("preferences-other-symbolic")
        .build();
    add_running_group(&page);

    let group = adw::PreferencesGroup::builder()
        .title("Graphics")
        // "The choice is settled before Roblox loads its renderer" is why it
        // needs a relaunch; the user only needs the "needs a relaunch".
        // Says it for the rows that need it: the renderer, the graphics
        // optimisation and frame pacing are settled before the engine draws
        // anything. Controllers is not among them -- it takes effect while a
        // game is running (ADR-044) -- so the sentence names what it covers
        // instead of claiming the whole group.
        .description("The renderer, optimisation mode and frame pacing apply at next launch.")
        .build();

    // **Not backed by `FStringDebugGraphicsPreferredBackend` any more.** That
    // flag was measured on 2026-08-03 and changes nothing: deliberate rubbish,
    // five GLES spellings and the "confirmed" `"Vulkan"` all produced the same
    // `pack vulkan_mobile`, because Vulkan is what the engine takes regardless.
    // The row it backed looked like a setting and was one only by coincidence.
    //
    // What decides the backend is whether Cordial offers a Vulkan loader at all,
    // since `libroblox.so` links none and `dlopen`s it. So this writes
    // `shell.json` and `launch.rs` passes `CORDIAL_GRAPHICS`; the runtime's
    // `graphics` module has the full measurement.
    let model = gtk::StringList::new(&["Automatic", "Vulkan", "OpenGL ES"]);
    let selected = match config.borrow().graphics.as_str() {
        "vulkan" => 1,
        "gles" => 2,
        _ => 0,
    };
    let row = adw::ComboRow::builder()
        .title("Renderer")
        // The per-option mechanics (Vulkan keeps the engine's own GLES3
        // fallback; OpenGL ES withholds the Vulkan loader and has no fallback
        // of its own; Automatic is the only value a plugin may override,
        // because an absent `CORDIAL_GRAPHICS` is what leaves it room) are in
        // `launch.rs` beside the code that sends them. What a user needs is
        // which one to leave it on.
        .subtitle("Automatic lets Roblox choose, and is the only setting a plugin may override.")
        .model(&model)
        .selected(selected)
        .build();
    row.set_subtitle_lines(2);

    {
        let config = config.clone();
        let config_path = config_path.clone();
        row.connect_selected_notify(move |row| {
            let value = match row.selected() {
                1 => "vulkan",
                2 => "gles",
                _ => "automatic",
            };
            config.borrow_mut().graphics = value.to_string();
            persist(&config, &config_path);
        });
    }

    group.add(&row);

    // Order has to match GraphicsOptimization::index/from_index.
    //
    // Five entries rather than a device dropdown beside a CPU dropdown. The
    // reasoning is in `GraphicsOptimization`'s own doc: they are two
    // parameters and one question, and a cross product of them would be six
    // rows for combinations nobody has measured. Each label here names what it
    // actually sets.
    // **Short enough that the row can show which one is selected.** These read
    // "Windows PC, more CPU cores" and the row rendered "Windows PC, more..."
    // -- the ellipsis landing exactly on the word that distinguishes the three
    // Windows PC entries from each other, so the control could not be read at
    // a glance and the two core-count variants were indistinguishable.
    // Reported alongside the same fault on Frame pacing.
    //
    // The device and the core count are two facts, so they are separated by a
    // dash rather than run together into a sentence: the eye can find "more
    // cores" at the end of a short label in a way it cannot find "more CPU
    // cores" at the end of a long one.
    let optimisation_model = gtk::StringList::new(&[
        "Windows PC",
        "Roblox app",
        "Android tablet",
        "Windows PC - more cores",
        "Windows PC - fewer cores",
    ]);
    let optimisation = adw::ComboRow::builder()
        .title("Graphics optimisation")
        // **The honest half, and the half that would be misleading if left
        // out.** It would be easy to write this row as though picking a
        // different device made Roblox draw less, and nothing has shown that.
        // What is established is what each identity makes roblox.com serve
        // (`native/init_params.cpp`'s `device_identity`) and that `isTablet` is
        // a field the engine reads; the step from there to a frame rate is an
        // inference, and a settings page is the last place it should be stated
        // as fact.
        // Trimmed to three lines from five, for the same reason as the labels:
        // a subtitle long enough to squeeze the value out of the row is not
        // helping anybody read the row. The parts kept are the two that change
        // what somebody picks -- that Android tablet has been reported to
        // break things, and that none of this has been measured to change the
        // frame rate. The rest, including which identity roblox.com serves
        // what to, is in `GraphicsOptimization`'s own doc beside the code.
        .subtitle("What Cordial tells Roblox it is, and how many cores the engine may use.")
        .model(&optimisation_model)
        .selected(config.borrow().graphics_optimization_mode.index())
        .build();
    optimisation.set_subtitle_lines(2);
    optimisation.add_suffix(&detail(
        "Android tablet claims a mobile screen, and has been reported to break some \
         features.\n\nNone of these has been measured to change the frame rate. What is \
         established is what each identity makes roblox.com serve, which is a different \
         thing from how fast the client draws.",
    ));
    {
        let config = config.clone();
        let config_path = config_path.clone();
        optimisation.connect_selected_notify(move |row| {
            config.borrow_mut().graphics_optimization_mode =
                crate::shell_config::GraphicsOptimization::from_index(row.selected());
            persist(&config, &config_path);
        });
    }
    group.add(&optimisation);

    // Order has to match PresentMode::index/from_index.
    //
    // **Automatic is last, not first, and that is the opposite of the Renderer
    // row above.** There it is first because it is the recommended value; here
    // the recommended value is FIFO, and putting the one that means "no
    // opinion" at the top of a list whose whole point is a power default would
    // invite people to leave it there. It stays on the list because an absent
    // `CORDIAL_PRESENT_MODE` is the only state in which a plugin's
    // `CordialPresentMode` counts, and removing the row's only route to that
    // state would silently retire a capability ADR-020 documents.
    // **Short enough to read in the row, which the first draft was not.**
    // An `AdwComboRow` puts the selected value in whatever space the title and
    // subtitle leave and ellipsises it: "Uncapped, no tearing (Mailbox)" came
    // out as "Uncapped, no tearing (..." with the one word that distinguishes
    // it cut off. Reported with a screenshot. These are the names the request
    // used, they fit, and what each means is one line below instead of five
    // squeezed into the row.
    //
    // Mailbox first, because it is the default and the recommended value, and
    // the Renderer row above puts its own default first for that reason. FIFO
    // was briefly the default and briefly first; it is neither now, and the
    // subtitle names the cost rather than leaving somebody to find it the way
    // the first reporter did.
    let present_model = gtk::StringList::new(&["Mailbox", "FIFO", "Immediate", "Automatic"]);
    let present = adw::ComboRow::builder()
        .title("Frame pacing")
        // What a user can act on, in the order they need it: what the default
        // does, what changing it costs, and the one caveat that would
        // otherwise read as a bug. The mechanics -- that this is
        // `VkSwapchainCreateInfoKHR::presentMode`, that FIFO is the only mode
        // the specification guarantees, that a mode the driver does not
        // advertise leaves the engine's own choice standing -- are in
        // `shell_config::PresentMode` and in the runtime beside the code.
        .subtitle(
            "Mailbox is responsive and costs battery. FIFO matches your display and saves power, \
             at the cost of a floatier mouse.",
        )
        .model(&present_model)
        .selected(config.borrow().present_mode.index())
        .build();
    present.set_subtitle_lines(2);
    {
        let config = config.clone();
        let config_path = config_path.clone();
        present.connect_selected_notify(move |row| {
            config.borrow_mut().present_mode =
                crate::shell_config::PresentMode::from_index(row.selected());
            persist(&config, &config_path);
        });
    }
    group.add(&present);

    // Order has to match FrameRateLimit::index/from_index, so the model is
    // built from `ALL` rather than listed a second time.
    //
    // Display refresh first and the default: on a 60 Hz output it sets nothing,
    // and above 60 it holds the engine's target at the display's rate (it did
    // not follow the display by itself). There is no recommendation to put
    // first -- nothing on this project's hardware has measured a cap above 60,
    // because the only output it has measured on is a 60 Hz one.
    let frame_rate_labels: Vec<&str> =
        crate::shell_config::FrameRateLimit::ALL.iter().map(|c| c.row_label()).collect();
    let frame_rate_model = gtk::StringList::new(&frame_rate_labels);
    let frame_rate = adw::ComboRow::builder()
        .title("Frame rate limit")
        // What a user can act on: what it does and the caveat that would
        // otherwise read as the setting not working. Applies to a running game
        // (ADR-044), so it carries no "next launch" note. The mechanics -- the
        // flag, and putting it back after the engine's own settings refresh --
        // are in `cordial_runtime::flag_reapply`.
        .subtitle(
            "Holds the engine's frame cap at this value. A value above your display's refresh \
             needs a monitor that fast. Display refresh follows your monitor's rate. Going back to \
             it can take up to two minutes.",
        )
        .model(&frame_rate_model)
        .selected(config.borrow().frame_rate_limit.index())
        .build();
    frame_rate.set_subtitle_lines(3);
    frame_rate.add_suffix(&detail(
        "This is a different lever from Frame pacing above: Frame pacing decides whether a \
         finished frame waits for your display's refresh, and this decides how fast the engine \
         tries to produce one in the first place. Frame pacing on FIFO still queues each present \
         against the display clock, so raising this alone will not get past your panel's rate.\n\n\
         Roblox's own client refetches its settings about every two minutes and puts its own \
         value back. Cordial hands the engine your choice again right after each refresh, so \
         the limit holds for the whole session. Changing the row applies to a game that is \
         already running. Picking another cap takes effect at once; going back to Display \
         refresh waits for the next of those refreshes, because the engine does not unset a \
         flag that Roblox's settings leave out.",
    ));
    {
        let config = config.clone();
        let config_path = config_path.clone();
        frame_rate.connect_selected_notify(move |row| {
            config.borrow_mut().frame_rate_limit =
                crate::shell_config::FrameRateLimit::from_index(row.selected());
            persist(&config, &config_path);
        });
    }
    group.add(&frame_rate);

    // A switch rather than a combo, because it is one question with two
    // answers, and it lives beside Frame pacing rather than under Performance
    // because it decides what Cordial tells the engine about the machine --
    // the same kind of thing as the Renderer row -- and not how hard the
    // machine is driven.
    let gamepad = adw::SwitchRow::builder()
        .title("Controllers")
        // **The caveat is on the row because it is the reason somebody would
        // turn this off.** The buttons work; the glyphs Roblox draws may name
        // the wrong brand, because which integer selects which brand is still
        // unestablished (Sober #584 and #1810 are the same symptom on the
        // neighbouring runtime). Somebody who would rather have no controller
        // than the wrong buttons drawn should be able to see that here rather
        // than discover it in a game.
        .subtitle("Roblox may draw the wrong brand of button glyphs; the buttons work.")
        .active(config.borrow().gamepad)
        .build();
    gamepad.set_subtitle_lines(2);
    gamepad.add_suffix(&detail(
        "Which integer selects which brand of glyph is still unestablished, so a \
         controller can end up drawn as the wrong one. The buttons themselves are \
         mapped correctly.\n\nTurn this off if you would rather have no controller than \
         the wrong buttons drawn, or if a device that is not a controller is being \
         detected as one.",
    ));
    {
        let config = config.clone();
        let config_path = config_path.clone();
        gamepad.connect_active_notify(move |row| {
            config.borrow_mut().gamepad = row.is_active();
            persist(&config, &config_path);
        });
    }
    group.add(&gamepad);

    // Two switches, because the sound is a separate decision. The first records
    // every session from its first frame; F9 in the game window starts and stops
    // a recording whether or not it is on. Both are read at launch.
    let record = adw::SwitchRow::builder()
        .title("Record gameplay")
        .subtitle("Saves each session as a video. F9 in the game starts and stops one at any time.")
        .active(config.borrow().record_session)
        .build();
    record.set_subtitle_lines(2);
    record.add_suffix(&detail(
        "Needs ffmpeg. Files go to Videos/Cordial, or to the profile's recordings \
         folder inside the Flatpak, which cannot see Videos.\n\nThe engine's own \
         Record Video button does nothing on Android, so this reads the frames \
         Cordial presents. It costs a few milliseconds per captured frame.\n\n\
         F9 in the game window starts and stops a recording, and the window \
         title shows REC while one runs. CORDIAL_RECORD_KEY changes the key, or \
         turns it off with the value off.",
    ));
    {
        let config = config.clone();
        let config_path = config_path.clone();
        record.connect_active_notify(move |row| {
            config.borrow_mut().record_session = row.is_active();
            persist(&config, &config_path);
        });
    }
    group.add(&record);
    let record_audio = adw::SwitchRow::builder()
        .title("Record sound too")
        .subtitle("The game's own sound. Other programs are not recorded.")
        .active(config.borrow().record_audio)
        .build();
    {
        let config = config.clone();
        let config_path = config_path.clone();
        record_audio.connect_active_notify(move |row| {
            config.borrow_mut().record_audio = row.is_active();
            persist(&config, &config_path);
        });
    }
    group.add(&record_audio);

    page.add(&group);
    page.add(&build_audio_group(config.clone(), config_path.clone()));
    page.add(&build_performance_group(config.clone(), config_path.clone()));
    page.add(&build_session_group(config, config_path));
    page
}

/// "Plugins" — what is installed, and what this profile has granted it.
///
/// Read from `manifest::discover` and from the selected profile's own grants
/// file, both at the moment the window is built. Grants stopped being global in
/// ADR-013 precisely because an approval given in a throwaway profile was
/// silently in force in the profile someone plays on, so a page that showed one
/// set for all profiles would be displaying the bug that change removed.
///
/// **The switch writes to disk, and is not the grants file.** It used to write
/// to an in-memory list nothing ever read, so pressing it changed nothing
/// anywhere — a control that reports success and does not act, which is the
/// shape AGENTS.md rules out for stubs and is no better in an interface. It now
/// goes through `cordial_plugins::enablement`, which keeps the answer in the
/// profile beside the grants and deliberately apart from them: disabling must
/// not revoke, or turning something back on would cost every approval already
/// given, and the cheaper response to that price is to leave a suspect plugin
/// enabled.
///
/// **It takes effect at the next launch, and the page says so.** Nothing here
/// can stop a plugin that is already running: the plugin host is not wired to a
/// running client at all yet, and the shell is a separate process from the
/// instance in any case. A toggle that looked immediate and was not is exactly
/// the small lie this project keeps writing ADRs about, so the wording is the
/// weaker claim.
/// A short, user-facing sentence for one capability, from
/// [`Capability::consequence`].
///
/// **This used to be a second table, and it had already drifted.** It
/// described `flags.write` as "Contribute FastFlag overrides that take effect
/// at the next launch", which is what the capability was called and not what
/// it does — ADR-020 records that the same capability sets
/// `CordialGraphicsBackend` and `CordialPresentMode`, so a user reading that
/// line had been told something technically true and materially misleading.
/// The sentences now live beside the enum, where a variant cannot be added
/// without one and where the install prompt and this page read the same words.
/// The wrapper stays because two call sites want it and a rename in the
/// protocol crate should not reach into widget-building code.
fn capability_description(cap: Capability) -> &'static str {
    cap.consequence()
}

/// A capability switch's subtitle: what granting it does, and — if `denials`
/// has ever recorded this exact plugin trying and failing — the one line that
/// wires `Broker::denials()` to somewhere a person can actually read it.
///
/// **This is the two-minute fix `broker.rs`'s own doc comment describes.**
/// Without it, "not allowed" and "allowed and simply never called yet" look
/// identical: both are a switch sitting off. `denials` only ever records a
/// capability the plugin *asked for and was refused*, so this line is never
/// speculative — it says a call was actually made and actually failed, which
/// is a stronger and more specific fact than the row's own off state already
/// shows.
fn capability_row_subtitle(cap: Capability, refused: bool) -> String {
    if refused {
        format!(
            "{}\n\nCordial has refused this at least once because it was not granted.",
            capability_description(cap)
        )
    } else {
        capability_description(cap).to_string()
    }
}

/// Recompute and set `expander`'s subtitle from what is actually on disk,
/// rather than from whatever a closure happened to capture when the row was
/// built. Both the enable switch and every capability switch below call this
/// after they write, so the summary line never lags behind the file it
/// describes — the same reasoning the single switch this replaced already
/// had, extended to cover more than one control changing the same plugin.
fn refresh_plugin_subtitle(
    expander: &adw::ExpanderRow,
    plugin: &Plugin,
    profile_dir: Option<&PathBuf>,
    enabled: bool,
    tier: Tier,
) {
    expander.set_subtitle(&plugin_row_subtitle(plugin, profile_dir, enabled, tier));
}

/// The summary line under a plugin's name. A development plugin leads with the
/// folder it is loaded from, because that is the one thing that tells two
/// working copies of the same plugin apart.
fn plugin_row_subtitle(plugin: &Plugin, profile_dir: Option<&PathBuf>, enabled: bool, tier: Tier) -> String {
    let granted = profile_dir.map(|dir| grants::load(&grants::path_in(dir))).unwrap_or_default();
    let status = capability_summary(plugin, granted.get(&plugin.manifest.id), enabled);
    if tier == Tier::Development {
        cordial_shell::plugin_listing::dev_subtitle(&plugin.dir.display().to_string(), &status)
    } else {
        status
    }
}

/// One installed plugin's row: enable switch, one capability switch per
/// capability it requested, and a Remove button in the header. Factored out
/// of `build_plugins_page` so the exact same row — grants wiring, remove
/// wiring, everything — is what a freshly installed plugin gets too, rather
/// than a second, drifting copy of this logic living in the install button's
/// callback.
fn build_plugin_row(
    parent: &adw::PreferencesDialog,
    plugin: &Plugin,
    profile_dir: Option<&PathBuf>,
    root: &Path,
    group: &adw::PreferencesGroup,
    tier: Tier,
    consent: Option<&BuiltinConsent>,
) -> adw::ExpanderRow {
    let title = if plugin.manifest.name.is_empty() {
        plugin.manifest.id.clone()
    } else {
        plugin.manifest.name.clone()
    };
    let id = plugin.manifest.id.clone();
    let enabled = profile_dir.is_none_or(|dir| enablement::is_enabled(dir, &id));

    let expander = adw::ExpanderRow::builder()
        .title(title.clone())
        .subtitle(plugin_row_subtitle(plugin, profile_dir, enabled, tier))
        .build();
    expander.set_subtitle_lines(if tier == Tier::Development { 3 } else { 2 });

    // **A plugin that failed says so on its own row.**
    //
    // Without this a plugin whose process will not start looks exactly like
    // one that works and has not done anything yet: the failure reaches a
    // `println!` that a packaged launch has no terminal for, and a line in
    // `plugin.log` that nobody thinks to open.
    //
    // **The pattern is libadwaita's, not GNOME Extensions'.** That app marks a
    // broken extension with an orange gear, which is a coloured version of the
    // control beside it and means nothing to anyone who has not learned it.
    // The documented shape is a symbolic icon in the row's suffix carrying the
    // `error` style class, so it takes the theme's own error colour in both
    // light and dark and in high contrast.
    //
    // **And the message is text, not colour.** The icon says *something* is
    // wrong; the tooltip says what. Colour alone would be unreadable to anyone
    // who cannot distinguish it and invisible to a screen reader, so the icon
    // also carries an accessible label -- `set_tooltip_text` alone is not
    // announced.
    if let Some(dir) = profile_dir {
        let failures = cordial_plugins::health::load(&cordial_plugins::health::path_in(dir));
        if let Some(failure) = failures.get(&id) {
            // **An update waiting for approval is not a failure.** It is the
            // reconciler declining to run a new version on a grant nobody
            // gave it (ADR-038), and the way out is the switches below, so
            // it gets the warning icon and no "Failed:" in front of it.
            let approval = cordial_plugins::health::is_approval_notice(&failure.message);
            let warning = gtk::Image::from_icon_name(if approval {
                "dialog-warning-symbolic"
            } else {
                "dialog-error-symbolic"
            });
            warning.add_css_class(if approval { "warning" } else { "error" });
            warning.set_tooltip_text(Some(&failure.message));
            let label =
                if approval { failure.message.clone() } else { format!("Failed: {}", failure.message) };
            warning.update_property(&[gtk::accessible::Property::Label(&label)]);
            expander.add_suffix(&warning);
        }
    }

    // A freshly installed plugin has never been granted anything (ADR-003's
    // default deny), so this button is reachable — and needed — the moment
    // the row appears, not only after a page reload.
    //
    // Not offered on a built-in one. Its directory is installed alongside the
    // binary and is not the user's to delete; a Remove that failed with a
    // permission error would be a control that looks live and refuses, and the
    // thing the user actually wants there is the switch below.
    if tier == Tier::BuiltIn {
        let tag = gtk::Label::new(Some("Built-in"));
        tag.add_css_class("dim-label");
        tag.add_css_class("caption");
        tag.set_valign(gtk::Align::Center);
        expander.add_suffix(&tag);
    }
    // Marked as what it is, in words: a development folder is not installed
    // anywhere, and a row that looked like the installed ones beside it would
    // suggest an uninstall and an update that do not exist.
    if tier == Tier::Development {
        let tag = gtk::Label::new(Some("Development"));
        tag.add_css_class("accent");
        tag.add_css_class("caption");
        tag.set_valign(gtk::Align::Center);
        expander.add_suffix(&tag);
    }
    // The gear, and only when the plugin declares something to configure —
    // GNOME's Extensions app does the same, and an extension with nothing to
    // set simply has no gear there. A permanently insensitive button would
    // read as broken rather than as "nothing here". ADR-020.
    //
    // Placed before Remove so the order down the row is configure-then-destroy,
    // and so the destructive control stays furthest from the one people press
    // often.
    // **The dialog itself, passed as one.** This used to take a
    // `&impl IsA<gtk::Window>` and downcast it to the preferences window to
    // reach `push_subpage`. That worked only because every caller happened to
    // pass the preferences window under a wider static type -- and it would
    // have failed *silently* the moment one did not, dropping the gear from
    // every plugin row with no error anywhere. An `AdwPreferencesDialog` is
    // not a `GtkWindow` at all, so the migration would have done exactly that.
    {
        let window = parent.clone();
        // `false`: Cordial has no plugin update detection, so nothing can
        // truthfully ask for the accent-coloured gear yet. Passing the literal
        // rather than omitting the argument keeps the state visible at the one
        // call site that will have to change when updates land.
        if let Some(gear) =
            cordial_shell::plugin_preferences::gear_for(&window, plugin, profile_dir, false)
        {
            expander.add_suffix(&gear);
        }
    }

    let remove = gtk::Button::from_icon_name("user-trash-symbolic");
    remove.set_valign(gtk::Align::Center);
    remove.add_css_class("flat");
    remove.set_tooltip_text(Some("Remove this plugin"));
    if tier == Tier::User {
        expander.add_suffix(&remove);
    }
    {
        let window = parent.clone();
        let root = root.to_path_buf();
        let id = id.clone();
        let title = title.clone();
        let group = group.clone();
        let expander = expander.clone();
        let window = window.clone();
        let profile_dir_for_remove = profile_dir.cloned();
        remove.connect_clicked(move |_| {
            // What the *profile* remembers, which uninstalling does not touch:
            // the settings chosen, the capabilities allowed, whether it was
            // switched off. The plugin's own files -- manifest, entry module,
            // assets, the flag layer it wrote -- all live in its installed
            // directory and go with it either way, so none of them are counted
            // here and none of them are what this checkbox is about.
            let footprint = profile_dir_for_remove
                .as_ref()
                .map(|dir| plugin_data::footprint(dir, &id))
                .unwrap_or_default();

            let dialog = adw::AlertDialog::builder()
                .heading(format!("Remove {title}?"))
                .body(if footprint.is_empty() {
                    "Its files are deleted. This profile has nothing saved for it.".to_string()
                } else {
                    "Its files are deleted. What you allowed it to do, and anything it saved, \
                     are kept for this profile — install it again later and it picks up where \
                     it left off."
                        .to_string()
                })
                .build();

            // Only when there is something to delete. A permanently unticked
            // checkbox over nothing reads as a control that does not work,
            // which is the same reason the gear above appears only for a
            // plugin that declares preferences.
            let also_delete = (!footprint.is_empty()).then(|| {
                let label = if footprint.bytes > 0 {
                    format!(
                        "Also delete its settings and permissions ({})",
                        plugin_data::human_bytes(footprint.bytes)
                    )
                } else {
                    // Grants and the off switch are single entries in documents
                    // shared by every plugin, so they weigh nothing worth
                    // quoting -- and a "0 bytes" on the label would read as
                    // "this does nothing".
                    "Also delete its settings and permissions".to_string()
                };
                let check = gtk::CheckButton::with_label(&label);
                // Off by default. The destructive half of a destructive dialog
                // does not get to be pre-ticked.
                check.set_active(false);
                check.set_tooltip_text(Some(
                    "Installing it again will ask for permission from scratch.",
                ));
                check.set_margin_top(6);
                dialog.set_extra_child(Some(&check));
                check
            });
            dialog.add_response("cancel", "Cancel");
            dialog.add_response("remove", "Remove");
            dialog.set_response_appearance("remove", adw::ResponseAppearance::Destructive);
            dialog.set_default_response(Some("cancel"));
            dialog.set_close_response("cancel");

            let root = root.clone();
            let id = id.clone();
            let group = group.clone();
            let expander = expander.clone();
            let profile_for_forget = profile_dir_for_remove.clone();
            dialog.connect_response(None, move |dialog, response| {
                if response == "remove" {
                    match unpack::uninstall(&root, &id) {
                        Ok(()) => group.remove(&expander),
                        Err(e) => eprintln!("shell: could not remove plugin {id}: {e}"),
                    }
                    // After the files, and only if asked. Ordered this way so a
                    // failure to delete the plugin does not silently take the
                    // user's settings with it -- uninstall is the thing they
                    // pressed the button for, and this is the extra.
                    if also_delete.as_ref().is_some_and(|c| c.is_active()) {
                        if let Some(dir) = profile_for_forget.as_ref() {
                            if let Err(e) = plugin_data::forget(dir, &id) {
                                eprintln!("shell: could not delete {id}'s saved data: {e}");
                            }
                        }
                    }
                }
                dialog.close();
            });
            dialog.present(Some(&window));
        });
    }

    // The switch that used to be the whole row is now one child row among
    // several, so switching a plugin off sits beside — and does not
    // disturb — the capability switches it does not revoke.
    let enable_row = adw::SwitchRow::builder().title("Enabled").active(enabled).build();
    // Nothing here can stop a plugin that is already running: the plugin host
    // is not wired to a running client, and the shell is a separate process
    // from the instance in any case. The page used to say so in a paragraph at
    // the top of it; one line on the control it is about is where a user will
    // actually meet it.
    enable_row.set_subtitle("Takes effect the next time you press Roblox.");
    {
        let plugin = plugin.clone();
        let dir = profile_dir.cloned();
        let id = id.clone();
        let expander = expander.clone();
        enable_row.connect_active_notify(move |row| {
            let on = row.is_active();
            if let Some(dir) = &dir {
                if let Err(e) = enablement::set_enabled(dir, &id, on) {
                    // Reported rather than swallowed, and the row is put back
                    // to what is actually on disk: a switch that stays where
                    // the user left it while the file says otherwise is a lie
                    // the user has no way to see.
                    eprintln!("shell: could not record that {id} is {}: {e}", if on { "on" } else { "off" });
                    row.set_active(!on);
                    return;
                }
            }
            refresh_plugin_subtitle(&expander, &plugin, dir.as_ref(), on, tier);
        });
    }
    expander.add_row(&enable_row);

    // One switch per capability the plugin actually requested — offering
    // one for something it never asked for would be a control with nothing
    // to grant. Collected as they are built so a built-in's first-appearance
    // consent prompt, below, can flip them on accept rather than duplicating
    // the grant-and-refresh logic each one already carries in its own
    // `connect_active_notify`.
    let mut cap_rows: Vec<(Capability, adw::SwitchRow)> = Vec::new();
    if plugin.requested.is_empty() {
        expander.add_row(&adw::ActionRow::builder().title("Requests no capabilities").build());
    } else if let Some(dir) = profile_dir {
        let granted_here = grants::load(&grants::path_in(dir)).get(&id).cloned().unwrap_or_default();
        // Read once per row build, the same moment grants and enablement
        // already are — see the Plugins page's own doc comment for why "as of
        // when the window opened" is the posture every control here takes.
        let refused_here = denials::load(&denials::path_in(dir)).get(&id).cloned().unwrap_or_default();
        for &cap in &plugin.requested {
            let cap_row = adw::SwitchRow::builder()
                .title(cap.name())
                .subtitle(capability_row_subtitle(cap, refused_here.contains(&cap)))
                .active(granted_here.contains(&cap))
                .build();
            cap_row.set_subtitle_lines(3);
            expander.add_row(&cap_row);
            cap_rows.push((cap, cap_row.clone()));

            let dir = dir.clone();
            let id = id.clone();
            let plugin = plugin.clone();
            let expander = expander.clone();
            let enable_row = enable_row.clone();
            cap_row.connect_active_notify(move |row| {
                let on = row.is_active();
                if let Err(e) = grants::set(&grants::path_in(&dir), &id, cap, on) {
                    eprintln!("shell: could not record {id}'s {} grant: {e}", cap.name());
                    row.set_active(!on);
                    return;
                }
                if on {
                    // A denial recorded before this grant existed is no
                    // longer telling the user anything true -- the plugin
                    // will succeed the next time it asks -- so it is cleared
                    // the moment the capability is, rather than left to
                    // describe a state that has already changed underneath
                    // it. Best effort: a row that fails to update its own
                    // subtitle text is a cosmetic miss, not a reason to
                    // refuse a grant that was otherwise recorded correctly.
                    if let Err(e) = denials::clear(&denials::path_in(&dir), &id, cap) {
                        eprintln!("shell: could not clear {id}'s recorded {} denial: {e}", cap.name());
                    }
                    row.set_subtitle(&capability_row_subtitle(cap, false));
                }
                refresh_plugin_subtitle(&expander, &plugin, Some(&dir), enable_row.is_active(), tier);
            });
        }
    } else {
        // No resolvable profile directory: there is nowhere a grant could be
        // written, so say that rather than offering switches that could not
        // persist anything a user did with them.
        expander.add_row(
            &adw::ActionRow::builder()
                .title("No profile to grant against")
                .subtitle("This profile's directory could not be resolved.")
                .build(),
        );
    }

    // A built-in does not ask here. It registers, and the one object that
    // owns the question decides when to put it, for every built-in at once.
    if let Some(consent) = consent {
        consent.register(BuiltinEntry {
            plugin: plugin.clone(),
            expander: expander.clone(),
            enable_row: enable_row.clone(),
            cap_rows,
        });
    }

    expander
}

/// One built-in plugin's row, as the first-appearance question needs to see it.
struct BuiltinEntry {
    plugin: Plugin,
    expander: adw::ExpanderRow,
    enable_row: adw::SwitchRow,
    cap_rows: Vec<(Capability, adw::SwitchRow)>,
}

struct ConsentState {
    /// Weak, because the dialog owns the closures that own this state. A
    /// strong reference back would keep Settings alive after it was closed.
    parent: glib::WeakRef<adw::PreferencesDialog>,
    master: adw::SwitchRow,
    profile_dir: Option<PathBuf>,
    entries: RefCell<Vec<BuiltinEntry>>,
    /// Whether a question is on screen. A second one waits for the first.
    showing: Cell<bool>,
}

/// The one owner of every built-in plugin's first-appearance consent question.
///
/// **One owner, because each row asking for itself is what stacked six
/// dialogs.** Every built-in row used to build its own `AlertDialog` as the
/// page was constructed, and the page is constructed when Settings opens, on
/// whichever tab the user came for. A fresh profile therefore met a wall of
/// permission dialogs over the Roblox tab, for plugins it had not looked at,
/// one of which (`fps-flex`) was not even switched on. ADR-021's own argument
/// against the third prompt applies to the fourth: a question put that many
/// times is answered by reflex, which is a dialog that is no longer protecting
/// anything.
///
/// So rows register here and nothing asks until the question is due:
///
/// * only while the Plugins page is the one on screen, because that is where
///   somebody can see what is being asked about;
/// * only while Use Plugins is on, since with it off nothing runs;
/// * only for built-ins that are switched on ([`consent::builtin_due`]), and
///   again when one is switched on later;
/// * and **in a single dialog** for however many are due, never a stack and
///   never a run of them. Allowing is still the user's click, and the dialog
///   says which plugins it covers and how to allow only some.
///
/// ADR-003's default deny is untouched: grants are written only by the allow
/// response, through the same switches the rows already have. ADR-021 records
/// the rule and why shipping the permissions granted was rejected.
#[derive(Clone)]
struct BuiltinConsent(Rc<ConsentState>);

impl BuiltinConsent {
    fn new(
        parent: &adw::PreferencesDialog,
        master: &adw::SwitchRow,
        profile_dir: Option<&PathBuf>,
    ) -> Self {
        Self(Rc::new(ConsentState {
            parent: parent.downgrade(),
            master: master.clone(),
            profile_dir: profile_dir.cloned(),
            entries: RefCell::new(Vec::new()),
            showing: Cell::new(false),
        }))
    }

    fn register(&self, entry: BuiltinEntry) {
        // Switching a built-in on is the moment its question may become due,
        // and the only one for a plugin that ships off.
        let weak = Rc::downgrade(&self.0);
        entry.enable_row.connect_active_notify(move |_| offer_soon(&weak));
        self.0.entries.borrow_mut().push(entry);
    }

    /// Connect the moments the question can become due. Called once, after
    /// every row has registered.
    fn wire(&self, parent: &adw::PreferencesDialog) {
        // Held strongly by the dialog's own handlers, which is what keeps this
        // state alive for exactly as long as Settings is.
        let strong = self.clone();
        parent.connect_visible_page_name_notify(move |_| offer_soon(&Rc::downgrade(&strong.0)));
        // Settings opened straight onto the Plugins page names it visible
        // before it is on screen, so the first look happens at map.
        let strong = self.clone();
        parent.connect_map(move |_| offer_soon(&Rc::downgrade(&strong.0)));
        let weak = Rc::downgrade(&self.0);
        self.0.master.connect_active_notify(move |_| offer_soon(&weak));
    }

    /// Put the question, if it is due and nothing else is on screen.
    fn offer(&self) {
        let state = &self.0;
        if state.showing.get() {
            return;
        }
        // Nowhere to record having asked, and nowhere to grant into: the same
        // posture the capability switches take for an unresolvable profile.
        let Some(dir) = &state.profile_dir else { return };
        let Some(parent) = state.parent.upgrade() else { return };
        if !parent.is_mapped()
            || parent.visible_page_name().as_deref() != Some("plugins")
            || !state.master.is_active()
        {
            return;
        }

        let seen_path = consent::seen_path_in(dir);
        let granted = grants::load(&grants::path_in(dir));
        let none = BTreeSet::new();
        let entries = state.entries.borrow();
        let due: Vec<(usize, consent::Prompt)> = entries
            .iter()
            .enumerate()
            .filter_map(|(i, e)| {
                let id = &e.plugin.manifest.id;
                consent::builtin_due(
                    &e.plugin,
                    e.enable_row.is_active(),
                    granted.get(id).unwrap_or(&none),
                    consent::has_been_asked(&seen_path, id),
                )
                .map(|prompt| (i, prompt))
            })
            .collect();
        if due.is_empty() {
            return;
        }

        let prompts: Vec<consent::Prompt> = due.iter().map(|(_, p)| p.clone()).collect();
        let (heading, body) = builtin_consent_text(&prompts);
        let dialog = adw::AlertDialog::builder().heading(heading).body(body).build();
        dialog.add_response("skip", "Not now");
        dialog.add_response("allow", "Allow");
        dialog.set_response_appearance("allow", adw::ResponseAppearance::Suggested);
        // The safe answer survives Escape, exactly as it does for a user
        // install: ADR-003's default deny has to hold even when the dialog is
        // dismissed rather than answered.
        dialog.set_default_response(Some("skip"));
        dialog.set_close_response("skip");

        // **Recorded when it is asked, not when it is answered.** Recording in
        // the response handler asked again on every visit whenever the user
        // closed Settings with the question open, and flipping a capability
        // switch is not an answer to it. A declined question grants nothing and
        // simply does not nag.
        let ids: Vec<&str> =
            due.iter().map(|(i, _)| entries[*i].plugin.manifest.id.as_str()).collect();
        for id in &ids {
            if let Err(e) = consent::mark_asked(&seen_path, id) {
                eprintln!("shell: could not record that {id} has been asked about: {e}");
            }
        }
        println!("  shell: consent dialog presented for built-ins {ids:?}");

        state.showing.set(true);
        let indices: Vec<usize> = due.iter().map(|(i, _)| *i).collect();
        let this = self.clone();
        let dir = dir.clone();
        dialog.connect_response(None, move |dialog, response| {
            if response == "allow" {
                // Each row's own `connect_active_notify` already does exactly
                // what accepting means -- write the grant, clear any stale
                // denial, refresh the summary -- so flipping the switch is the
                // grant, not a shortcut around it.
                let entries = this.0.entries.borrow();
                for &i in &indices {
                    let e = &entries[i];
                    for (_, row) in &e.cap_rows {
                        row.set_active(true);
                    }
                    refresh_plugin_subtitle(
                        &e.expander,
                        &e.plugin,
                        Some(&dir),
                        e.enable_row.is_active(),
                        Tier::BuiltIn,
                    );
                }
            }
            this.0.showing.set(false);
            dialog.close();
            // Something may have been switched on while this was up.
            offer_soon(&Rc::downgrade(&this.0));
        });
        drop(entries);
        dialog.present(Some(&parent));
    }
}

/// Run [`BuiltinConsent::offer`] once the handler that asked has returned, so a
/// switch or a page change finishes before a dialog goes up over it.
fn offer_soon(state: &std::rc::Weak<ConsentState>) {
    let weak = state.clone();
    glib::idle_add_local_once(move || {
        if let Some(state) = weak.upgrade() {
            BuiltinConsent(state).offer();
        }
    });
}

/// The heading and body of the first-appearance dialog for the built-ins that
/// are due: a single plugin gets its own wording, several share one dialog.
fn builtin_consent_text(prompts: &[consent::Prompt]) -> (String, String) {
    if let [one] = prompts {
        return (one.heading(), consent_body_for_builtin(one));
    }
    let mut body = String::new();
    for prompt in prompts {
        body.push_str(&prompt.name);
        body.push('\n');
        for effect in &prompt.effects {
            body.push_str("• ");
            body.push_str(effect.description);
            body.push('\n');
        }
        body.push('\n');
    }
    body.push_str(
        "These come with Cordial. Each one's own Enabled switch below governs whether it runs \
         at all, separately from this — allowing something here does not turn it on, and \
         refusing it does not turn it off. Allow covers every plugin listed. To allow only \
         some, choose Not now and use the switches on each plugin's row. You can change any \
         of these permissions at any time.",
    );
    ("Built-in plugins will be able to:".to_string(), body)
}

/// The body of a built-in's first-appearance prompt: the same itemised
/// effects `consent_body` lists for a user install, closed with a line that
/// is actually true of a built-in.
///
/// **Why this is not `consent_body`.** `Prompt::footer` says "It starts
/// switched off" whenever the plugin has code — right for something a user
/// just chose to install, and wrong here: a built-in ships enabled by default
/// unless it is one of `enablement::SHIPS_DISABLED`, and by the time this
/// profile's Plugins page is first opened it may already have been running,
/// silently denied, for as long as the profile has existed. Reusing that
/// sentence verbatim would tell the user something false about a plugin that
/// might be running at that exact moment — the failure AGENTS.md's rule about
/// a comment that lies exists to rule out, applied here to a dialog instead.
fn consent_body_for_builtin(prompt: &consent::Prompt) -> String {
    let mut out = String::new();
    for effect in &prompt.effects {
        out.push_str("• ");
        out.push_str(effect.description);
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(
        "This comes with Cordial. Its own Enabled switch below governs whether it runs at all, \
         separately from this — allowing something here does not turn it on, and refusing it \
         does not turn it off. You can change any of these permissions at any time.",
    );
    out
}

/// "Install a plugin" — a `.tar.zst` picked from disk, unpacked the same
/// hardened way an index install would be (ADR-014), with no index involved.
///
/// This is the piece that used to be missing entirely: `cordial-plugins`
/// shipped a fully tested unpacker (`unpack::install_local`) that nothing in
/// the shell ever called, so "installing a plugin" meant unpacking a `tar`
/// archive by hand into `~/.local/share/cordial/plugins/` — which is not a
/// user-facing installer, it is the absence of one. Fetching from a remote
/// index — the marketplace half of ADR-014 — still needs a network fetcher
/// this change does not add; this is the half that was reachable without one.
/// `parent` and `dialog` are both here on purpose and are not interchangeable.
/// `GtkFileDialog` needs a real `GtkWindow` to be modal against; the plugin
/// rows need the `AdwPreferencesDialog` because that is what owns the subpages
/// a plugin's gear pushes. An `AdwDialog` is not a `GtkWindow`, so one handle
/// cannot serve both.
fn build_install_group(
    parent: &impl IsA<gtk::Window>,
    dialog: &adw::PreferencesDialog,
    root: &Path,
    profile_dir: Option<PathBuf>,
    installed_group: &adw::PreferencesGroup,
) -> adw::PreferencesGroup {
    let row_dialog = dialog.clone();
    let group = adw::PreferencesGroup::builder()
        .title("Install from a file")
        .description("Installing a plugin does not allow it to do anything. You choose that afterwards.")
        .build();

    let row = adw::ActionRow::builder().title("Plugin archive (.tar.zst)").build();
    row.set_subtitle_lines(3);
    let button = gtk::Button::with_label("Choose file…");
    button.set_valign(gtk::Align::Center);
    row.add_suffix(&button);

    let window = parent.as_ref().clone();
    let root = root.to_path_buf();
    let installed_group = installed_group.clone();
    let row_for_status = row.clone();
    button.connect_clicked(move |_| {
        let picker_window = window.clone();
        let window = window.clone();
        let root = root.clone();
        let profile_dir = profile_dir.clone();
        let installed_group = installed_group.clone();
        let row = row_for_status.clone();
        let row_dialog = row_dialog.clone();
        choose_file(&picker_window, "Choose a plugin archive (.tar.zst)", false, move |path| {
            let bytes = match std::fs::read(&path) {
                Ok(b) => b,
                Err(e) => {
                    row.set_subtitle(&format!("Could not read {}: {e}", path.display()));
                    return;
                }
            };
            match unpack::install_local(&bytes, &root) {
                Ok((plugin, _dir)) => {
                    // ADR-021's first consent rule, and the one the other two
                    // depend on: a plugin with nothing to run and nothing it
                    // could reach is installed without interrupting anybody.
                    // If every import prompts, the prompt means nothing by the
                    // third one — and then it is not protecting the install
                    // that mattered.
                    match consent::verdict(&plugin) {
                        consent::Verdict::Silent => {
                            row.set_subtitle(&format!(
                                "Installed {}. It contains no code and asks for no permissions.",
                                display_name(&plugin)
                            ));
                        }
                        consent::Verdict::Ask(prompt) => {
                            let dialog = adw::AlertDialog::builder()
                                .heading(prompt.heading())
                                .body(consent_body(&prompt))
                                .build();
                            dialog.add_response("skip", "Not now");
                            dialog.add_response("allow", "Allow");
                            dialog.set_response_appearance("allow", adw::ResponseAppearance::Suggested);
                            // The safe answer is the default and the close
                            // action, so dismissing the dialog grants nothing
                            // — ADR-003's default deny has to survive somebody
                            // pressing Escape.
                            dialog.set_default_response(Some("skip"));
                            dialog.set_close_response("skip");

                            let profile_for_dialog = profile_dir.clone();
                            let id = plugin.manifest.id.clone();
                            let requested: Vec<_> = plugin.requested.iter().copied().collect();
                            let row_for_dialog = row.clone();
                            let name = display_name(&plugin);
                            dialog.connect_response(None, move |dialog, response| {
                                if response == "allow" {
                                    if let Some(profile_dir) = profile_for_dialog.as_ref() {
                                        let path = grants::path_in(profile_dir);
                                        for cap in &requested {
                                            if let Err(e) = grants::set(&path, &id, *cap, true) {
                                                eprintln!(
                                                    "shell: could not record {id}'s {} grant: {e}",
                                                    cap.name()
                                                );
                                            }
                                        }
                                    }
                                    row_for_dialog.set_subtitle(&format!(
                                        "Installed {name} and allowed what it asked for. It is \
                                         switched off until you turn it on."
                                    ));
                                } else {
                                    row_for_dialog.set_subtitle(&format!(
                                        "Installed {name}. It was allowed nothing; choose what \
                                         it may do on the Plugins page."
                                    ));
                                }
                                dialog.close();
                            });
                            dialog.present(Some(&window));
                        }
                    }
                    park_new_plugin_disabled(profile_dir.as_ref(), &plugin);
                    let new_row = build_plugin_row(
                        &row_dialog,
                        &plugin,
                        profile_dir.as_ref(),
                        &root,
                        &installed_group,
                        Tier::User,
                        None,
                    );
                    installed_group.add(&new_row);
                }
                Err(e) => row.set_subtitle(&format!("Could not install {}: {e}", path.display())),
            }
        });
    });

    group.add(&row);
    group
}

/// The confirmation text for a marketplace install: every step the resolver
/// chose, dependencies included, and exactly what each one would be granted.
///
/// Built once, before the dialog exists, and never held onto — ADR-014 is
/// explicit that "resolution and approval are two calls, not one" because a
/// user cannot approve a plan they have not been shown, and this is the
/// showing. What actually grants anything is the dialog's response handler
/// below, which resolves a second time once the user has agreed, rather than
/// carrying this borrow of the index across the time a modal dialog is open.
fn plan_confirmation_text(plan: &resolve::Plan<'_>) -> String {
    let mut out = String::new();
    for step in &plan.steps {
        out.push_str(&format!("{} {}\n", step.id, step.version));
        if step.capabilities.is_empty() {
            out.push_str("    Asks for no permissions.\n");
        }
        // The sentences, not the wire names. A dialog reading "requests:
        // flags.write, presence.set" is accurate, unreadable, and answered
        // yes by everybody — ADR-021 argues the wording is the whole job, and
        // `Capability::consequence` is where it is kept so it cannot drift
        // from the enum.
        for cap in &step.capabilities {
            out.push_str("    • ");
            out.push_str(cap.consequence());
            out.push('\n');
        }
        out.push('\n');
    }
    format!(
        "Installing this grants each plugin below exactly what is listed, in this profile only. \
         Nothing is granted anywhere else, and nothing is granted at all if you cancel. Anything \
         with code in it starts switched off.\n\n{}",
        out.trim_end()
    )
}

/// A plugin's display name, falling back to its id — the same fallback the
/// consent prompt makes, kept in one place so a row and a dialog cannot
/// disagree about what a plugin is called.
fn display_name(plugin: &Plugin) -> String {
    if plugin.manifest.name.is_empty() {
        plugin.manifest.id.clone()
    } else {
        plugin.manifest.name.clone()
    }
}

/// The body of the install prompt for one plugin: what it will be able to do,
/// in sentences, and the line saying it starts switched off.
///
/// Pure, so it can be tested without a display connection — the dialog around
/// it cannot be, and the part worth testing is the text.
fn consent_body(prompt: &consent::Prompt) -> String {
    let mut out = String::new();
    for effect in &prompt.effects {
        out.push_str("• ");
        out.push_str(effect.description);
        out.push('\n');
    }
    if !out.is_empty() {
        out.push('\n');
    }
    out.push_str(prompt.footer());
    out
}

/// Record that a freshly installed plugin with code starts switched off.
///
/// **Consent and enablement are two acts, and this is the second one not
/// happening.** Before this, an install dialog's OK button both granted the
/// capabilities and — through `enablement`'s "absence means enabled" — started
/// the process at the next launch, which is one act wearing the clothes of
/// two. Data-only plugins are left absent, and therefore on: there is nothing
/// to start, and a switch with no argument behind it is worse than no switch.
fn park_new_plugin_disabled(profile_dir: Option<&PathBuf>, plugin: &Plugin) {
    if !consent::starts_disabled(plugin) {
        return;
    }
    let Some(profile_dir) = profile_dir else { return };
    if let Err(e) = enablement::set_enabled(profile_dir, &plugin.manifest.id, false) {
        eprintln!("shell: could not park {} as disabled: {e}", plugin.manifest.id);
    }
}

/// One entry a marketplace index offers: what it is, what installing it (and
/// whatever it depends on) would request, and an Install button that runs the
/// whole ADR-014 pipeline — resolve, show the plan, grant what was shown,
/// fetch, and unpack through `cordial_plugins::unpack::install`.
///
/// `index_dir` is re-read into a fresh [`LocalFileSource`] inside the click
/// handler rather than the row holding one: the source is cheap to build
/// again and doing so avoids threading a borrow of `opened.index` through a
/// GTK callback that outlives the button press that created it.
fn build_marketplace_entry_row(
    parent: &impl IsA<gtk::Window>,
    dialog: &adw::PreferencesDialog,
    opened: &Rc<marketplace::Opened>,
    entry: &Entry,
    index_dir: &Path,
    root: &Path,
    profile_dir: Option<&PathBuf>,
    installed_group: &adw::PreferencesGroup,
) -> adw::ActionRow {
    let row_dialog = dialog.clone();
    let title = if entry.name.is_empty() { entry.id.clone() } else { entry.name.clone() };
    let requests = if entry.capabilities.is_empty() {
        "Requests no capabilities".to_string()
    } else {
        format!(
            "Requests: {}",
            entry.capabilities.iter().map(|c| c.name()).collect::<Vec<_>>().join(", ")
        )
    };
    let deps = if entry.dependencies.is_empty() {
        String::new()
    } else {
        format!(
            "\nDepends on: {}",
            entry.dependencies.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(", ")
        )
    };
    let row = adw::ActionRow::builder()
        .title(format!("{title} {}", entry.version))
        .subtitle(format!("{requests}{deps}"))
        .build();
    row.set_subtitle_lines(4);

    let install = gtk::Button::with_label("Install");
    install.set_valign(gtk::Align::Center);
    row.add_suffix(&install);

    if !opened.verified {
        // The refusal `marketplace::install` itself makes, said up front
        // rather than only after a click: a button that looks live and then
        // reports a refusal is the small lie AGENTS.md keeps finding here.
        install.set_sensitive(false);
        install.set_tooltip_text(Some(
            "Refused: this index's signature has not been checked against a configured key.",
        ));
        return row;
    }
    let Some(profile_dir) = profile_dir.cloned() else {
        install.set_sensitive(false);
        install.set_tooltip_text(Some("No profile to grant against."));
        return row;
    };

    let window = parent.as_ref().clone();
    let opened = opened.clone();
    let entry_id = entry.id.clone();
    let entry_version = entry.version.clone();
    let index_dir = index_dir.to_path_buf();
    let root = root.to_path_buf();
    let installed_group = installed_group.clone();
    let row_for_status = row.clone();
    install.connect_clicked(move |button| {
        // Pinned to exactly the version the user clicked on, not a caret
        // range: the row they are looking at names one version, and `^`
        // would let the resolver silently choose a newer one that was not
        // what was shown.
        let wanted = vec![manifest::Dependency::new(&entry_id, &format!("={entry_version}")).unwrap()];

        let body = match resolve::resolve(&opened.index, &wanted) {
            Ok(plan) => plan_confirmation_text(&plan),
            Err(e) => {
                row_for_status.set_subtitle(&format!("Cannot resolve: {e}"));
                return;
            }
        };

        let dialog = adw::AlertDialog::builder()
            .heading(format!("Install {entry_id} {entry_version}?"))
            .body(body)
            .build();
        dialog.add_response("cancel", "Cancel");
        dialog.add_response("install", "Install and approve");
        dialog.set_response_appearance("install", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");

        let opened = opened.clone();
        let wanted = wanted.clone();
        let entry_id = entry_id.clone();
        let index_dir = index_dir.clone();
        let root = root.clone();
        let profile_dir = profile_dir.clone();
        let installed_group = installed_group.clone();
        let window = window.clone();
        let row_for_status = row_for_status.clone();
        let button = button.clone();
        let row_dialog = row_dialog.clone();
        // The closure consumes its copy, and `present` below still needs one.
        let present_parent = window.clone();
        dialog.connect_response(None, move |dialog, response| {
            if response == "install" {
                // Resolved again, now that the user has agreed to the plan
                // shown above — see `plan_confirmation_text`'s doc comment
                // for why this is a second call rather than the same `Plan`
                // carried across the dialog.
                match resolve::resolve(&opened.index, &wanted) {
                    Ok(plan) => {
                        let grants_path = grants::path_in(&profile_dir);
                        for step in &plan.steps {
                            for cap in &step.capabilities {
                                if let Err(e) = grants::set(&grants_path, &step.id, *cap, true) {
                                    eprintln!(
                                        "shell: could not record {}'s {} grant: {e}",
                                        step.id,
                                        cap.name()
                                    );
                                }
                            }
                        }
                        let granted = grants::load(&grants_path);
                        let source = LocalFileSource::new(&index_dir);
                        match marketplace::install(&source, &opened, &wanted, &granted, &root) {
                            Ok(dirs) if dirs.is_empty() => {
                                row_for_status.set_subtitle(&format!(
                                    "{entry_id} is already installed at this version."
                                ));
                            }
                            Ok(dirs) => {
                                for dir in &dirs {
                                    let Ok(text) = std::fs::read_to_string(dir.join("plugin.json"))
                                    else {
                                        continue;
                                    };
                                    let Ok(plugin) = manifest::parse(&text, dir) else { continue };
                                    // The plan above granted what it listed;
                                    // starting the process is the separate
                                    // act, and it is the user's.
                                    park_new_plugin_disabled(Some(&profile_dir), &plugin);
                                    let new_row = build_plugin_row(
                                        &row_dialog,
                                        &plugin,
                                        Some(&profile_dir),
                                        &root,
                                        &installed_group,
                                        Tier::User,
                                        None,
                                    );
                                    installed_group.add(&new_row);
                                }
                                button.set_sensitive(false);
                                button.set_label("Installed");
                            }
                            Err(e) => {
                                eprintln!("shell: marketplace install of {entry_id} failed: {e}");
                                row_for_status.set_subtitle(&format!("Install failed: {e}"));
                            }
                        }
                    }
                    Err(e) => row_for_status.set_subtitle(&format!("Cannot resolve: {e}")),
                }
            }
            dialog.close();
        });
        dialog.present(Some(&present_parent));
    });

    row
}

/// "Marketplace" — browsing and installing from an index source, per
/// ADR-014's design and the seam it deliberately leaves open.
///
/// **No index is configured by default, and no key is either.** ADR-014
/// declines to name a host or ship a signing key — see
/// `cordial_plugins::sign` and `cordial_plugins::source` for why — so there is
/// nothing here to point at until the user supplies a directory of their own:
/// a local checkout of an index repository (`index.json`, an optional
/// `index.json.minisig`, and an `archives/` directory), exactly what
/// ADR-014 already designs an index to be. Pointing this at a directory with
/// no key configured still lists what it offers, because a user cannot decide
/// whether to trust something they cannot see; every Install button stays
/// refused, with the reason stated on it, until a key is set and verifies.
///
/// Two groups rather than one, because they change on different occasions:
/// configuration (the directory, the key) changes rarely, and the listing is
/// rebuilt every time "Check for plugins" is pressed. Rebuilding the whole
/// page on every refresh would also discard whatever the user had just typed
/// into the other group.
fn build_marketplace_groups(
    parent: &impl IsA<gtk::Window>,
    dialog: &adw::PreferencesDialog,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
    root: &Path,
    profile_dir: Option<PathBuf>,
    installed_group: &adw::PreferencesGroup,
) -> (adw::PreferencesGroup, adw::PreferencesGroup) {
    let row_dialog = dialog.clone();
    let config_group = adw::PreferencesGroup::builder()
        .title("Marketplace")
        .description(
            "Cordial comes with no marketplace. Point this at a folder holding an index.json \
             to browse one. Without a key you can look but not install.",
        )
        .build();

    let dir_row = adw::ActionRow::builder()
        .title("Index directory")
        .subtitle(
            config
                .borrow()
                .marketplace_index_dir
                .as_ref()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|| "Not set".to_string()),
        )
        .build();
    let choose = gtk::Button::with_label("Choose…");
    choose.set_valign(gtk::Align::Center);
    dir_row.add_suffix(&choose);
    config_group.add(&dir_row);
    {
        let window = parent.as_ref().clone();
        let config = config.clone();
        let config_path = config_path.clone();
        let dir_row = dir_row.clone();
        choose.connect_clicked(move |_| {
            let config = config.clone();
            let config_path = config_path.clone();
            let dir_row = dir_row.clone();
            choose_file(&window, "Choose an index directory", true, move |path| {
                dir_row.set_subtitle(&path.display().to_string());
                config.borrow_mut().marketplace_index_dir = Some(path);
                persist(&config, &config_path);
            });
        });
    }

    let key_row = adw::EntryRow::builder().title("Trusted public key (minisign, base64)").build();
    key_row.set_text(&config.borrow().marketplace_public_key.clone().unwrap_or_default());
    config_group.add(&key_row);
    {
        let config = config.clone();
        let config_path = config_path.clone();
        key_row.connect_changed(move |row| {
            let text = row.text().to_string();
            config.borrow_mut().marketplace_public_key =
                if text.trim().is_empty() { None } else { Some(text) };
            persist(&config, &config_path);
        });
    }

    let status_row = adw::ActionRow::builder()
        .title("Nothing checked yet")
        .subtitle("Press \"Check for plugins\" to fetch the index.")
        .build();
    status_row.set_subtitle_lines(3);
    let check = gtk::Button::with_label("Check for plugins");
    check.set_valign(gtk::Align::Center);
    status_row.add_suffix(&check);
    config_group.add(&status_row);

    let listing_group = adw::PreferencesGroup::builder()
        .title("Available")
        .description("What the index above currently lists. Empty until you press \"Check for plugins\".")
        .build();
    let listing_rows: Rc<RefCell<Vec<adw::ActionRow>>> = Rc::new(RefCell::new(Vec::new()));

    {
        let window = parent.as_ref().clone();
        let config = config.clone();
        let root = root.to_path_buf();
        let profile_dir = profile_dir.clone();
        let installed_group = installed_group.clone();
        let listing_group = listing_group.clone();
        let listing_rows = listing_rows.clone();
        let status_row = status_row.clone();
        check.connect_clicked(move |_| {
            for row in listing_rows.borrow_mut().drain(..) {
                listing_group.remove(&row);
            }
            let Some(index_dir) = config.borrow().marketplace_index_dir.clone() else {
                status_row.set_title("No index directory set");
                status_row.set_subtitle("Choose one above first.");
                return;
            };
            let key_text = config.borrow().marketplace_public_key.clone();
            let source = LocalFileSource::new(&index_dir);
            let trust_key = match key_text.as_deref().map(str::trim) {
                Some(t) if !t.is_empty() => match sign::parse_key(t) {
                    Ok(k) => Some(k),
                    Err(e) => {
                        status_row.set_title("Public key does not parse");
                        status_row.set_subtitle(&e.to_string());
                        return;
                    }
                },
                _ => None,
            };
            let trust = match &trust_key {
                Some(k) => marketplace::Trust::Key(k),
                None => marketplace::Trust::Unconfigured,
            };
            let opened = match marketplace::open(&source, trust) {
                Ok(o) => o,
                Err(e) => {
                    status_row.set_title("Could not open the index");
                    status_row.set_subtitle(&e.to_string());
                    return;
                }
            };

            let n = opened.index.entries.len();
            status_row.set_title(&format!("{n} release{} listed", if n == 1 { "" } else { "s" }));
            status_row.set_subtitle(if opened.verified {
                "Signature verified against the configured key."
            } else {
                "Not verified — no key is configured, or none was given. Installing is refused \
                 until one is set and verifies."
            });

            let opened = Rc::new(opened);
            for entry in &opened.index.entries {
                let row = build_marketplace_entry_row(
                    &window,
                    &row_dialog,
                    &opened,
                    entry,
                    &index_dir,
                    &root,
                    profile_dir.as_ref(),
                    &installed_group,
                );
                listing_group.add(&row);
                listing_rows.borrow_mut().push(row);
            }
        });
    }

    (config_group, listing_group)
}

/// "Plugins" — a master switch, then what is installed, in the two tiers that
/// actually exist on disk.
///
/// **Modelled on GNOME's Extensions app, deliberately.** It solves the same
/// problem with the same materials: one switch that governs the lot with a
/// one-line caveat under it, System and User-Installed as separate lists, a
/// switch on every entry, and browsing for more somewhere else entirely. What
/// was here before was four groups deep in a page that opened with a paragraph
/// about which document enablement is stored in and which ADR decided that.
///
/// **Everything greys out rather than disappearing when the master switch is
/// off.** Hiding the lists would leave somebody unable to see what they have
/// installed, or to find the one plugin they wanted to check on, without first
/// turning plugins back on — and the state they are trying to reason about is
/// exactly the one where plugins are off.
/// Returns the page, the Installed group and the master switch, because "Get
/// Plugins" has to add a row to that exact group the moment an install
/// succeeds, and every group added to the page afterwards has to be governed
/// by that switch too. Handing the group
/// back is what keeps one `build_plugin_row` serving both — the alternative
/// this project has already been bitten by is a second, similar-looking row
/// built in the installer's callback that drifts from this one.
struct PluginsPage {
    page: adw::PreferencesPage,
    /// Holds installed and development plugins alike.
    installed: adw::PreferencesGroup,
    master: adw::SwitchRow,
}

/// Make `group` follow the "Use Plugins" switch: insensitive whenever it is
/// off, now and for any row added to the group later.
///
/// **A binding, not a closure that walks a list.** The switch used to grey two
/// groups by calling `set_sensitive` on them from its own handler, and every
/// group added to the page afterwards (installing from a file, the
/// marketplace, the development folders, the runtime download) was left out
/// because nobody remembered to extend the list: with plugins off, the page
/// still offered to install one. Sensitivity is inherited by a group's rows,
/// so governing the group covers a row added after the page is built.
fn govern(master: &adw::SwitchRow, group: &impl IsA<gtk::Widget>) {
    master.bind_property("active", group, "sensitive").sync_create().build();
}

fn build_plugins_page(
    parent: &adw::PreferencesDialog,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
) -> PluginsPage {
    let page = adw::PreferencesPage::builder()
        .title("Plugins")
        .name("plugins")
        .icon_name("application-x-addon-symbolic")
        .build();

    let root = manifest::plugin_root();
    let system_root = manifest::system_plugin_root();
    let (system, user, shadowed) = discover_tiers(&system_root, &root);

    let profile_name = config.borrow().profile.clone();
    // A profile whose name will not resolve has no grants and no enablement
    // file to read, and the page still has to render. `None` here means every
    // row shows nothing allowed, which is what such a profile would in fact
    // give a plugin.
    let profile_dir = cordial_shell::profile::dir(&profile_name).ok();

    // ---- the master switch ------------------------------------------------
    // Named on the page, because permissions are per profile and the page gave
    // no sign of which one it meant. Somebody who allowed FPS Flex everything
    // it asked for under one profile, then opened this window under another,
    // was told "you have not allowed it to do anything yet" -- true, and
    // indistinguishable from the grant having failed. Grants stopped being
    // global on purpose; saying so costs one line.
    let master_group = adw::PreferencesGroup::builder()
        .description(format!(
            "What you allow here applies to the {profile_name} profile. Other profiles decide separately."
        ))
        .build();
    let master = adw::SwitchRow::builder()
        .title("Use Plugins")
        // GNOME's register, and the same honesty: a consequence the user can
        // weigh in one line. Not a promise that plugins are dangerous, and not
        // silence either.
        .subtitle("Plugins can cause performance and stability issues.")
        .active(profile_dir.as_ref().is_none_or(|d| enablement::plugins_allowed(d)))
        .build();
    master_group.add(&master);
    page.add(&master_group);

    // ---- the interpreter, when the host has none ---------------------------
    //
    // **Shown only when it is missing**, because a row that is always there
    // asking you to download something is noise on every other machine. Arch
    // packages `deno`, as an optional dependency of Cordial; Fedora and Debian have
    // no such package, and inside the Flatpak there is no host to install one
    // on at all -- so for most installs this row is the only route a plugin
    // has to ever run. See `cordial_update::deno`.
    if !cordial_plugins::sandbox::interpreter_present() {
        let group = adw::PreferencesGroup::builder().title("Plugin runtime").build();
        let row = adw::ActionRow::builder()
            .title("Deno is not installed")
            .subtitle("Plugins are Deno programs. Cordial can fetch it, about 39 MB, once.")
            .build();
        let button = gtk::Button::with_label("Download");
        button.add_css_class("suggested-action");
        button.set_valign(gtk::Align::Center);
        row.add_suffix(&button);
        group.add(&row);
        govern(&master, &group);
        page.add(&group);

        let row_for_click = row.clone();
        button.connect_clicked(move |button| {
            let Some(dir) = cordial_plugins::sandbox::managed_deno_dir() else {
                row_for_click.set_subtitle("There is no data directory to install into.");
                return;
            };
            button.set_sensitive(false);
            // **On this thread, pumping, rather than on a worker.**
            // `install.rs` states the house position for the 115 MB engine
            // extraction: the calling thread is the one GTK draws on, and a
            // worker plus the two states it needs costs more than the freeze
            // -- "if that stops being true, this is the place to move". A
            // network download of 39 MB does cross that line for *progress*,
            // because it is seconds on this connection and minutes on a bad
            // one, but not for a worker: pumping the main context from inside
            // the progress callback keeps the window drawing without a second
            // state machine to get wrong.
            let row = row_for_click.clone();
            let mut progress = move |done: u64, total: Option<u64>| {
                const MB: u64 = 1024 * 1024;
                row.set_subtitle(&match total {
                    Some(t) if t > 0 => format!("Downloading — {} of {} MB", done / MB, t / MB),
                    _ => format!("Downloading — {} MB", done / MB),
                });
                let ctx = glib::MainContext::default();
                for _ in 0..16 {
                    if !ctx.iteration(false) {
                        break;
                    }
                }
            };
            match cordial_update::deno::install(&dir, &mut progress) {
                Ok(path) => {
                    row_for_click.set_title("Deno is installed");
                    row_for_click.set_subtitle(&format!(
                        "{}. A running client starts the plugins that were waiting for it within a few seconds; no restart needed.",
                        path.display()
                    ));
                    button.set_visible(false);
                }
                Err(why) => {
                    // Named, not "download failed": the reasons are a refused
                    // URL, a hash that did not match and no disk, and they
                    // want different things done about them.
                    row_for_click.set_subtitle(&format!("Could not install it — {why}"));
                    button.set_sensitive(true);
                }
            }
        });
    }

    // ---- built-in ---------------------------------------------------------
    let builtin_group = adw::PreferencesGroup::builder().title("Built-In").build();
    let consent = BuiltinConsent::new(parent, &master, profile_dir.as_ref());
    if system.is_empty() {
        // Said rather than left as an empty group, and said without naming the
        // path: a user who has never installed Cordial from a package has no
        // built-in plugins and does not need to know where they would live.
        builtin_group.add(&adw::ActionRow::builder().title("None").build());
    } else {
        for plugin in &system {
            let row = build_plugin_row(
                parent,
                plugin,
                profile_dir.as_ref(),
                &system_root,
                &builtin_group,
                Tier::BuiltIn,
                Some(&consent),
            );
            builtin_group.add(&row);
        }
    }
    consent.wire(parent);

    // ---- user-installed, and the folders being developed ------------------
    //
    // One list. A plugin loaded from a working folder has a switch, permissions
    // and a health line like any other, and a person looking for it does not
    // know it is kept somewhere different. It sits after the installed ones and
    // says "Development" on its row.
    let user_group = adw::PreferencesGroup::builder().title("Installed").build();
    let taken: BTreeSet<String> =
        system.iter().chain(user.iter()).map(|p| p.manifest.id.clone()).collect();
    let development =
        cordial_shell::plugin_listing::dev_entries(&config.borrow().unpacked_plugins, &taken);
    let listing = cordial_shell::plugin_listing::merge(user, development);
    if listing.is_empty() {
        user_group.add(&adw::ActionRow::builder().title("None yet").build());
    }
    for item in &listing {
        match item {
            cordial_shell::plugin_listing::Listed::Installed(plugin) => {
                let row = build_plugin_row(
                    parent,
                    plugin,
                    profile_dir.as_ref(),
                    &root,
                    &user_group,
                    Tier::User,
                    None,
                );
                user_group.add(&row);
            }
            cordial_shell::plugin_listing::Listed::Development(entry) => {
                let row = build_development_row(
                    parent,
                    &config,
                    &config_path,
                    profile_dir.as_ref(),
                    entry,
                    &user_group,
                );
                user_group.add(&row);
            }
        }
    }

    // A user plugin that was dropped for sharing a built-in id is the one thing
    // on this page a user cannot see the cause of: the plugin is on disk, it
    // parses, and it is simply not in either list. `flags::collect` reports the
    // same collision on stdout, which is no use to somebody in a settings
    // window.
    for id in &shadowed {
        user_group.add(
            &adw::ActionRow::builder()
                .title(id.clone())
                .subtitle("Not used: a built-in plugin already has this name. Built-in plugins can be switched off, but not replaced.")
                .build(),
        );
    }

    page.add(&builtin_group);
    page.add(&user_group);

    // ---- what the master switch governs -----------------------------------
    govern(&master, &builtin_group);
    govern(&master, &user_group);
    {
        let dir = profile_dir.clone();
        master.connect_active_notify(move |row| {
            let on = row.is_active();
            if let Some(dir) = &dir {
                if let Err(e) = enablement::set_plugins_allowed(dir, on) {
                    // Put back to what is on disk, the same posture the
                    // per-plugin switch takes: a switch resting somewhere the
                    // file disagrees with is a lie the user cannot see. The
                    // groups follow the switch, so they are put back with it.
                    eprintln!("shell: could not record that plugins are {}: {e}", if on { "on" } else { "off" });
                    row.set_active(!on);
                }
            }
        });
    }
    if profile_dir.is_none() {
        master.set_sensitive(false);
        master.set_subtitle("This profile's directory could not be read, so nothing can be saved.");
    }

    PluginsPage { page, installed: user_group, master }
}

/// "Get Plugins" — installing from a file, and the marketplace.
///
/// **Its own page, and that is the point.** These three groups were stacked on
/// the Plugins page above the list of what is installed, so the first thing the
/// page showed was a file picker, a directory chooser and a text field for a
/// signing key — configuration for acquiring plugins, in front of somebody who
/// came to switch one off. GNOME's Extensions app puts browsing behind its own
/// entry for the same reason. Nothing here changed except where it lives.
/// The install-a-plugin groups, added to the Plugins page rather than a tab.
///
/// **Two tabs both about plugins was the worst of the seven.** Somebody looking
/// at what they had found "Plugins"; somebody wanting another had to guess that
/// "Get Plugins" was a separate page rather than a button on the first. They
/// are one page now, in the order the task happens -- what you have, then how
/// to get more.
/// "Developing a plugin" — load one from where it is being written.
///
/// **There is no separate "developer mode" switch, and that is deliberate.** A
/// switch that was on with no folders loaded would be a setting that does
/// nothing, which is the shape AGENTS.md rules out; adding a folder *is*
/// turning it on, and removing the last one turns it off. The group says so
/// rather than leaving somebody hunting for the toggle.
///
/// Each entry is one plugin's own folder -- the one with `plugin.json` in it --
/// not a folder that plugins are kept in. That is the distinction "load
/// unpacked" turns on elsewhere too, and getting it backwards would mean
/// making a containing directory to hold your one plugin, which is the
/// packaging step this removes.
fn add_developer_group(
    parent: &impl IsA<gtk::Window>,
    dialog: &adw::PreferencesDialog,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
    page: &adw::PreferencesPage,
    installed_group: &adw::PreferencesGroup,
    master: &adw::SwitchRow,
) {
    let group = adw::PreferencesGroup::builder()
        .title("Developing a plugin")
        .description(
            "Load a plugin from the folder you are writing it in. It is listed under Installed, \
             marked Development, and reloads as you edit. It is granted nothing until you \
             grant it, like any other. Adding or removing a folder takes effect the next time \
             you press Roblox.",
        )
        .build();
    govern(master, &group);

    const PROMPT: &str = "Choose the folder containing that plugin's plugin.json";
    let add = adw::ActionRow::builder()
        .title("Add a plugin folder…")
        .subtitle(PROMPT)
        .activatable(true)
        .build();
    {
        let config = config.clone();
        let config_path = config_path.clone();
        let parent = parent.as_ref().clone();
        let dialog = dialog.clone();
        let installed_group = installed_group.clone();
        let add_row = add.clone();
        add.connect_activated(move |_| {
            add_row.set_subtitle(PROMPT);
            let picker = gtk::FileDialog::builder().title("Plugin folder").build();
            let config = config.clone();
            let config_path = config_path.clone();
            let dialog = dialog.clone();
            let installed_group = installed_group.clone();
            let add_row = add_row.clone();
            picker.select_folder(Some(&parent), gtk::gio::Cancellable::NONE, move |result| {
                let Ok(file) = result else { return };
                let Some(path) = file.path() else { return };
                // Refused here rather than at launch, because a folder with no
                // manifest is a mistake somebody can fix while the picker is
                // still in mind -- and `discover_unpacked` would otherwise
                // report it to a log nobody is reading.
                if !path.join("plugin.json").is_file() {
                    add_row.set_subtitle(&format!(
                        "{} has no plugin.json in it. Choose the plugin's own folder.",
                        path.display()
                    ));
                    add_row.set_subtitle_lines(3);
                    return;
                }
                let text = path.display().to_string();
                {
                    let mut cfg = config.borrow_mut();
                    if cfg.unpacked_plugins.contains(&text) {
                        add_row.set_subtitle(&format!("{text} is already in the list."));
                        add_row.set_subtitle_lines(3);
                        return;
                    }
                    cfg.unpacked_plugins.push(text.clone());
                }
                persist(&config, &config_path);

                // The same row the page builds for it at startup, so a folder
                // added now can be switched, granted and removed without
                // closing the window. The first version of this added a bare
                // row with no way to remove it until the next time Settings
                // was opened.
                let profile_dir = cordial_shell::profile::dir(&config.borrow().profile).ok();
                let entries = cordial_shell::plugin_listing::dev_entries(
                    &config.borrow().unpacked_plugins,
                    &installed_ids(),
                );
                if let Some(entry) = entries.iter().find(|e| e.dir == text) {
                    let row = build_development_row(
                        &dialog,
                        &config,
                        &config_path,
                        profile_dir.as_ref(),
                        entry,
                        &installed_group,
                    );
                    installed_group.add(&row);
                }
                add_row.set_subtitle(&format!(
                    "Added {text}. It is under Installed now and loads the next time you press Roblox."
                ));
                add_row.set_subtitle_lines(3);
            });
        });
    }
    group.add(&add);
    page.add(&group);
}

/// The ids the built-in and installed plugins hold, which a development folder
/// cannot share.
fn installed_ids() -> BTreeSet<String> {
    let (system, user, _) = discover_tiers(&manifest::system_plugin_root(), &manifest::plugin_root());
    system.iter().chain(user.iter()).map(|p| p.manifest.id.clone()).collect()
}

/// One development folder's row on the Installed list.
///
/// A folder that loads gets the full plugin row, marked Development. One that
/// does not -- deleted since it was added, a manifest that no longer parses,
/// an id somebody else already holds -- still gets a row, with the reason,
/// because the alternative is a list entry that vanishes from the page while
/// staying in `shell.json`, which is a thing nobody can remove. Either way it
/// carries the remove control, and no update or uninstall, because neither
/// exists for a folder.
fn build_development_row(
    dialog: &adw::PreferencesDialog,
    config: &Rc<RefCell<ShellConfig>>,
    config_path: &Rc<PathBuf>,
    profile_dir: Option<&PathBuf>,
    entry: &cordial_shell::plugin_listing::DevEntry,
    group: &adw::PreferencesGroup,
) -> adw::PreferencesRow {
    use cordial_shell::plugin_listing::{DevState, Shadowing};

    let (row, name): (adw::PreferencesRow, String) = match &entry.state {
        DevState::Loaded(plugin) => {
            let expander =
                build_plugin_row(dialog, plugin, profile_dir, &plugin.dir, group, Tier::Development, None);
            let name = display_name(plugin);
            (expander.clone().upcast(), name)
        }
        DevState::Unusable(_) | DevState::Shadowed { .. } => {
            let reason = match &entry.state {
                DevState::Unusable(why) => format!("Not loaded: {why}"),
                DevState::Shadowed { id, by: Shadowing::Installed } => format!(
                    "Not used: a built-in or installed plugin already has the id {id}. Remove \
                     that one, or change the id here."
                ),
                DevState::Shadowed { id, by: Shadowing::EarlierFolder } => format!(
                    "Not used: an earlier folder in this list already has the id {id}."
                ),
                DevState::Loaded(_) => unreachable!(),
            };
            let name = Path::new(&entry.dir)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| entry.dir.clone());
            let action = adw::ActionRow::builder()
                .title(&name)
                .subtitle(cordial_shell::plugin_listing::dev_subtitle(&entry.dir, &reason))
                .build();
            action.set_subtitle_lines(4);
            let tag = gtk::Label::new(Some("Development"));
            tag.add_css_class("accent");
            tag.add_css_class("caption");
            tag.set_valign(gtk::Align::Center);
            action.add_suffix(&tag);
            (action.clone().upcast(), name)
        }
    };

    let remove = gtk::Button::from_icon_name("list-remove-symbolic");
    remove.set_valign(gtk::Align::Center);
    remove.add_css_class("flat");
    remove.set_tooltip_text(Some("Stop loading this folder. The folder is kept."));
    remove.update_property(&[gtk::accessible::Property::Label("Stop loading this plugin folder")]);
    if let Some(expander) = row.downcast_ref::<adw::ExpanderRow>() {
        expander.add_suffix(&remove);
    } else if let Some(action) = row.downcast_ref::<adw::ActionRow>() {
        action.add_suffix(&remove);
    }
    {
        let dialog = dialog.clone();
        let config = config.clone();
        let config_path = config_path.clone();
        let group = group.clone();
        let row = row.clone();
        let dir = entry.dir.clone();
        remove.connect_clicked(move |_| {
            confirm_remove_dev_folder(&dialog, &config, &config_path, &group, &row, &name, &dir);
        });
    }
    row
}

/// Ask, then take the folder out of Cordial's list. Never touches the folder.
///
/// **Applies at the next launch, and the dialog says so.** `unpacked_plugins`
/// is classified next-launch in `live.rs` (ADR-044): the folder list is an
/// environment variable of the client, and the hot-swap reconciler is built
/// never to see unpacked plugins (ADR-038). A client already running keeps the
/// plugin until it exits; saying "removed" without that would be the stub that
/// reports success.
fn confirm_remove_dev_folder(
    window: &adw::PreferencesDialog,
    config: &Rc<RefCell<ShellConfig>>,
    config_path: &Rc<PathBuf>,
    group: &adw::PreferencesGroup,
    row: &adw::PreferencesRow,
    name: &str,
    dir: &str,
) {
    let alert = adw::AlertDialog::builder()
        .heading(format!("Stop loading {name}?"))
        .body(format!(
            "Cordial forgets this folder. The folder itself and everything in it is kept:\n\n{dir}\n\n\
             What you allowed the plugin to do stays on this profile. A game that is already \
             running keeps the plugin until you quit it; it is gone the next time you press Roblox."
        ))
        .build();
    alert.add_response("cancel", "Cancel");
    alert.add_response("remove", "Stop Loading");
    alert.set_default_response(Some("cancel"));
    alert.set_close_response("cancel");

    let window_for_error = window.clone();
    let config = config.clone();
    let config_path = config_path.clone();
    let group = group.clone();
    let row = row.clone();
    let dir = dir.to_string();
    alert.connect_response(None, move |alert, response| {
        if response == "remove" {
            let mut next = config.borrow().unpacked_plugins.clone();
            // Already gone from the list (removed from a second window, or the
            // file edited by hand): the row has nothing left to represent.
            if !cordial_shell::plugin_listing::remove_folder(&mut next, &dir) {
                group.remove(&row);
            } else {
                let previous = std::mem::replace(&mut config.borrow_mut().unpacked_plugins, next);
                match shell_config::save(&config_path, &config.borrow()) {
                    Ok(()) => group.remove(&row),
                    Err(e) => {
                        // Put back what is on disk, and say so: a row that
                        // disappears while `shell.json` still lists the folder
                        // would come back next launch with no explanation.
                        config.borrow_mut().unpacked_plugins = previous;
                        eprintln!("shell: could not save {}: {e}", config_path.display());
                        let failed = adw::AlertDialog::builder()
                            .heading("Could not remove it")
                            .body(format!("Cordial could not save its settings: {e}"))
                            .build();
                        failed.add_response("ok", "OK");
                        failed.present(Some(&window_for_error));
                    }
                }
            }
        }
        alert.close();
    });
    alert.present(Some(window));
}

fn add_get_plugins_groups(
    parent: &impl IsA<gtk::Window>,
    dialog: &adw::PreferencesDialog,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
    installed_group: &adw::PreferencesGroup,
    page: &adw::PreferencesPage,
    master: &adw::SwitchRow,
) {

    let root = manifest::plugin_root();
    let profile_name = config.borrow().profile.clone();
    let profile_dir = cordial_shell::profile::dir(&profile_name).ok();

    let install = build_install_group(parent, dialog, &root, profile_dir.clone(), installed_group);
    let (marketplace_config, marketplace_listing) =
        build_marketplace_groups(parent, dialog, config, config_path, &root, profile_dir, installed_group);
    // Every one of these is a plugin control, so every one follows "Use
    // Plugins". Marketplace rows are added to `marketplace_listing` after the
    // fact; the group's sensitivity covers them.
    for group in [&install, &marketplace_config, &marketplace_listing] {
        govern(master, group);
    }
    page.add(&install);
    page.add(&marketplace_config);
    page.add(&marketplace_listing);
}

/// The size this dialog asks for.
///
/// Taller than libadwaita's default, which was chosen for the Roblox page's two
/// rows and cut the Updates page off mid-switch: its warning row appears
/// exactly when both download switches are off, and a warning below the fold is
/// a warning nobody is shown.
///
/// **A request, and one the launcher has to be big enough to grant.** An
/// `AdwDialog` is presented inside its parent window and cannot be larger than
/// it, so a launcher smaller than this silently shrinks the whole of Settings
/// instead -- which is how every page of it came to be reported as cramped.
/// `window::DEFAULT_WIDTH` is set from these two numbers and a test in that
/// module fails if it stops covering them.
pub(crate) const CONTENT_WIDTH: i32 = 640;
pub(crate) const CONTENT_HEIGHT: i32 = 720;

/// Settings Cordial (rosemary) cannot honour yet, by the row's title, with the
/// reason shown under it. A row is listed only when it is read at the point it
/// would have to act: a setting the launcher applies for every runtime
/// (MangoHUD, shaders, quit when you leave, plugins) is not here. Why: ADR-071.
const ROSEMARY_UNSUPPORTED: &[(&str, &str)] = &[
    ("Title bar", "Cordial (rosemary) draws its own window."),
    ("Renderer", "Cordial (rosemary) translates Metal itself, so there is no backend to choose."),
    ("Graphics optimisation", "Tunes the Android phone build."),
    ("Frame pacing", "Handled inside Rosemary."),
    ("Frame rate limit", "Not passed to the macOS client yet."),
    ("Controllers", "Rosemary handles controllers itself."),
    ("Record gameplay", "Recording reads Cordial's own frame, which Rosemary does not have."),
    ("Record sound too", "Recording reads Cordial's own frame, which Rosemary does not have."),
    ("Slow the game down in the background", "Needs Rosemary's window; not wired yet."),
    ("Use system mouse acceleration settings", "Needs Rosemary's window; not wired yet."),
    ("Forward browser sign-in tickets to the engine", "Rosemary takes the plain link."),
    ("Feral GameMode", "Not wired for Rosemary yet."),
];

/// Grey out, or restore, the rows in `ROSEMARY_UNSUPPORTED` under `root`,
/// according to the runtime stored in `game_runtime`.
fn apply_runtime_support(root: &gtk::Widget, runtime: Option<&str>) {
    let rosemary = runtime == Some("rosemary");
    let mut next = root.first_child();
    while let Some(widget) = next {
        apply_runtime_support(&widget, runtime);
        if let Some(row) = widget.downcast_ref::<adw::ActionRow>() {
            let title = row.title();
            if let Some((_, reason)) = ROSEMARY_UNSUPPORTED.iter().find(|(t, _)| *t == title.as_str()) {
                // The original subtitle is kept on the row so switching back
                // restores it exactly.
                const KEY: &str = "cordial-original-subtitle";
                let original: String = unsafe {
                    match row.data::<String>(KEY) {
                        Some(p) => p.as_ref().clone(),
                        None => {
                            let now = row.subtitle().map(|s| s.to_string()).unwrap_or_default();
                            row.set_data(KEY, now.clone());
                            now
                        }
                    }
                };
                if rosemary {
                    row.set_sensitive(false);
                    row.set_subtitle_lines(0);
                    row.set_subtitle(&format!("{reason} {original}").trim().to_string());
                } else {
                    row.set_sensitive(true);
                    row.set_subtitle(&original);
                }
            }
        }
        next = widget.next_sibling();
    }
}

/// Builds the settings dialog: Roblox, Updates, Version, General, Plugins, FastFlags, one
/// `AdwPreferencesPage` each.
///
/// **`AdwPreferencesDialog`, not `AdwPreferencesWindow`.** The window form has
/// been deprecated since libadwaita 1.6 and the compiler had been saying so on
/// every build -- eleven warnings across this file and
/// `plugin_preferences.rs`, read past all session.
///
/// The difference is not cosmetic. An `AdwDialog` is adaptive: it floats over
/// the parent on a wide screen and becomes a bottom sheet on a narrow one,
/// which is what the platform now expects of transient in-app content. It also
/// takes no `transient_for` and no `modal` -- it is presented *against* a
/// parent widget instead, so those builder calls go away rather than moving.
pub fn build_preferences_window(
    parent: &impl IsA<gtk::Window>,
    config: Rc<RefCell<ShellConfig>>,
    config_path: Rc<PathBuf>,
) -> adw::PreferencesDialog {
    let runtime_at_open = config.borrow().game_runtime.clone();
    let window = adw::PreferencesDialog::builder()
        .title("Settings")
        .search_enabled(false)
        .content_width(CONTENT_WIDTH)
        .content_height(CONTENT_HEIGHT)
        .build();

    // First, because it is the one that has to be right before anything else
    // in this window matters: without a build there is nothing to launch, and
    // a renderer preference for a client that cannot start is decoration.
    window.add(&build_roblox_page(parent, config.clone()));
    // Second, next to the page about the build it is about.
    window.add(&crate::updater::build_update_page(config.clone(), config_path.clone()));
    // Beside Updates, because the question it answers -- which build, and can I
    // go back -- is the one somebody an update just broke arrives with.
    window.add(&crate::roblox_versions::build_version_page(parent.as_ref(), config.clone(), (*config_path).clone()));
    // Only where the Quest build can run, after the pages about the phone
    // build: VR is a second way to play, not a setting of the first (ADR-053).
    if cordial_shell::vr::HOST_SUPPORTED {
        window.add(&crate::vr_settings::build_vr_page(&window, parent.upcast_ref(), config.clone(), config_path.clone()));
    }
    // **Five pages where there were seven**, reported as "why are there so many
    // tabs". Appearance held two groups and Get Plugins three; neither was a
    // destination, and a tab per group makes somebody hunt through seven pages
    // for the one row they came to change.
    let general = build_general_page(config.clone(), config_path.clone());
    add_appearance_groups(&general, config.clone(), config_path.clone());
    window.add(&general);
    let config_for_flags = config.clone();
    let PluginsPage { page: plugins, installed, master } =
        build_plugins_page(&window, config.clone(), config_path.clone());
    add_get_plugins_groups(parent, &window, config.clone(), config_path.clone(), &installed, &plugins, &master);
    add_developer_group(parent, &window, config, config_path, &plugins, &installed, &master);
    window.add(&plugins);
    window.add(&build_fastflags_page(config_for_flags, &window));
    // Rows the chosen runtime cannot honour are greyed with a reason, never
    // left to save a value that changes nothing (ADR-071).
    apply_runtime_support(window.upcast_ref::<gtk::Widget>(), runtime_at_open.as_deref());

    window
}

/// "FastFlags" — the user's own `flags.json`, edited as text.
///
/// **A sixth page, in a window that was cut from seven to five.** That
/// reduction was reported as "why are there so many tabs" and the rule it
/// established is the one applied here: Appearance and Get Plugins went
/// because neither was a *destination* -- nobody opens Settings to change a
/// theme. FastFlags is the opposite. Somebody who has a flag list from a video
/// or a Discord message came here for exactly this and nothing else, and
/// burying a JSON editor inside another page would put it behind a scroll.
///
/// **Text rather than a row per flag.** The flags people actually use arrive as
/// a block of JSON copied from somewhere, so the paste is the interaction. A
/// typed editor would mean transcribing forty lines by hand, and would have to
/// know every flag's type -- which nothing here does, and which Roblox does not
/// publish.
///
/// The format is Bloxstrap's because it is already Cordial's:
/// `flags::read_layer` has always taken a flat object of name to value. That is
/// asserted in `flags::tests::a_bloxstrap_style_document_parses` rather than
/// claimed here.
/// The colour tags the FastFlags editor paints with, in scanner order.
///
/// Kept as a list rather than five named fields because every user of them
/// walks the whole set; there is no code that wants only the string colour.
type HighlightTags = std::rc::Rc<Vec<(cordial_shell::json_highlight::Token, gtk::TextTag)>>;

fn highlight_tags(buffer: &gtk::TextBuffer) -> HighlightTags {
    use cordial_shell::json_highlight::Token;
    let table = buffer.tag_table();
    let tags: Vec<_> = [Token::Key, Token::Str, Token::Number, Token::Keyword, Token::Punct]
        .into_iter()
        .map(|token| {
            let tag = gtk::TextTag::new(None);
            table.add(&tag);
            (token, tag)
        })
        .collect();
    std::rc::Rc::new(tags)
}

/// Repaint the tags for the current theme.
///
/// **Two palettes rather than one clever set.** A single colour that is legible
/// on both a near-white and a near-black background is a colour that is drab on
/// both, and the point of colouring a flag list is to pick the names out at a
/// glance. These are GNOME's own palette values -- the blues, greens and
/// purples from the Adwaita colour sheet -- with the darker end used on light
/// backgrounds and the lighter end on dark ones.
fn recolour(tags: &HighlightTags, dark: bool) {
    use cordial_shell::json_highlight::Token;
    for (token, tag) in tags.iter() {
        let colour = match (token, dark) {
            // The flag name, and the one thing somebody is scanning for.
            (Token::Key, false) => "#1a5fb4",
            (Token::Key, true) => "#99c1f1",
            (Token::Str, false) => "#26a269",
            (Token::Str, true) => "#8ff0a4",
            (Token::Number, false) => "#c64600",
            (Token::Number, true) => "#ffbe6f",
            (Token::Keyword, false) => "#813d9c",
            (Token::Keyword, true) => "#dc8add",
            // Structure recedes: braces and commas carry no information once
            // you can see the shape, so they are dimmed rather than coloured.
            (Token::Punct, false) => "#9a9996",
            (Token::Punct, true) => "#77767b",
        };
        tag.set_foreground(Some(colour));
    }
}

/// Recolour the whole buffer.
///
/// Every pass clears and re-tags the lot. That is the naive approach and it is
/// the right one at this size: a FastFlags document is a flat object of a few
/// hundred lines, and the alternative -- tracking which lines changed -- is
/// where highlighters grow their stale-colour bugs.
fn apply_highlight(buffer: &gtk::TextBuffer, tags: &HighlightTags) {
    let (start, end) = buffer.bounds();
    for (_, tag) in tags.iter() {
        buffer.remove_tag(tag, &start, &end);
    }
    let text = buffer.text(&start, &end, false).to_string();
    for (from, to, token) in cordial_shell::json_highlight::spans(&text) {
        if let Some((_, tag)) = tags.iter().find(|(t, _)| *t == token) {
            buffer.apply_tag(
                tag,
                &buffer.iter_at_offset(from as i32),
                &buffer.iter_at_offset(to as i32),
            );
        }
    }
}

fn build_fastflags_page(
    config: Rc<RefCell<ShellConfig>>,
    dialog: &adw::PreferencesDialog,
) -> adw::PreferencesPage {
    use gtk::prelude::TextBufferExt;
    use gtk::prelude::TextViewExt;

    let page = adw::PreferencesPage::builder()
        .title("FastFlags")
        .name("fastflags")
        .icon_name("preferences-system-symbolic")
        .build();

    let profile = config.borrow().profile.clone();
    let profile_dir = cordial_shell::profile::dir(&profile).ok();
    let path = profile_dir.as_ref().map(|d| cordial_plugins::flag_document::path_in(d));

    // **The actions sit under the editor, in a row with the path, and this is
    // the third arrangement.** They started as a floating button box below the
    // editor with a bare status label beside them, which had no structure --
    // three things loose at the bottom of a page. That was read as "the bottom
    // is wrong" and they moved into the group's header suffix, which was the
    // wrong lesson: the problem was that nothing was grouped, not where the
    // group was.
    //
    // The header made it worse in a way only a screenshot shows. A suffix
    // shares its row with the title *and* the description, so a two-line
    // description squeezes into a narrow column while the buttons take a third
    // of the width, and a suffix box with no `valign` stretches to the height
    // of all of it -- two slabs the height of a paragraph. libadwaita means a
    // suffix for one small control, a switch or a single button, not a
    // destructive action and a suggested one side by side.
    //
    // So: back to the bottom, but as one row rather than three loose widgets.
    // The path and the actions share it, which is the structure that was
    // missing the first time. It also puts them in reading order -- what this
    // is, then the thing you edit, then where it goes and what to press --
    // where the header put "Apply" above the box it applies.
    //
    // Not a pinned `GtkActionBar`: an `AdwPreferencesPage` scrolls its own
    // content and the dialog's view switcher already owns the real bottom of
    // the window, so a second pinned bar would stack two bars for one page.
    // This page fits without scrolling anyway.
    let group = adw::PreferencesGroup::builder()
        .title("Engine flag overrides")
        .description(
            "The same format Bloxstrap uses, so a list pastes straight in, and Import reads a \
             Bloxstrap, Fishstrap or Sober list from a file. Applies the next time you press \
             Roblox.",
        )
        .build();

    let import = gtk::Button::with_label("Import…");
    let clear = gtk::Button::with_label("Clear all");
    let apply = gtk::Button::with_label("Apply");
    apply.add_css_class("suggested-action");

    let view = gtk::TextView::builder()
        .monospace(true)
        .top_margin(10)
        .bottom_margin(10)
        .left_margin(12)
        .right_margin(12)
        .build();
    let existing = path
        .as_ref()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_else(|| "{}\n".to_string());
    view.buffer().set_text(&existing);

    // A framed scroller and nothing else in the card. The path used to sit in
    // an `AdwActionRow` above the text inside the same card, which read as a
    // header welded to the editor rather than as the note it is; it is a
    // caption under the box now.
    let scroller = gtk::ScrolledWindow::builder()
        .child(&view)
        .min_content_height(280)
        .vexpand(true)
        .build();
    scroller.add_css_class("card");
    group.add(&scroller);

    let where_label = gtk::Label::builder()
        .label(match &path {
            Some(p) => format!("Saved in {}", p.display()),
            None => format!("No profile directory for {profile:?}, so nothing can be saved."),
        })
        .wrap(true)
        .xalign(0.0)
        .hexpand(true)
        .build();
    where_label.add_css_class("dim-label");
    where_label.add_css_class("caption");

    // **What the document says right now, said as you type.** Applying used to
    // be the only way to find out whether a paste was valid, which meant the
    // feedback for a misplaced comma was a toast after a save that did not
    // happen. A long list pasted from somewhere else is the normal case here,
    // and it is exactly the case where "somewhere there is a syntax error" is
    // least useful.
    let status_label = gtk::Label::builder().wrap(true).xalign(0.0).build();
    status_label.add_css_class("caption");

    let status_column = gtk::Box::builder()
        .orientation(gtk::Orientation::Vertical)
        .spacing(2)
        .hexpand(true)
        .valign(gtk::Align::Center)
        .build();
    status_column.append(&status_label);
    status_column.append(&where_label);

    // The one row. `valign: Center` on the buttons is what stops them growing
    // to the height of a wrapped path, which is the same mistake the header
    // suffix made one paragraph up.
    let actions = gtk::Box::builder().spacing(6).valign(gtk::Align::Center).build();
    actions.append(&import);
    actions.append(&clear);
    actions.append(&apply);

    let footer = gtk::Box::builder()
        .orientation(gtk::Orientation::Horizontal)
        .spacing(12)
        .margin_top(12)
        .build();
    footer.append(&status_column);
    footer.append(&actions);
    group.add(&footer);
    page.add(&group);

    // Colour tags, made once and recoloured when the theme flips. A `TextTag`
    // holds a literal colour, so unlike a CSS class it does not follow the
    // palette on its own -- a page that looked right in dark mode would be
    // unreadable the moment somebody switched to light.
    let tags = highlight_tags(&view.buffer());
    {
        let buffer = view.buffer();
        let tags = tags.clone();
        adw::StyleManager::default().connect_dark_notify(move |manager| {
            recolour(&tags, manager.is_dark());
            apply_highlight(&buffer, &tags);
        });
    }
    recolour(&tags, adw::StyleManager::default().is_dark());

    // One handler for both jobs, because they answer the same question about
    // the same text and running them apart would let the colours and the
    // status disagree for a keystroke.
    let refresh = {
        let tags = tags.clone();
        let status_label = status_label.clone();
        let apply = apply.clone();
        move |buffer: &gtk::TextBuffer| {
            apply_highlight(buffer, &tags);
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string();
            status_label.remove_css_class("error");
            match cordial_plugins::flag_document::parse(&text) {
                Ok(values) => {
                    status_label.add_css_class("dim-label");
                    status_label.set_label(&match values.len() {
                        0 => "No overrides. The engine's own defaults apply.".to_string(),
                        1 => "1 override.".to_string(),
                        n => format!("{n} overrides."),
                    });
                    apply.set_sensitive(true);
                }
                Err(e) => {
                    status_label.remove_css_class("dim-label");
                    status_label.add_css_class("error");
                    status_label.set_label(&e);
                    // **Insensitive rather than allowed-and-refused.** Nothing
                    // is written when the document does not parse either way,
                    // so the only difference is whether pressing the button
                    // teaches you that.
                    apply.set_sensitive(false);
                }
            }
        }
    };
    view.buffer().connect_changed({
        let refresh = refresh.clone();
        move |buffer| refresh(buffer)
    });
    refresh(&view.buffer());

    // **Import merges into what is there and saves at once**, unlike the text
    // box, which saves on Apply: choosing a file is the whole gesture, and a
    // second press to confirm it would be the step people forget. What was in
    // the box, saved or not, is kept and the file's flags land on top; the box
    // then shows what was written. Per entry, so one value the check refuses
    // costs that flag and not the list -- see `flag_document::import`.
    {
        let view = view.clone();
        let dialog = dialog.clone();
        let profile_dir = profile_dir.clone();
        import.connect_clicked(move |button| {
            let Some(dir) = profile_dir.clone() else {
                dialog.add_toast(adw::Toast::new("There is no profile directory to save into."));
                return;
            };
            let parent = button.root().and_downcast::<gtk::Window>();
            let json = gtk::FileFilter::new();
            json.set_name(Some("Flag lists (JSON)"));
            json.add_suffix("json");
            let filters = gtk::gio::ListStore::new::<gtk::FileFilter>();
            filters.append(&json);
            let view = view.clone();
            let dialog = dialog.clone();
            gtk::FileDialog::builder()
                .title("Import FastFlags")
                .filters(&filters)
                .build()
                .open(parent.as_ref(), gtk::gio::Cancellable::NONE, move |result| {
                    // A dismissed picker is an error result too.
                    let Ok(file) = result else { return };
                    let Some(source) = file.path() else {
                        dialog.add_toast(adw::Toast::new("That file has no path Cordial can read."));
                        return;
                    };
                    import_flags_file(&view, &dialog, &dir, &source);
                });
        });
    }
    {
        let view = view.clone();
        clear.connect_clicked(move |_| {
            // Only the box. Nothing is written until Apply, so a mis-click is
            // one undo away rather than a file that is already gone.
            view.buffer().set_text("{}\n");
        });
    }
    {
        let view = view.clone();
        let dialog = dialog.clone();
        apply.connect_clicked(move |_| {
            let buffer = view.buffer();
            let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string();
            let Some(dir) = profile_dir.clone() else {
                dialog.add_toast(adw::Toast::new("There is no profile directory to save into."));
                return;
            };
            match cordial_plugins::flag_document::parse(&text) {
                // Named, because "invalid JSON" against a long paste makes
                // somebody bisect their own document by hand.
                Err(e) => dialog.add_toast(adw::Toast::new(&format!("Not saved — {e}"))),
                Ok(values) => {
                    let target = cordial_plugins::flag_document::path_in(&dir);
                    match cordial_plugins::flag_document::write(&target, &values) {
                        Err(e) => {
                            dialog.add_toast(adw::Toast::new(&format!("Could not save: {e}")))
                        }
                        Ok(()) => {
                            // **Show back what was written, not what was
                            // typed.** A paste arrives with whatever
                            // indentation its author used, tabs included, and
                            // the file is written two-space pretty-printed
                            // regardless -- so leaving the box as typed means
                            // the editor and the file disagree the moment you
                            // save. Rewriting it is also the whole of "make
                            // the whitespace apply automatically": no
                            // formatter to configure, because the canonical
                            // form is whatever the loader will read back.
                            if let Ok(pretty) = serde_json::to_string_pretty(&values) {
                                buffer.set_text(&format!("{pretty}\n"));
                            }
                            dialog.add_toast(adw::Toast::new(&format!(
                                "Saved {} flag{}. Applies at the next launch.",
                                values.len(),
                                if values.len() == 1 { "" } else { "s" }
                            )));
                        }
                    }
                }
            }
        });
    }

    page
}

/// The body of the FastFlags page's Import button: read `source`, merge it into
/// the editor's current document, save, and say what happened.
///
/// Split from the button so the widget wiring stays a few lines. Everything that
/// decides anything is `flag_document::import` and `merge`, which are tested;
/// this only moves their results to the screen.
fn import_flags_file(
    view: &gtk::TextView,
    dialog: &adw::PreferencesDialog,
    profile_dir: &std::path::Path,
    source: &std::path::Path,
) {
    use cordial_plugins::flag_document as fd;
    use gtk::prelude::{TextBufferExt, TextViewExt};

    let text = match std::fs::read_to_string(source) {
        Ok(t) => t,
        Err(e) => {
            dialog.add_toast(adw::Toast::new(&format!("Could not read {}: {e}", source.display())));
            return;
        }
    };
    let imported = match fd::import(&text) {
        Ok(i) => i,
        Err(e) => {
            dialog.add_toast(adw::Toast::new(&format!("Nothing imported: {e}")));
            return;
        }
    };
    let buffer = view.buffer();
    let current = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false).to_string();
    // The box may hold a document that does not parse; merging into it would
    // discard whatever is wrong with it.
    let mut flags = match fd::parse(&current) {
        Ok(f) => f,
        Err(e) => {
            dialog.add_toast(adw::Toast::new(&format!("Fix the editor first, then import: {e}")));
            return;
        }
    };
    let (added, changed) = fd::merge(&mut flags, &imported.flags);
    if let Err(e) = fd::write(&fd::path_in(profile_dir), &flags) {
        dialog.add_toast(adw::Toast::new(&format!("Could not save: {e}")));
        return;
    }
    if let Ok(pretty) = serde_json::to_string_pretty(&flags) {
        buffer.set_text(&format!("{pretty}\n"));
    }
    let summary = format!("{} Applies at the next launch.", fd::summary(&imported, added, changed));
    if imported.skipped.is_empty() && imported.unrecognised.is_empty() {
        dialog.add_toast(adw::Toast::new(&summary));
        return;
    }
    // Skipped entries are named, in a dialog rather than a toast: a toast is
    // gone in a few seconds and the list is the part somebody has to act on.
    let mut body = String::new();
    if !imported.skipped.is_empty() {
        body.push_str(&format!("Not imported:\n{}", fd::describe_skipped(&imported)));
    }
    if !imported.unrecognised.is_empty() {
        if !body.is_empty() {
            body.push_str("\n\n");
        }
        body.push_str(&format!(
            "Imported, but these do not start with a FastFlag prefix, so check the spelling:\n{}",
            imported.unrecognised.join("\n")
        ));
    }
    let alert = adw::AlertDialog::new(Some(&summary), Some(&body));
    alert.add_response("ok", "OK");
    alert.present(Some(dialog));
}

#[cfg(test)]
mod tests {
    fn entry(version: &str, source: Option<cordial_update::store::Source>) -> cordial_update::store::Entry {
        cordial_update::store::Entry {
            version: version.into(),
            dir: PathBuf::from("/x").join(version),
            loaded_by: None,
            bytes: 0,
            complete: true,
            content_hash: None,
            signer: Some("ab".repeat(32)),
            provenance: source.map(|source| cordial_update::store::Provenance { source, at: Some(1_791_081_816) }),
            version_code: None,
        }
    }

    #[test]
    fn the_build_row_names_what_latest_runs_and_how_it_arrived() {
        let sober = entry("2.738.0.1397", Some(cordial_update::store::Source::Sober));
        let line = build_subtitle(Some(&sober), false);
        assert!(line.contains("Roblox 2.738.0.1397 runs on profiles set to Latest"), "{line}");
        assert!(line.contains("Imported from Sober on 4 Oct 2026"), "{line}");
        assert!(!line.contains("depend"), "nothing on the page says Cordial depends on Sober: {line}");

        let none = build_subtitle(None, false);
        assert!(none.contains("Download Roblox"), "{none}");
        assert!(!none.contains("launcher"), "it used to point at a screen that no longer says anything: {none}");

        let overridden = build_subtitle(Some(&sober), true);
        assert!(overridden.starts_with("CORDIAL_APK names the build for this run"), "{overridden}");
    }
    use super::*;

    /// A manifest built for this test and nowhere near the UI. The distinction
    /// matters here more than it usually would: a fixture that could reach the
    /// plugins page is how that page came to be listing software nobody had
    /// installed, requesting capabilities nobody had granted.
    fn fixture(json: &str) -> Plugin {
        manifest::parse(json, std::path::Path::new("/fixture")).expect("well-formed test manifest")
    }

    fn granted(names: &[&str]) -> BTreeSet<Capability> {
        names.iter().map(|n| Capability::parse(n).expect("a real capability name")).collect()
    }

    fn sink(node_name: &str, description: &str, is_default: bool) -> audio_devices::Sink {
        audio_devices::Sink {
            node_name: node_name.into(),
            description: description.into(),
            is_default,
        }
    }

    fn two_sinks() -> Vec<audio_devices::Sink> {
        vec![
            sink("alsa_output.pci-0000_00_1f.3.analog-stereo", "Built-in Audio", true),
            sink("alsa_output.usb-Generic_USB_Audio-00.analog-stereo", "USB Headset", false),
        ]
    }

    #[test]
    fn the_picker_leads_with_system_default_and_marks_which_device_that_is() {
        let (labels, names) = output_picker_rows(&two_sinks(), &AudioOutput::default());
        assert_eq!(labels[0], "System default");
        // Both readable at once: the standing instruction, and where it
        // currently points. A picker that showed only the first makes somebody
        // guess where their sound is going.
        assert_eq!(labels[1], "Built-in Audio (current system default)");
        assert_eq!(labels[2], "USB Headset");
        assert_eq!(names.len(), 2, "the leading entry is not a device and has no name");
        assert_eq!(AudioOutput::default().index_in(&names), 0);
    }

    #[test]
    fn a_chosen_device_that_is_present_selects_its_own_row() {
        let sinks = two_sinks();
        let chosen = AudioOutput("alsa_output.usb-Generic_USB_Audio-00.analog-stereo".into());
        let (labels, names) = output_picker_rows(&sinks, &chosen);
        assert_eq!(labels.len(), 3, "nothing extra is added for a device that is here");
        assert_eq!(chosen.index_in(&names), 2);
    }

    #[test]
    fn a_chosen_device_that_has_been_unplugged_keeps_its_row_and_stays_selected() {
        // The failure this exists to prevent, in one test: open settings with
        // the headset unplugged, and a picker that only listed live devices
        // would show "System default" selected. Close the window and the
        // choice is gone -- silently, and only discovered the next time the
        // headset is plugged in and the sound comes out of the speakers.
        let gone = AudioOutput("bluez_output.AC_12_2F_9E_00_11.1".into());
        let (labels, names) = output_picker_rows(&two_sinks(), &gone);
        assert_eq!(labels.len(), 4);
        assert_eq!(labels[3], "bluez_output.AC_12_2F_9E_00_11.1 (not connected)");
        assert_eq!(gone.index_in(&names), 3);
        // And selecting that row back gives the same value, so merely opening
        // and closing the window is a no-op.
        assert_eq!(AudioOutput::from_index(3, &names), gone);
    }

    #[test]
    fn an_empty_session_offers_only_the_system_default_row() {
        // `build_audio_group` shows an insensitive explanation instead of a
        // menu in this case; what is checked here is that the row-building
        // half does not invent a device to fill the gap.
        let (labels, names) = output_picker_rows(&[], &AudioOutput::default());
        assert_eq!(labels, vec!["System default".to_string()]);
        assert!(names.is_empty());
    }

    #[test]
    fn every_row_the_picker_offers_can_be_selected_and_read_back() {
        let gone = AudioOutput("alsa_output.somewhere-else".into());
        let (labels, names) = output_picker_rows(&two_sinks(), &gone);
        for index in 0..labels.len() as u32 {
            let chosen = AudioOutput::from_index(index, &names);
            assert_eq!(chosen.index_in(&names), index, "row {index} did not survive the trip");
        }
    }

    #[test]
    fn a_plugin_with_nothing_approved_is_not_described_as_off() {
        // The state the owner asked not to be collapsed into "off": installed,
        // switched on, and inert because ADR-003 starts everything at nothing.
        // A user in this state has to be told to approve something, not to
        // toggle a switch that is already where they want it.
        let plugin = fixture(r#"{"id":"p","name":"P","entry":"main.ts","capabilities":["flags.read"]}"#);
        let summary = capability_summary(&plugin, None, true);
        assert!(summary.starts_with("On"), "{summary}");
        assert!(summary.contains("not allowed it to do anything yet"), "{summary}");
        assert!(!summary.contains("Off"), "an unapproved plugin must not read as switched off: {summary}");
    }

    #[test]
    fn a_disabled_plugin_still_shows_the_grants_it_keeps() {
        // Turning something off must not look like it revoked anything,
        // because it does not: that is the whole reason enablement is a
        // separate file from grants.
        let plugin = fixture(r#"{"id":"p","name":"P","entry":"main.ts","capabilities":["flags.read"]}"#);
        let summary = capability_summary(&plugin, Some(&granted(&["flags.read"])), false);
        assert!(summary.starts_with("Off"), "{summary}");
        assert!(summary.contains("kept"), "switching off must not read as revoking: {summary}");
    }

    #[test]
    fn a_requested_capability_that_was_not_granted_is_not_shown_as_granted() {
        // The security-relevant half. Requested and granted are different
        // lists, and a summary that blurred them would say a plugin may do
        // something nobody approved.
        let plugin =
            fixture(r#"{"id":"p","name":"P","entry":"main.ts","capabilities":["flags.read","log"]}"#);
        let summary = capability_summary(&plugin, Some(&granted(&["log"])), true);
        assert!(summary.contains("Allowed: log"), "{summary}");
        assert!(summary.contains("Not allowed: flags.read"), "{summary}");
        assert!(!summary.contains("Allowed: flags.read"), "{summary}");
        // One line, now and in future: the three-line version is what made the
        // page unreadable with four plugins on it.
        assert!(!summary.contains('\n'), "the row summary must stay one line: {summary}");
    }

    #[test]
    fn every_capability_has_a_description_a_user_could_read() {
        // `capability_description` is matched exhaustively over
        // `Capability`, so the compiler already refuses a variant added there
        // and missed here — this is the other half: that no arm quietly
        // returns an empty or placeholder string a real checkbox would show
        // blank.
        for cap in Capability::all() {
            let text = capability_description(*cap);
            assert!(!text.trim().is_empty(), "{cap} has no description");
            assert!(text.len() > 10, "{cap}'s description is too short to be real prose: {text:?}");
        }
    }

    #[test]
    fn a_user_plugin_may_not_shadow_a_built_in_one_and_the_page_can_say_which() {
        // The rule `flags::collect` enforces on the flag layers, enforced the
        // same way on what the window lists -- and, unlike `collect`, reported
        // somewhere the person affected will see it. A user plugin that simply
        // vanished from the list is indistinguishable from one that failed to
        // install.
        let root = std::env::temp_dir().join("cordial-settings-tiers-test");
        let _ = std::fs::remove_dir_all(&root);
        let system = root.join("system");
        let user = root.join("user");
        for (dir, id) in [(&system, "builtin-one"), (&user, "builtin-one"), (&user, "mine")] {
            let d = dir.join(id);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(
                d.join("plugin.json"),
                format!(r#"{{"id":"{id}","name":"{id}","entry":"main.ts"}}"#),
            )
            .unwrap();
        }

        let (sys, usr, shadowed) = discover_tiers(&system, &user);
        assert_eq!(sys.iter().map(|p| p.manifest.id.as_str()).collect::<Vec<_>>(), ["builtin-one"]);
        assert_eq!(
            usr.iter().map(|p| p.manifest.id.as_str()).collect::<Vec<_>>(),
            ["mine"],
            "the shadowing copy must not be listed as installed"
        );
        assert_eq!(shadowed, ["builtin-one"], "and it must be reported by name rather than dropped");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// `plan_confirmation_text` is what stands between a marketplace click
    /// and a grant that gets written to disk, so it has to actually name
    /// every plugin the plan touches and what each one asks for — not only
    /// the one the user clicked on. No GTK involved: `resolve::resolve` and
    /// this function are both plain Rust, which is why this test can run
    /// without a display the way the widget-building code around it cannot.
    #[test]
    fn the_confirmation_text_names_every_step_and_what_it_requests_including_pulled_in_dependencies() {
        let index_json = r#"{"format":1,"plugins":[
            {"id":"app","version":"1.0.0","capabilities":["log"],
             "dependencies":{"lib":"^1.0.0"},
             "url":"https://x.invalid/app-1.0.0.tar.zst",
             "hash":"sha256:0e5751c026e543b2e8ab2eb06099daa1d1e5df47778f7787faab45cdf12fe3a8"},
            {"id":"lib","version":"1.0.0","capabilities":["assets.override"],"dependencies":{},
             "url":"https://x.invalid/lib-1.0.0.tar.zst",
             "hash":"sha256:1111111111111111111111111111111111111111111111111111111111111111"}
        ]}"#;
        let index = cordial_plugins::registry::Index::parse_unverified(index_json).unwrap();
        let wanted = vec![cordial_plugins::manifest::Dependency::new("app", "^1.0.0").unwrap()];
        let plan = resolve::resolve(&index, &wanted).unwrap();
        let text = plan_confirmation_text(&plan);
        assert!(text.contains("app 1.0.0"), "{text}");
        assert!(text.contains("lib 1.0.0"), "{text}");
        // The sentences, not the wire names: the point of the dialog is that
        // somebody can judge what they are agreeing to, and "requests:
        // assets.override" is not something anybody judges.
        assert!(
            text.contains(Capability::AssetsOverride.consequence()),
            "a dependency's own capability must be shown, not only the plugin the user clicked \
             on: {text}"
        );
        assert!(text.contains(Capability::Log.consequence()), "{text}");
        assert!(
            !text.contains("assets.override"),
            "the wire name is not what a user reads: {text}"
        );
        assert!(text.contains("starts switched off"), "{text}");
    }

    #[test]
    fn a_data_only_plugin_is_installed_without_a_prompt_and_stays_enabled() {
        // ADR-021's first consent rule, checked where it actually decides
        // something. A texture pack has no entry module and no capabilities,
        // so there is nothing to run, nothing it could reach, and nothing to
        // ask — and nothing to switch off either, because a switch with no
        // argument behind it is worse than no switch.
        let pack = fixture(r#"{"id":"retro-ui","name":"Retro UI"}"#);
        assert_eq!(consent::verdict(&pack), consent::Verdict::Silent);

        let profile = std::env::temp_dir().join("cordial-settings-consent-data");
        let _ = std::fs::remove_dir_all(&profile);
        std::fs::create_dir_all(&profile).unwrap();
        park_new_plugin_disabled(Some(&profile), &pack);
        assert!(
            enablement::is_enabled(&profile, "retro-ui"),
            "data has nothing to start, so it must not be parked off"
        );
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn a_plugin_with_code_is_parked_switched_off_however_the_prompt_was_answered() {
        // Consent and enablement are two acts. Before this, an install
        // dialog's OK both granted the capabilities and — through
        // `enablement`'s "absence means enabled" — started the process at the
        // next launch, which is one act wearing the clothes of two.
        let plugin = fixture(r#"{"id":"tweaks","name":"Tweaks","entry":"main.ts","capabilities":["flags.write"]}"#);
        let profile = std::env::temp_dir().join("cordial-settings-consent-code");
        let _ = std::fs::remove_dir_all(&profile);
        std::fs::create_dir_all(&profile).unwrap();
        park_new_plugin_disabled(Some(&profile), &plugin);
        assert!(!enablement::is_enabled(&profile, "tweaks"));
        let _ = std::fs::remove_dir_all(&profile);
    }

    #[test]
    fn the_consent_body_says_what_it_does_and_that_it_starts_off() {
        // The whole argument of ADR-021's consent section, in one assertion:
        // a prompt that says "wants to run code" is answered yes by
        // everybody, and one that names the effect is not.
        let plugin = fixture(r#"{"id":"t","name":"T","entry":"m.ts","capabilities":["flags.write"]}"#);
        let consent::Verdict::Ask(prompt) = consent::verdict(&plugin) else {
            panic!("code must be asked about")
        };
        let body = consent_body(&prompt);
        assert!(body.contains("graphics backend"), "{body}");
        assert!(body.contains("present mode"), "{body}");
        assert!(body.contains("starts switched off"), "{body}");
        assert!(!body.contains("run code"), "{body}");
        assert!(prompt.heading().contains("will be able to"), "{}", prompt.heading());
    }

    #[test]
    fn the_builtin_consent_body_does_not_claim_it_starts_switched_off() {
        // The whole reason `consent_body_for_builtin` exists rather than
        // reusing `consent_body` outright: a built-in ships enabled by
        // default (`enablement::SHIPS_DISABLED` is the only exception) and
        // may already have been running, denied, for as long as the profile
        // has existed. "It starts switched off" would be false of exactly
        // the plugin this dialog exists to explain.
        let plugin = fixture(
            r#"{"id":"discord-presence","name":"Discord Presence","entry":"main.ts",
                "capabilities":["presence.set","log"]}"#,
        );
        let consent::Verdict::Ask(prompt) = consent::verdict(&plugin) else {
            panic!("code must be asked about")
        };
        let body = consent_body_for_builtin(&prompt);
        assert!(!body.contains("starts switched off"), "{body}");
        assert!(body.contains(Capability::PresenceSet.consequence()), "{body}");
        assert!(body.contains("Enabled switch"), "{body}");
    }

    #[test]
    fn several_due_built_ins_share_one_dialog_that_names_each_and_says_how_to_allow_some() {
        // The stack of six was one dialog per plugin. Several due at once are
        // one dialog now, so it has to say whose permissions it covers, or
        // Allow would be a grant the user could not attribute, and how to
        // allow fewer than all.
        let ask = |json: &str| {
            let consent::Verdict::Ask(p) = consent::verdict(&fixture(json)) else { panic!("asks") };
            p
        };
        let a = ask(r#"{"id":"a","name":"Alpha","entry":"m.ts","capabilities":["presence.set"]}"#);
        let b = ask(r#"{"id":"b","name":"Beta","entry":"m.ts","capabilities":["flags.write"]}"#);

        let (heading, body) = builtin_consent_text(&[a.clone(), b]);
        assert!(heading.starts_with("Built-in plugins"), "{heading}");
        assert!(body.contains("Alpha") && body.contains("Beta"), "{body}");
        assert!(body.contains(Capability::PresenceSet.consequence()), "{body}");
        assert!(body.contains(Capability::FlagsWrite.consequence()), "{body}");
        assert!(body.contains("Not now"), "must say how to allow only some: {body}");
        assert!(!body.contains("starts switched off"), "{body}");

        // One plugin keeps its own wording.
        let (heading, _) = builtin_consent_text(&[a]);
        assert_eq!(heading, "Alpha will be able to:");
    }

    #[test]
    fn a_capability_row_names_the_denial_only_when_one_was_recorded() {
        let plain = capability_row_subtitle(Capability::PresenceSet, false);
        let refused = capability_row_subtitle(Capability::PresenceSet, true);
        assert_eq!(plain, Capability::PresenceSet.consequence());
        assert!(refused.starts_with(Capability::PresenceSet.consequence()));
        assert!(refused.contains("refused"), "{refused}");
        assert_ne!(plain, refused);
    }

    #[test]
    fn a_built_in_that_has_never_been_asked_is_not_marked_seen() {
        // `maybe_prompt_builtin_consent` itself needs a display to exercise
        // end to end; this pins the guard it reads before ever building a
        // dialog, the same way the rest of this file tests the logic around
        // GTK widgets rather than the widgets themselves.
        let dir = std::env::temp_dir().join("cordial-settings-builtin-consent-unseen");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        assert!(!consent::has_been_asked(&consent::seen_path_in(&dir), "discord-presence"));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
