//! The Roblox page's stored data, and the build rows the Version page borrows.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use libadwaita as adw;
use libadwaita::glib;
use libadwaita::gtk;
use libadwaita::prelude::*;

use crate::download_progress::Meter;
use crate::install;
use crate::shell_config::{ServerChoice, ShellConfig};
use cordial_shell::i18n::{fill, noop, tr, trn};
use cordial_shell::profile;
use cordial_shell::secrets::{self, Choice};

use super::{choose_file, detail, notice, offer_destructive, save_combo, suffix_button, translated};

/// The lines under "Roblox build": which build a profile on Latest runs and how
/// it came to be in the store. `overridden` (`CORDIAL_APK`) replaces the store
/// for a run, so it is said first.
fn build_subtitle(latest: Option<&cordial_update::store::Entry>, overridden: bool) -> String {
    let mut lines = Vec::new();
    if overridden {
        lines.push(tr("CORDIAL_APK names the build for this run. The store is not used while it is set."));
    }
    match latest {
        Some(entry) => {
            lines.push(fill(&tr("Roblox {version} runs on profiles set to Latest"), &[("version", &entry.version)]));
            if let Some(p) = &entry.provenance {
                lines.push(p.label());
            }
        }
        None => lines.push(tr("No build yet. Press Download Roblox.")),
    }
    lines.join("\n")
}

/// The build row and its imports. Returns the progress meter for the caller to
/// put under the row, as a bar in an `AdwActionRow` fights the suffix buttons,
/// and `refresh`, for a change to the store made elsewhere.
/// Every action ends by calling `refresh`. A file or Sober's build is imported
/// into the store, never followed (ADR-054); Import from Sober is offered only
/// when Sober holds a build the store does not.
pub(crate) fn build_build_row(
    window: &gtk::Window,
    on_changed: Rc<dyn Fn()>,
) -> (Vec<adw::ActionRow>, Rc<Meter>, Rc<dyn Fn()>) {
    let row = adw::ActionRow::builder().title(tr("Roblox build")).build();

    // Three rows, not three buttons on one: a row's suffixes are not given the
    // width they ask for before its title and subtitle are, and with three
    // buttons beside them the build's own line wrapped to one word a row.
    let download = suffix_button(&row, &tr("Download Roblox"));

    let file_row = adw::ActionRow::builder()
        .title(tr("Import from a file"))
        .subtitle(tr("Copy an APK you already have into Cordial. It is checked like a download."))
        .build();
    let import_file = suffix_button(&file_row, &tr("Import…"));

    let sober_row = adw::ActionRow::builder()
        .title(tr("Import from Sober"))
        .subtitle(tr("Sober has a Roblox build Cordial does not. Copying it does not change Sober's files, \
             and Cordial does not follow Sober's updates."))
        .build();
    let import_sober = suffix_button(&sober_row, &tr("Import…"));

    let meter = Meter::new();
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
            row.set_subtitle(&glib::markup_escape_text(&build_subtitle(latest, install::override_apk().is_some())));
            let blocked = install::updates_blocked().is_some();
            download.set_sensitive(!blocked);
            import_file.set_sensitive(!blocked);
            // Off the GTK thread: `sober_offer` streams Sober's 116 MB engine
            // past a version scanner, about half a second when Sober is
            // installed.
            sober_row.set_visible(false);
            let sober_row = sober_row.clone();
            crate::worker::on_worker(
                || cordial_update::provider::import::sober_offer(&cordial_update::store::list()).is_some(),
                move |offered| sober_row.set_visible(offered),
            );
            import_sober.set_sensitive(!blocked);
            // The list of what is kept changes when this row's answer does.
            on_changed();
        })
    };
    refresh();

    // One flag for every action on the row: they all write the store's one
    // install directory, and the second would be refused by its lock with a
    // sentence about "another Cordial".
    let busy = Rc::new(Cell::new(false));

    wire_download(&download, &import_sober, &import_file, &meter, &refresh, &busy);
    let import = importer([download, import_sober.clone(), import_file.clone()], &meter, &refresh, &busy);
    wire_imports(window, &import_sober, &import_file, import);

    (vec![row, file_row, sober_row], meter, refresh)
}

/// One handler for both meanings: `Some` while a download runs, holding the
/// token that stops it. With two handlers the second press fires both, and the
/// first starts another download.
fn wire_download(
    download: &gtk::Button,
    import_sober: &gtk::Button,
    import_file: &gtk::Button,
    meter: &Rc<Meter>,
    refresh: &Rc<dyn Fn()>,
    busy: &Rc<Cell<bool>>,
) {
    let running: Rc<RefCell<Option<Arc<cordial_update::provider::Cancel>>>> = Rc::new(RefCell::new(None));
    let (meter, refresh, busy) = (meter.clone(), refresh.clone(), busy.clone());
    let (import_sober, import_file) = (import_sober.clone(), import_file.clone());
    download.connect_clicked(move |button| {
        if let Some(cancel) = running.borrow().as_ref() {
            cancel.stop();
            button.set_sensitive(false);
            button.set_label(&tr("Stopping..."));
            return;
        }
        if busy.get() {
            return;
        }
        busy.set(true);
        let cancel = Arc::new(cordial_update::provider::Cancel::new());
        *running.borrow_mut() = Some(cancel.clone());
        meter.start();
        button.set_label(&tr("Cancel"));
        import_sober.set_sensitive(false);
        import_file.set_sensitive(false);

        let (button, meter_done, refresh, running, busy) =
            (button.clone(), meter.clone(), refresh.clone(), running.clone(), busy.clone());
        let meter_step = meter.clone();
        crate::worker::on_worker_reporting(
            move |report: &dyn Fn(cordial_update::provider::Progress)| {
                // `Newest`, the same as the update window. The mirror is the
                // only source (ADR-054): pressing this downloads the newest
                // build and never copies Sober's.
                cordial_update::provider::update_store(
                    &cordial_update::install::Store::live(cordial_shell::profile::all_pinned_versions),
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
                button.set_label(&tr("Download Roblox"));
                match outcome {
                    Ok(version) => meter_done.finish(&version),
                    // A stop is not a failure and must not be drawn as one;
                    // `updater.rs` makes the same distinction.
                    Err(why) if why == cordial_update::Unreachable::Cancelled.to_string() => meter_done.stopped(),
                    Err(why) => meter_done.failed(&why),
                }
                // After the outcome either way: a failed install can still
                // have left the row's answer different from what it was.
                refresh();
            },
        );
    });
}

/// An import, whichever kind: what it files is the closure's business.
type Import = Rc<dyn Fn(Box<dyn FnOnce() -> Result<String, String> + Send>)>;

/// Both imports end the same way and differ only in what they file.
fn importer(buttons: [gtk::Button; 3], meter: &Rc<Meter>, refresh: &Rc<dyn Fn()>, busy: &Rc<Cell<bool>>) -> Import {
    let (meter, refresh, busy) = (meter.clone(), refresh.clone(), busy.clone());
    Rc::new(move |work| {
        if busy.get() {
            return;
        }
        busy.set(true);
        meter.start();
        for b in &buttons {
            b.set_sensitive(false);
        }
        let (meter_done, refresh, busy, buttons) = (meter.clone(), refresh.clone(), busy.clone(), buttons.clone());
        let meter_step = meter.clone();
        crate::worker::on_worker_reporting(
            move |_: &dyn Fn(cordial_update::provider::Progress)| work(),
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
}

fn wire_imports(window: &gtk::Window, import_sober: &gtk::Button, import_file: &gtk::Button, import: Import) {
    {
        let import = import.clone();
        import_sober.connect_clicked(move |_| {
            import(Box::new(|| {
                let found = cordial_update::provider::import::detect_sober()
                    .ok_or_else(|| "Sober's package directory holds no Roblox build any more.".to_string())?;
                cordial_update::provider::import_and_tidy(
                    &found,
                    cordial_update::store::Source::Sober,
                    &cordial_update::install::Store::live(cordial_shell::profile::all_pinned_versions),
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
            choose_file(&window, &tr("Choose the Roblox APK"), false, move |path| {
                import(Box::new(move || {
                    let found = cordial_update::provider::import::from_file(&path)?;
                    cordial_update::provider::import_and_tidy(
                        &found,
                        cordial_update::store::Source::for_path(&path),
                        &cordial_update::install::Store::live(cordial_shell::profile::all_pinned_versions),
                        &cordial_update::provider::Cancel::new(),
                        &mut |_| {},
                    )
                    .map_err(|e| e.to_string())
                }));
            });
        });
    }
}

/// The row's choices, in the order it shows them.
const STORES: [(Choice, &str); 3] = [
    (Choice::Automatic, noop("Automatic")),
    (Choice::Keyring, noop("Keyring only")),
    (Choice::File, noop("File only")),
];

/// Where a sign-in goes under `requested`, the word `CORDIAL_SECRET_STORE` or
/// the saved choice gives, when the keyring answers `keyring`. `encrypted` is whether
/// a profile's is in an encrypted file already (ADR-099).
fn where_sign_in_is_kept(requested: &str, keyring: Result<(), String>, encrypted: bool) -> String {
    match (requested, keyring) {
        ("auto" | "keyring", Ok(())) if encrypted => {
            tr("Kept in an encrypted file in each profile, with the key in the desktop keyring. A profile not \
                started since moves there when it next is.")
        }
        ("auto", Err(why)) if encrypted => fill(
            &tr("Kept in a plain-text file in each profile, because {why}. Where it is already encrypted, \
                 you stay signed out until the keyring can be used."),
            &[("why", &why)],
        ),
        ("auto" | "keyring", Ok(())) => tr("Kept in the desktop keyring."),
        ("keyring", Err(why)) => fill(&tr("Not being saved, so you will be signed out: {why}."), &[("why", &why)]),
        ("auto", Err(why)) => fill(&tr("Kept in a plain-text file in each profile, because {why}."), &[("why", &why)]),
        _ => tr("Kept in a plain-text file in each profile."),
    }
}

fn show_where_sign_in_is_kept(row: &adw::ComboRow) {
    let row = row.clone();
    glib::spawn_future_local(async move {
        // Off the GTK thread: a keyring that has to be started can take seconds.
        let line = gtk::gio::spawn_blocking(|| {
            let overridden = secrets::overridden();
            let requested = secrets::requested();
            let keyring = if requested == "file" { Ok(()) } else { secrets::usable() };
            let encrypted =
                profile::list().iter().any(|name| profile::dir(name).is_ok_and(|dir| secrets::encrypted(&dir)));
            let line = where_sign_in_is_kept(&requested, keyring, encrypted);
            match overridden {
                Some(v) => {
                    format!(
                        "{line} {}",
                        fill(
                            &tr("Set by {variable}, which overrides this."),
                            &[("variable", &format!("CORDIAL_SECRET_STORE={v}"))]
                        )
                    )
                }
                None => line,
            }
        })
        .await;
        if let Ok(line) = line {
            row.set_subtitle(&line);
        }
    });
}

/// Move every profile's sign-in to where `choice` keeps it, holding each
/// profile so that no client starts or is running meanwhile.
fn change_sign_in_store(choice: Choice) -> Result<(), String> {
    let mut claims = Vec::new();
    for name in profile::list() {
        claims.push(profile::acquire(&name).map_err(|e| fill(&tr("close Roblox first. {why}"), &[("why", &e)]))?);
    }
    let dirs: Vec<_> = claims.iter().map(|c| c.profile_dir().to_path_buf()).collect();
    secrets::change(choice, &dirs)
}

fn sign_in_row(window: &gtk::Window) -> adw::ComboRow {
    let row = adw::ComboRow::builder()
        .title(tr("Saved sign-in"))
        // The subtitle quotes the keyring's own error.
        .use_markup(false)
        .model(&translated(&STORES.map(|(_, label)| label)))
        .build();
    let saved = || STORES.iter().position(|(c, _)| *c == secrets::saved()).unwrap_or(0) as u32;
    row.set_selected(saved());
    // The variable wins, so a choice made here would do nothing.
    row.set_sensitive(secrets::overridden().is_none());
    show_where_sign_in_is_kept(&row);

    let window = window.clone();
    row.connect_selected_notify(move |row| {
        let selected = row.selected();
        // Also how putting the row back after a failure does nothing.
        let Some(&(choice, _)) = STORES.get(selected as usize).filter(|_| selected != saved()) else { return };
        row.set_sensitive(false);
        row.set_subtitle(&tr("Moving…"));
        let row = row.clone();
        let window = window.clone();
        glib::spawn_future_local(async move {
            let moved = gtk::gio::spawn_blocking(move || change_sign_in_store(choice)).await;
            let failed = match moved {
                Ok(Ok(())) => None,
                Ok(Err(why)) => Some(why),
                Err(_) => Some(tr("the move stopped unexpectedly")),
            };
            row.set_sensitive(true);
            row.set_selected(saved());
            show_where_sign_in_is_kept(&row);
            if let Some(why) = failed {
                notice(
                    &window,
                    &tr("The sign-in was not moved"),
                    &fill(&tr("It is still where it was: {why}"), &[("why", &why)]),
                );
            }
        });
    });
    row
}

/// The "Roblox" page: the chosen profile's stored data. The build lives on the
/// Version page.
pub(super) fn build_roblox_page(
    parent: &impl IsA<gtk::Window>,
    config: Rc<RefCell<ShellConfig>>,
    config_path: &Rc<PathBuf>,
) -> adw::PreferencesPage {
    let page =
        adw::PreferencesPage::builder().title("Roblox").name("roblox").icon_name("applications-games-symbolic").build();

    let servers = adw::PreferencesGroup::builder().title(tr("Servers")).build();
    let chosen = config.borrow().server;
    let server = adw::ComboRow::builder()
        .name("server")
        .title(tr("Server to join"))
        .subtitle(tr("For games you start from the launcher."))
        .model(&translated(&ServerChoice::ALL.map(|(_, label)| label)))
        .selected(ServerChoice::ALL.iter().position(|(choice, _)| *choice == chosen).unwrap_or(0) as u32)
        .build();
    server.add_suffix(&detail(&tr("Fewest players: the emptiest server Roblox lists. It can be far away.\n\n\
         It does not change private server links, or games you open inside Roblox or from your \
         browser. If no server is found, Roblox picks one as usual.")));
    save_combo(&server, &config, config_path, |c, i| c.server = ServerChoice::ALL[i as usize].0);
    servers.add(&server);
    page.add(&servers);

    // ---- stored data --------------------------------------------------------
    // Here rather than in General because it is Roblox's data, not Cordial's.
    let data_group = adw::PreferencesGroup::builder()
        .title(tr("Stored data"))
        .description(tr("Roblox keeps its downloaded assets, caches and local storage in this profile. \
             Clearing it does not sign you out and does not touch your plugins."))
        .build();

    data_group.add(&sign_in_row(parent.as_ref()));

    let profile_name = config.borrow().profile.clone();
    let profile_dir = cordial_shell::profile::dir(&profile_name).ok();
    data_group.add(&clear_data_row(parent.as_ref(), &profile_name, profile_dir.as_deref()));
    if let Some(dir) = profile_dir {
        data_group.add(&history_row(parent.as_ref(), dir, &profile_name));
    }
    page.add(&data_group);

    page
}

fn stored_subtitle(profile_name: &str, bytes: u64) -> String {
    match bytes {
        0 => fill(&tr("Nothing stored for the {profile} profile yet."), &[("profile", &profile_name)]),
        _ => fill(
            &tr("{size} for the {profile} profile. It is downloaded again as you use Roblox."),
            &[("size", &cordial_shell::profile::human_bytes(bytes)), ("profile", &profile_name)],
        ),
    }
}

/// Deletes the profile's engine data, unless a client has the profile open.
fn clear_data_row(window: &gtk::Window, profile_name: &str, profile_dir: Option<&Path>) -> adw::ActionRow {
    let clear_row = adw::ActionRow::builder()
        .title(tr("Clear Roblox's stored data"))
        // A failed clear names the folder.
        .use_markup(false)
        .subtitle(tr("Counting…"))
        .build();

    let clear = suffix_button(&clear_row, &tr("Clear"));
    clear.add_css_class("destructive-action");
    // Nothing to clear is not a reason to draw a button that cannot work, the
    // same rule the plugin gear and the remove-dialog checkbox already follow.
    clear.set_sensitive(false);
    {
        let (row, clear) = (clear_row.clone(), clear.clone());
        let (name, dir) = (profile_name.to_string(), profile_dir.map(Path::to_path_buf));
        glib::spawn_future_local(async move {
            // Off the GTK thread: a played profile holds tens of thousands of files.
            let count = move || dir.map_or(0, |dir| cordial_shell::profile::engine_data_bytes(&dir));
            let bytes = gtk::gio::spawn_blocking(count).await.unwrap_or(0);
            row.set_subtitle(&stored_subtitle(&name, bytes));
            clear.set_sensitive(bytes > 0);
        });
    }
    {
        let window = window.clone();
        let name = profile_name.to_string();
        let row = clear_row.clone();
        let clear_btn = clear.clone();
        clear.connect_clicked(move |_| {
            // A client holding the profile has these files open; ADR-012's lock
            // says whether anything is using them.
            if let Err(e) = cordial_shell::profile::acquire(&name) {
                notice(
                    &window,
                    &tr("Roblox is open"),
                    &format!(
                        "{}\n\n{e}",
                        fill(
                            &tr("Close the client using the {profile} profile first, then clear its data."),
                            &[("profile", &name)],
                        )
                    ),
                );
                return;
            }

            let dialog = adw::AlertDialog::builder()
                .heading(tr("Clear Roblox's stored data?"))
                .body(
                    tr("Its downloaded assets, caches and local storage for this profile are deleted, and downloaded again as you use Roblox.\n\nYour saved sign-in, your plugins and what you allowed them to do are untouched. A sign-in made inside Rosemary is deleted."),
                )
                .build();
            offer_destructive(&dialog, "clear", &tr("Clear"));

            let row = row.clone();
            let clear_btn = clear_btn.clone();
            let name = name.clone();
            dialog.connect_response(None, move |_, response| {
                if response != "clear" {
                    return;
                }
                row.set_subtitle(&tr("Clearing…"));
                clear_btn.set_sensitive(false);
                let (row, clear_btn, name) = (row.clone(), clear_btn.clone(), name.clone());
                // Closing the window must not end the process halfway through.
                let hold = gtk::gio::Application::default().map(|app| app.hold());
                glib::spawn_future_local(async move {
                    let profile = name.clone();
                    let cleared =
                        gtk::gio::spawn_blocking(move || cordial_shell::profile::clear_engine_data(&profile)).await;
                    match cleared.unwrap_or_else(|_| Err(tr("it stopped unexpectedly"))) {
                        Ok(freed) => row.set_subtitle(&fill(
                            &tr("Cleared {size}. Nothing stored for the {profile} profile now."),
                            &[("size", &cordial_shell::profile::human_bytes(freed)), ("profile", &name)],
                        )),
                        // Said on the row rather than only to stderr: this is a
                        // destructive control and "did it work" is the only
                        // question the person pressing it has.
                        Err(e) => {
                            row.set_subtitle(&fill(&tr("Could not clear it: {why}"), &[("why", &e)]));
                            clear_btn.set_sensitive(true);
                        }
                    }
                    drop(hold);
                });
            });
            dialog.present(Some(&window));
        });
    }
    clear_row
}

fn history_subtitle(games: &std::io::Result<usize>, none: &str) -> String {
    match games {
        Ok(0) => none.into(),
        Ok(n) => fill(
            &trn(
                "One game, with your time in it. It is only on this computer.",
                "{n} games, with your time in each. It is only on this computer.",
                *n as u64,
            ),
            &[("n", n)],
        ),
        Err(e) => fill(&tr("Could not read it: {why}"), &[("why", e)]),
    }
}

/// Clears what the launcher's cards and search rows show. Works while a client
/// runs: the client reads the file again before it adds to it.
fn history_row(window: &gtk::Window, dir: PathBuf, profile: &str) -> adw::ActionRow {
    use cordial_shell::play_history;

    let none = fill(&tr("Nothing played on the {profile} profile yet."), &[("profile", &profile)]);
    let games = play_history::load(&dir).map(|games| games.len());
    let row =
        adw::ActionRow::builder().title(tr("Clear play history")).subtitle(history_subtitle(&games, &none)).build();
    let clear = suffix_button(&row, &tr("Clear"));
    // One that cannot be read is still there to clear.
    clear.set_sensitive(!matches!(games, Ok(0)));
    clear.add_css_class("destructive-action");
    let (window, shown) = (window.clone(), row.clone());
    clear.connect_clicked(move |clear| {
        let dialog = adw::AlertDialog::builder()
            .heading(tr("Clear play history?"))
            .body(tr("The games you played on this profile, your time in them and how they ran are deleted. This cannot be undone."))
            .build();
        offer_destructive(&dialog, "clear", &tr("Clear"));
        let (dir, none, row, clear) = (dir.clone(), none.clone(), shown.clone(), clear.clone());
        dialog.connect_response(Some("clear"), move |_, _| match play_history::clear(&dir) {
            Ok(()) => {
                row.set_subtitle(&none);
                clear.set_sensitive(false);
            }
            Err(e) => row.set_subtitle(&fill(&tr("Could not clear it: {why}"), &[("why", &e)])),
        });
        dialog.present(Some(&window));
    });
    row
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sign_in_row_says_where_each_choice_keeps_it() {
        let gone = || Err("the desktop keyring is locked".to_string());
        assert!(where_sign_in_is_kept("auto", Ok(()), false).contains("keyring"));
        assert!(where_sign_in_is_kept("auto", gone(), false).contains("file in each profile, because"));
        assert!(where_sign_in_is_kept("keyring", gone(), false).contains("signed out"));
        assert!(!where_sign_in_is_kept("keyring", gone(), false).contains("file"));
        assert!(where_sign_in_is_kept("file", Ok(()), false).contains("plain-text file"));
        assert!(where_sign_in_is_kept("auto", Ok(()), true).contains("encrypted"));
        assert!(where_sign_in_is_kept("auto", gone(), true).contains("stay signed out"));
    }

    #[test]
    fn a_history_that_cannot_be_read_is_not_counted_as_one_game() {
        let broken = Err(std::io::Error::other("expected value at line 1 column 1"));
        let said = history_subtitle(&broken, "Nothing played.");
        assert_eq!(said, "Could not read it: expected value at line 1 column 1");
        assert!(history_subtitle(&Ok(1), "Nothing played.").starts_with("One game"));
    }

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
            known_broken: false,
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

    #[test]
    #[ignore = "needs a display; run alone with --ignored"]
    fn why_the_sign_in_or_the_clear_failed_is_shown_as_written() {
        adw::init().unwrap();
        let window = gtk::Window::new();
        for row in [sign_in_row(&window).upcast(), clear_data_row(&window, "default", None)] {
            let row: adw::ActionRow = row;
            row.set_subtitle("Could not: /R&D said <no>");
            assert!(crate::shows(&row, "Could not: /R&D said <no>"), "{}", row.title());
        }
    }

    #[test]
    #[ignore = "needs a display; run alone with --ignored"]
    fn the_stored_data_is_counted_after_the_row_is_there() {
        adw::init().unwrap();
        let profile = tempfile::tempdir().unwrap();
        std::fs::create_dir(profile.path().join("data")).unwrap();
        std::fs::write(profile.path().join("data/asset"), [0; 4200]).unwrap();
        let row = clear_data_row(&gtk::Window::new(), "default", Some(profile.path()));
        assert_eq!(row.subtitle().unwrap(), "Counting…");
        let context = glib::MainContext::default();
        while row.subtitle().unwrap() == "Counting…" {
            context.iteration(true);
        }
        assert_eq!(row.subtitle().unwrap(), stored_subtitle("default", 4200));
    }
}
