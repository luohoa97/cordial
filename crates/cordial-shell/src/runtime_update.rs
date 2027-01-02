//! Runtime updates (Rosemary today) under the same settings as Roblox builds,
//! through `updater::update_settings`: Manual never asks the network, Ask waits
//! on a dialog, Background installs only when the connection allows. Nothing
//! swaps a runtime those settings did not allow. The answer is kept for the
//! process, so the launch check and the Version page show the same pending
//! update.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Mutex;

use cordial_shell::i18n::{fill, tr};
use libadwaita as adw;
use libadwaita::gtk;
use libadwaita::prelude::*;

use cordial_update::metered;
use cordial_update::settings::{Automatic, Plan};

use crate::shell_config::ShellConfig;
use crate::updater::update_settings;
use crate::worker::{on_worker, on_worker_reporting};

/// What the update check does off the main thread. `Ok(None)` is "current, or
/// nothing managed to update".
pub type UpdateCheck = Box<dyn FnOnce() -> Result<Option<String>, String> + Send>;

static PENDING: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());

/// The newer version a check found for `runtime`, if one is waiting.
pub fn pending(runtime: &str) -> Option<String> {
    PENDING.lock().ok()?.get(runtime).cloned()
}

pub fn set_pending(runtime: &str, version: Option<String>) {
    if let Ok(mut map) = PENDING.lock() {
        match version {
            Some(v) => map.insert(runtime.to_string(), v),
            None => map.remove(runtime),
        };
    }
}

/// What the settings allow once a check has found an update.
#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    /// Nothing was asked of the network.
    NoCheck,
    /// Install without asking.
    Install,
    /// Leave it pending. `dialog` is whether to open the dialog now: only Auto
    /// update = Ask does, as for Roblox; a held download is shown, not forced.
    Wait { dialog: bool },
}

pub fn action(config: &ShellConfig, metered: metered::Metered) -> Action {
    match update_settings(config).plan(metered) {
        Plan::DoNotCheck => Action::NoCheck,
        Plan::CheckAndDownload => Action::Install,
        Plan::CheckAndAsk { .. } => Action::Wait { dialog: config.automatic_updates == Automatic::Ask },
    }
}

/// The check at launch, for every runtime that has one.
pub fn on_launch(
    parent: &gtk::Window,
    config: Rc<RefCell<ShellConfig>>,
    runtimes: Vec<crate::runtime_versions::UpdatableRuntime>,
) {
    if config.borrow().automatic_updates == Automatic::Manual {
        return;
    }
    for runtime in runtimes {
        let (parent, config) = (parent.clone(), config.clone());
        let title = runtime.title.clone();
        let check = runtime.check;
        on_worker(move || (check(), metered::current()), {
            let cell = RefCell::new(Some((runtime.install, runtime.label)));
            move |(found, metered): (Result<Option<String>, String>, metered::Metered)| {
                let Some((install, label)) = cell.borrow_mut().take() else { return };
                let version = match found {
                    Ok(v) => v,
                    Err(why) => {
                        tracing::warn!(target: "update", "{title}: the update check failed, keeping the installed copy: {why}");
                        return;
                    }
                };
                set_pending(&title, version.clone());
                let Some(version) = version else { return };
                match action(&config.borrow(), metered) {
                    Action::NoCheck => {}
                    Action::Install => {
                        tracing::info!(target: "update", "installing {title} {version} in the background");
                        run_install(&title, install, None);
                    }
                    Action::Wait { dialog } => {
                        tracing::info!(target: "update", "{title} {version} is available; not installing until asked");
                        if dialog {
                            ask(&parent, &title, &label, &version, install);
                        }
                    }
                }
            }
        });
    }
}

fn ask(parent: &gtk::Window, title: &str, label: &str, version: &str, install: crate::runtime_versions::DownloadJob) {
    let dialog = adw::AlertDialog::builder()
        .heading(fill(&tr("{name} update available"), &[("name", &title)]))
        .body(fill(
            &tr("{current} is installed. {version} is available. The current one is kept as the previous version."),
            &[("current", &label), ("version", &version)],
        ))
        .build();
    dialog.add_responses(&[("later", &tr("Not now")), ("update", &tr("Update"))]);
    dialog.set_response_appearance("update", adw::ResponseAppearance::Suggested);
    // Not "update": Enter pressed on a dialog nobody asked for must not install.
    dialog.set_default_response(Some("later"));
    dialog.set_close_response("later");
    let (title, parent_for_result) = (title.to_string(), parent.clone());
    let install = RefCell::new(Some(install));
    dialog.connect_response(None, move |_, response| {
        if response != "update" {
            return;
        }
        if let Some(install) = install.borrow_mut().take() {
            run_install(&title, install, Some(parent_for_result.clone()));
        }
    });
    dialog.present(Some(parent));
}

/// Runs the install on a worker. With a window, says how it went; without one
/// (Background) it only logs, as Roblox's silent update does.
fn run_install(title: &str, install: crate::runtime_versions::DownloadJob, report_to: Option<gtk::Window>) {
    let title = title.to_string();
    on_worker_reporting(
        move |report: &dyn Fn(cordial_update::provider::Progress)| {
            install(&|p| report(p), &cordial_update::provider::Cancel::new())
        },
        |_| {},
        move |outcome: Result<String, String>| {
            match &outcome {
                Ok(done) => {
                    set_pending(&title, None);
                    tracing::info!(target: "update", "{done}");
                }
                Err(why) => {
                    tracing::warn!(target: "update", "{title} did not update, keeping the installed copy: {why}");
                    crate::download_progress::log_cause(why);
                }
            }
            if let Some(window) = report_to {
                let (heading, body) = match outcome {
                    Ok(done) => (fill(&tr("{name} updated"), &[("name", &title)]), done),
                    Err(why) => {
                        (
                            fill(&tr("{name} was not updated"), &[("name", &title)]),
                            format!("{why}\n\n{}", tr("The installed copy is untouched.")),
                        )
                    }
                };
                let dialog = adw::AlertDialog::builder().heading(heading).body(body).build();
                dialog.add_response("ok", &tr("OK"));
                dialog.present(Some(&window));
            }
        },
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use cordial_update::settings::DownloadOn;

    fn config(automatic: Automatic, metered_ok: bool) -> ShellConfig {
        ShellConfig {
            automatic_updates: automatic,
            download_on: DownloadOn { metered: metered_ok },
            ..ShellConfig::default()
        }
    }

    #[test]
    fn manual_never_checks_and_ask_asks_whatever_the_connection() {
        for m in [metered::Metered::No, metered::Metered::Yes] {
            assert_eq!(action(&config(Automatic::Manual, true), m), Action::NoCheck);
            assert_eq!(action(&config(Automatic::Ask, true), m), Action::Wait { dialog: true });
        }
    }

    #[test]
    fn background_installs_only_when_the_connection_allows_and_otherwise_waits_quietly() {
        assert_eq!(action(&config(Automatic::Background, false), metered::Metered::No), Action::Install);
        assert_eq!(
            action(&config(Automatic::Background, false), metered::Metered::Yes),
            Action::Wait { dialog: false }
        );
        assert_eq!(action(&config(Automatic::Background, true), metered::Metered::Yes), Action::Install);
    }

    #[test]
    fn a_pending_update_is_remembered_per_runtime_until_cleared() {
        set_pending("test-runtime", Some("1.2.3".into()));
        assert_eq!(pending("test-runtime").as_deref(), Some("1.2.3"));
        assert_eq!(pending("other"), None);
        set_pending("test-runtime", None);
        assert_eq!(pending("test-runtime"), None);
    }
}
