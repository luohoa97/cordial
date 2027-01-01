//! Noticing that a running client stopped drawing, and offering a restart.

use super::alert;
use super::browser_join::PendingJoin;
use super::start_game::{start_attempt, Attempt, LaunchLifecycle, Outcome};
use crate::install;
use crate::launch;
use cordial_shell::i18n::noop;
use cordial_shell::{freeze_recovery, profile};
use libadwaita::prelude::*;
use libadwaita::{glib, gtk};
use std::cell::Cell;
use std::rc::Rc;
use std::time::Duration;

/// What to do about a client the shell stopped for freezing: launch it again, or
/// give up and say so.
pub(super) fn after_freeze(
    window: &gtk::Window,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    profile_name: &str,
    build: install::Build,
    vr: Option<launch::VrLaunch>,
    next: Attempt,
) {
    // How many restarts came before the launch that froze.
    let restarts = next.restarts - 1;
    match freeze_recovery::after_freeze(restarts) {
        freeze_recovery::Next::Restart { attempt: n, of } => {
            tracing::warn!(
                target: "launch",
                "{} Launching attempt {n} of {of}.",
                freeze_recovery::status_line(n, of)
            );
            match start_attempt(window, join, lifecycle, profile_name, build, vr, next) {
                Outcome::Started => {}
                Outcome::Failed(message) => {
                    window.present();
                    alert(window, noop("Roblox could not start"), &message, &[]);
                }
                _ => {
                    window.present();
                    alert(
                        window,
                        noop("Roblox could not restart"),
                        noop(
                            "The profile was still in use when Cordial tried to start it again. \
                             Press Play to try once more.",
                        ),
                        &[],
                    );
                }
            }
        }
        freeze_recovery::Next::GiveUp => {
            window.present();
            alert(
                window,
                freeze_recovery::GIVE_UP_HEADING,
                freeze_recovery::GIVE_UP_BODY,
                &[("n", &(freeze_recovery::MAX_RESTARTS + 1))],
            );
        }
    }
}

/// Shared between the poll that notices a startup freeze and the child watch
/// that finds the client gone. Both run on the GTK main context, one at a time,
/// so `Cell`s are enough.
#[derive(Clone, Default)]
pub(super) struct FreezeState {
    pub(super) exited: Rc<Cell<bool>>,
    /// Set by the poll when it has told the client to stop, so the child watch
    /// restarts it instead of showing a crash page for a `SIGTERM`.
    pub(super) stopped: Rc<Cell<bool>>,
}

/// The watcher for a client about to start, unless the recovery is switched off
/// with `CORDIAL_NO_FREEZE_RESTART=1`.
pub(super) fn freeze_watch_for(profile_dir: &std::path::Path, vr: bool) -> Option<freeze_recovery::Supervisor> {
    if !freeze_recovery::enabled(std::env::var("CORDIAL_NO_FREEZE_RESTART").ok().as_deref()) {
        return None;
    }
    let build = if vr { profile::Build::Quest } else { profile::Build::Phone };
    Some(freeze_recovery::Supervisor::new(freeze_recovery::logs_dir(profile_dir, build)))
}

/// Read the new client's engine log until it is healthy, frozen or never going
/// to say (#92), and stop a frozen one. Not watched once the launcher's window
/// is gone: killing the client would only lose it.
pub(super) fn watch_for_freeze(
    window: &gtk::Window,
    lifecycle: &LaunchLifecycle,
    pid: u32,
    mut supervisor: freeze_recovery::Supervisor,
    state: FreezeState,
) {
    let (window, lifecycle) = (window.clone(), lifecycle.clone());
    glib::timeout_add_local(FREEZE_POLL, move || {
        if state.exited.get() || lifecycle.dismissed(&window) {
            return glib::ControlFlow::Break;
        }
        if supervisor.timed_out() {
            tracing::debug!(
                target: "launch",
                "no finalize in the client's log after {}s; not watching for a freeze (#92)",
                freeze_recovery::WATCH_FOR.as_secs()
            );
            return glib::ControlFlow::Break;
        }
        match supervisor.poll() {
            freeze_recovery::Verdict::Undecided => glib::ControlFlow::Continue,
            freeze_recovery::Verdict::Healthy => {
                tracing::debug!(
                    target: "launch",
                    "the client (pid {pid}) got past its first finalize; not a startup freeze (#92)"
                );
                glib::ControlFlow::Break
            }
            freeze_recovery::Verdict::Frozen => {
                tracing::warn!(
                    target: "launch",
                    "the client (pid {pid}) logged `Forcing finalize` with no render view \
                     released and no controller teardown for {}s: stuck starting (#92); stopping it",
                    freeze_recovery::FROZEN_AFTER.as_secs()
                );
                match freeze_recovery::terminate(pid) {
                    Ok(()) => {
                        state.stopped.set(true);
                        let exited = state.exited.clone();
                        glib::timeout_add_local_once(FREEZE_KILL_AFTER, move || {
                            if !exited.get() {
                                tracing::warn!(target: "launch", "the stuck client (pid {pid}) ignored SIGTERM; killing it");
                                let _ = freeze_recovery::kill(pid);
                            }
                        });
                    }
                    Err(e) => tracing::warn!(target: "launch", "could not stop the stuck client: {e}"),
                }
                glib::ControlFlow::Break
            }
        }
    });
}

/// How often a new client's log is read for the startup freeze (#92). Once a
/// second is far more often than a five-second verdict needs, and the reading
/// stops at the first decision, which a healthy start reaches in a few seconds.
const FREEZE_POLL: Duration = Duration::from_secs(1);

/// How long a stopped client has to exit on `SIGTERM` before it is killed.
const FREEZE_KILL_AFTER: Duration = Duration::from_secs(5);
