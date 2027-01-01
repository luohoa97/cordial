//! What Settings says about Roblox updates.

use libadwaita as adw;
use libadwaita::prelude::*;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use cordial_update::download::{Refusal, Source, URL_ENV};
use cordial_update::metered::{self, Metered};
use cordial_update::settings::{Automatic, DownloadOn};

use crate::install;
use crate::settings::persist;
use crate::shell_config::ShellConfig;
use crate::worker::on_worker;
use cordial_shell::i18n::{fill, noop, tr};

// The texts of `Automatic::label` and `Metered::describe`, which are in a crate without translations.
const _: [&str; 8] = [
    noop("Download automatically"),
    noop("Ask first"),
    noop("Only when I check"),
    noop("Cordial cannot tell whether this connection is metered"),
    noop("This connection is metered"),
    noop("This connection is not metered"),
    noop("This connection looks metered, such as a phone hotspot"),
    noop("This connection is probably not metered, but that is a guess"),
];

/// The Version page's "Updates" group: when Cordial looks for a build, and on
/// which connections it fetches one unasked.
pub(crate) fn build_update_group(config: Rc<RefCell<ShellConfig>>, config_path: Rc<PathBuf>) -> adw::PreferencesGroup {
    // The one place in Settings that names the mirror and the signature check.
    let group = adw::PreferencesGroup::builder().title(tr("Updates")).description(tr(SETTINGS_DESCRIPTION)).build();

    // Switches that cannot take effect say so here, from the user's actual
    // setting.
    if let Some(why) = install::updates_blocked() {
        let row = adw::ActionRow::builder().title(tr("Updates are off for this run")).subtitle(tr(why)).build();
        group.add(&row);
    }

    // Order has to match Automatic::index/from_index; the labels come from the
    // enum so the wording lives in one file rather than two.
    let model = crate::settings::translated(&[
        Automatic::Background.label(),
        Automatic::Ask.label(),
        Automatic::Manual.label(),
    ]);
    let automatic = adw::ComboRow::builder()
        .name("automatic_updates")
        .title(tr("Roblox updates"))
        .subtitle(tr(AUTO_UPDATE_SUBTITLE))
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
        .title(tr("Download on metered connection"))
        .subtitle(tr("Asking NetworkManager about this connection…"))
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
            .title(tr("Download source"))
            .subtitle(source_line(&Source::configured()))
            .use_markup(false)
            .build();
        group.add(&source_row);
    }
    group
}

/// What the dropdown means, in the three sentences the modes differ by.
pub(super) const AUTO_UPDATE_SUBTITLE: &str =
    noop("Ask first opens the changelog. Only when I check waits for the header-bar button.");

/// Said on the settings group. One sentence, and both halves matter.
pub(super) const SETTINGS_DESCRIPTION: &str =
    noop("Builds come from APKPure, and install only if Roblox's signing certificate signed them.");

/// What NetworkManager said and what the switch it sits under makes of it.
pub(super) fn connection_line(metered: Metered) -> String {
    let then = if metered.is_metered() {
        tr("Automatic downloads wait unless this is on.")
    } else {
        tr("Automatic downloads go ahead either way.")
    };
    format!("{}. {then}", tr(&metered.describe()))
}

/// What the download-source row says, asked of [`Source::configured`], which
/// also refuses a URL without a hash.
pub(super) fn source_line(configured: &Result<Source, Refusal>) -> String {
    match configured {
        Ok(source) => fill(
            &tr("{variable} points Cordial at a build you chose:\n{url}\nThis window does not fetch it; \
                 it shows what is installed and where a build comes from."),
            &[("variable", &URL_ENV), ("url", &source.url)],
        ),
        Err(refusal) => refusal.to_string(),
    }
}
