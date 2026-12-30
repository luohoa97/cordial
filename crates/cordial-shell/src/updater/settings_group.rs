//! What Settings says about Roblox updates.

use libadwaita as adw;
use libadwaita::{glib, gtk};
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use cordial_update::changelog::{self, Entry, Notes, Release};
use cordial_update::download::{Refusal, Source, URL_ENV};
use cordial_update::metered::{self, Metered};
use cordial_update::settings::{Automatic, DownloadOn};
use cordial_update::{version, Unreachable};
use crate::install;
use crate::settings::persist;
use crate::shell_config::ShellConfig;
use super::{Checked, on_worker};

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
pub(super) fn status_lines(checked: &Option<Checked>, automatic: Automatic) -> (String, String) {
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
pub(super) fn check_outcome(checked: &Checked) -> (String, bool) {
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

pub(super) fn version_line(recorded: Option<String>, missing: bool) -> String {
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
pub(super) fn release_lines_full(release: &Result<(Release, Notes), Unreachable>, entries: Option<&[Entry]>) -> (String, String) {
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
