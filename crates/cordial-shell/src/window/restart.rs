//! "Restart" on the Settings card: ask, have the running client stop cleanly,
//! and let its child watch start it again once it has exited. Nothing is
//! started beside a client that has not, and none is signalled.

use super::alert;
use super::start_game::LaunchLifecycle;
use cordial_shell::i18n::{noop, tr};
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::{gio, glib};
use std::time::Duration;

/// How long the client has to exit. Its own teardown watchdog is shorter.
const GRACE: Duration = Duration::from_secs(30);

const STUCK: &str = noop("Roblox did not close, so it was not restarted. Close it, then press Play.");

/// `win.restart-game`, with the client's pid.
pub(super) fn action(window: &adw::Window, lifecycle: &LaunchLifecycle) -> gio::SimpleAction {
    let action = gio::SimpleAction::new("restart-game", Some(glib::VariantTy::UINT32));
    let (window, lifecycle) = (window.clone(), lifecycle.clone());
    action.connect_activate(move |_, pid| {
        let Some(pid) = pid.and_then(|v| v.get::<u32>()) else { return };
        let body = if crate::live_settings::place(pid).is_some() {
            tr("You will leave the server you are on. Roblox starts again and joins the same game, possibly on another server.")
        } else {
            tr("You will leave the server you are on. Roblox starts again.")
        };
        let dialog = adw::AlertDialog::builder().heading(tr("Restart the game?")).body(body).build();
        dialog.add_response("cancel", &tr("Cancel"));
        dialog.add_response("restart", &tr("Restart"));
        dialog.set_response_appearance("restart", adw::ResponseAppearance::Destructive);
        dialog.set_close_response("cancel");
        let (parent, lifecycle) = (window.clone(), lifecycle.clone());
        dialog.connect_response(Some("restart"), move |_, _| stop(&parent, &lifecycle, pid));
        dialog.present(Some(&window));
    });
    action
}

fn stop(window: &adw::Window, lifecycle: &LaunchLifecycle, pid: u32) {
    // Closed by the user while the question was up: they meant it. Or already
    // being restarted.
    if !crate::live_settings::is_running(pid) || lifecycle.restarting.get().is_some() {
        return;
    }
    let failed = {
        let (window, lifecycle) = (window.clone(), lifecycle.clone());
        move || {
            // Gone from `restarting` once the child watch has taken it.
            if lifecycle.restarting.get().is_some_and(|(p, _)| p == pid) {
                lifecycle.restarting.set(None);
                alert(window.upcast_ref(), noop("Roblox could not restart"), STUCK, &[]);
            }
        }
    };
    lifecycle.restarting.set(Some((pid, crate::live_settings::place(pid))));
    // No link: it is still loading, or another launcher has it.
    let Some(link) = crate::live_settings::link(pid) else { return failed() };
    glib::timeout_add_local_once(GRACE, failed);
    // Only logged: a client on its way out can drop the link before it answers,
    // and whether it left is for the child watch and the timer to say.
    glib::spawn_future_local(async move {
        let asked = gio::spawn_blocking(move || link.stop(GRACE)).await;
        if !matches!(asked, Ok(Ok(()))) {
            tracing::warn!(target: "launch", "the client did not answer the stop: {asked:?}");
        }
    });
}
