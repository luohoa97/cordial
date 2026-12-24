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
use crate::shell_config::ShellConfig;
use cordial_shell::profile;
use cordial_shell::secrets::{self, Choice};

use super::{choose_file, notice, offer_destructive, suffix_button};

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
/// Returns the progress meter too, for the caller to put under the row: a bar
/// inside an `AdwActionRow` fights the suffix buttons for width. Every action
/// calls the one `refresh` closure when it ends, or the row goes stale.
///
/// A file or Sober's build is *imported* into the store, never followed
/// (ADR-054). **Import from Sober is offered only when Sober's directory holds a
/// build the store does not**, and nothing here says Cordial depends on Sober.
pub(crate) fn build_build_row(window: &gtk::Window, on_changed: Rc<dyn Fn()>) -> (Vec<adw::ActionRow>, Rc<Meter>) {
    let row = adw::ActionRow::builder().title("Roblox build").build();

    // Three rows, not three buttons on one: a row's suffixes are not given the
    // width they ask for before its title and subtitle are, and with three
    // buttons beside them the build's own line wrapped to one word a row.
    let download = suffix_button(&row, "Download Roblox");

    let file_row = adw::ActionRow::builder()
        .title("Import from a file")
        .subtitle("Copy an APK you already have into Cordial. It is checked like a download.")
        .build();
    let import_file = suffix_button(&file_row, "Import…");

    let sober_row = adw::ActionRow::builder()
        .title("Import from Sober")
        .subtitle(
            "Sober has a Roblox build Cordial does not. Copying it does not change Sober's files, \
             and Cordial does not follow Sober's updates.",
        )
        .build();
    let import_sober = suffix_button(&sober_row, "Import…");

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
            // Off the GTK thread, hidden until it answers: `sober_offer` streams
            // Sober's 116 MB engine past a version scanner, which blocked
            // opening Settings for about half a second whenever Sober is
            // installed (about 0.4 ms when it is not).
            sober_row.set_visible(false);
            let sober_row = sober_row.clone();
            crate::updater::on_worker(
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

    (vec![row, file_row, sober_row], meter)
}

/// One handler, two meanings, decided by whether a download is running --
/// `Some` while it is, holding the token that stops it. Two handlers (one to
/// start, one connected later to cancel) both fire on the second press, and
/// the first of them starts another download.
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
                button.set_label("Download Roblox");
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
        crate::updater::on_worker_reporting(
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
            choose_file(&window, "Choose the Roblox APK", false, move |path| {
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
const STORES: [(Choice, &str); 3] =
    [(Choice::Automatic, "Automatic"), (Choice::Keyring, "Keyring only"), (Choice::File, "File only")];

/// Where a sign-in goes under `requested`, the word `CORDIAL_SECRET_STORE` or
/// the saved choice gives, when the keyring answers `keyring`.
fn where_sign_in_is_kept(requested: &str, keyring: Result<(), String>) -> String {
    match (requested, keyring) {
        ("auto" | "keyring", Ok(())) => "Kept in the desktop keyring.".to_string(),
        ("keyring", Err(why)) => format!("Not being saved, so you will be signed out: {why}."),
        ("auto", Err(why)) => format!("Kept in a plain-text file in each profile, because {why}."),
        _ => "Kept in a plain-text file in each profile.".to_string(),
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
            let line = where_sign_in_is_kept(&requested, keyring);
            match overridden {
                Some(v) => format!("{line} Set by CORDIAL_SECRET_STORE={v}, which overrides this."),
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
        claims.push(profile::acquire(&name).map_err(|e| format!("close Roblox first. {e}"))?);
    }
    let dirs: Vec<_> = claims.iter().map(|c| c.profile_dir().to_path_buf()).collect();
    secrets::change(choice, &dirs)
}

fn sign_in_row(window: &gtk::Window) -> adw::ComboRow {
    let row = adw::ComboRow::builder()
        .title("Saved sign-in")
        .model(&gtk::StringList::new(&STORES.map(|(_, label)| label)))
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
        row.set_subtitle("Moving…");
        let row = row.clone();
        let window = window.clone();
        glib::spawn_future_local(async move {
            let moved = gtk::gio::spawn_blocking(move || change_sign_in_store(choice)).await;
            let failed = match moved {
                Ok(Ok(())) => None,
                Ok(Err(why)) => Some(why),
                Err(_) => Some("the move stopped unexpectedly".to_string()),
            };
            row.set_sensitive(true);
            row.set_selected(saved());
            show_where_sign_in_is_kept(&row);
            if let Some(why) = failed {
                notice(&window, "The sign-in was not moved", &format!("It is still where it was: {why}"));
            }
        });
    });
    row
}

/// "Roblox" — where the build is.
///
/// The whole reason `cordial-shell` could not launch anything: nothing
/// persisted where a Roblox build lived, so the only route to a running client
/// was a hand-typed command line. Both rows here are *overrides* — left empty,
/// which is the normal state, `install::locate` looks for a build every time,
/// because a remembered "yes it is installed" goes stale the moment somebody
/// moves it.
pub(super) fn build_roblox_page(
    parent: &impl IsA<gtk::Window>,
    config: Rc<RefCell<ShellConfig>>,
) -> adw::PreferencesPage {
    let page =
        adw::PreferencesPage::builder().title("Roblox").name("roblox").icon_name("applications-games-symbolic").build();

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

/// Deletes the profile's engine data, unless a client has the profile open.
fn clear_data_row(window: &gtk::Window, profile_name: &str, profile_dir: Option<&Path>) -> adw::ActionRow {
    let bytes = profile_dir.map(cordial_shell::profile::engine_data_bytes).unwrap_or(0);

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

    let clear = suffix_button(&clear_row, "Clear");
    clear.add_css_class("destructive-action");
    // Nothing to clear is not a reason to draw a button that cannot work, the
    // same rule the plugin gear and the remove-dialog checkbox already follow.
    clear.set_sensitive(bytes > 0 && profile_dir.is_some());
    {
        let window = window.clone();
        let name = profile_name.to_string();
        let row = clear_row.clone();
        let clear_btn = clear.clone();
        clear.connect_clicked(move |_| {
            // A client holding the profile has these files open, and deleting
            // them under it is how a profile gets half-removed while something
            // is still writing to it. ADR-012's lock is what answers "is
            // anything using this", so ask it rather than guessing from a
            // process list.
            if let Err(e) = cordial_shell::profile::acquire(&name) {
                notice(
                    &window,
                    "Roblox is open",
                    &format!(
                        "Close the client using the {name} profile first, then clear its data.

{e}"
                    ),
                );
                return;
            }

            let dialog = adw::AlertDialog::builder()
                .heading("Clear Roblox's stored data?")
                .body(
                    "Its downloaded assets, caches and local storage for this profile are deleted, and downloaded again as you use Roblox.

You stay signed in, and your plugins and what you allowed them to do are untouched.",
                )
                .build();
            offer_destructive(&dialog, "clear", "Clear");

            let row = row.clone();
            let clear_btn = clear_btn.clone();
            let name = name.clone();
            dialog.connect_response(None, move |_, response| {
                if response == "clear" {
                    match cordial_shell::profile::clear_engine_data(&name) {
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
            });
            dialog.present(Some(&window));
        });
    }
    clear_row
}

/// Clears what the launcher's cards and search rows show. Works while a client
/// runs: the client reads the file again before it adds to it.
fn history_row(window: &gtk::Window, dir: PathBuf, profile: &str) -> adw::ActionRow {
    use cordial_shell::play_history;

    let none = format!("Nothing played on the {profile} profile yet.");
    let games = play_history::load(&dir).map_or(1, |games| games.len());
    let row = adw::ActionRow::builder()
        .title("Clear play history")
        .subtitle(match games {
            0 => none.clone(),
            1 => "One game, with your time in it. It is only on this computer.".into(),
            n => format!("{n} games, with your time in each. It is only on this computer."),
        })
        .build();
    let clear = suffix_button(&row, "Clear");
    clear.set_sensitive(games > 0);
    clear.add_css_class("destructive-action");
    let (window, shown) = (window.clone(), row.clone());
    clear.connect_clicked(move |clear| {
        let dialog = adw::AlertDialog::builder()
            .heading("Clear play history?")
            .body("The games you played on this profile, your time in them and how they ran are deleted. This cannot be undone.")
            .build();
        offer_destructive(&dialog, "clear", "Clear");
        let (dir, none, row, clear) = (dir.clone(), none.clone(), shown.clone(), clear.clone());
        dialog.connect_response(Some("clear"), move |_, _| match play_history::clear(&dir) {
            Ok(()) => {
                row.set_subtitle(&none);
                clear.set_sensitive(false);
            }
            Err(e) => row.set_subtitle(&format!("Could not clear it: {e}")),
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
        assert!(where_sign_in_is_kept("auto", Ok(())).contains("keyring"));
        assert!(where_sign_in_is_kept("auto", gone()).contains("file in each profile, because"));
        assert!(where_sign_in_is_kept("keyring", gone()).contains("signed out"));
        assert!(!where_sign_in_is_kept("keyring", gone()).contains("file"));
        assert!(where_sign_in_is_kept("file", Ok(())).contains("plain-text file"));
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
}
