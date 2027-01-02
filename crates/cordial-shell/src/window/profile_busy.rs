//! A profile another client already holds: closing that client, by force if it
//! must be, and then launching.

use super::browser_join::PendingJoin;
use super::start_game::{activate_roblox, LaunchLifecycle};
use super::{alert, Mode};
use crate::shell_config::ShellConfig;
use cordial_shell::i18n::{fill, noop, tr, trn};
use cordial_shell::profile;
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::{glib, gtk};
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

/// The refusal for a held profile. Not phrased as an error, and not "close the
/// other window": the holder may have none. It names the process and offers to
/// stop it or choose another profile.
// These are what a launch needs to be retried, and no existing struct groups them.
#[allow(clippy::too_many_arguments)]
pub(super) fn profile_busy(
    parent: &gtk::Window,
    toasts: &adw::ToastOverlay,
    config: &Rc<RefCell<ShellConfig>>,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    mode: Mode,
    name: &str,
    holder: Option<profile::Holder>,
) {
    let ours = holder.as_ref().filter(|h| h.is_cordial()).cloned();
    let body = busy_body(holder.as_ref());
    if let Some(h) = &holder {
        // Not under `launch`: log reports have those lines, and no profile or program names.
        tracing::warn!(target: "profile", "profile {name:?} is held by process {} ({})", h.pid, h.name().unwrap_or("?"));
    }

    // `AlertDialog` draws inside the parent: a separate toplevel gave focus to
    // whatever was behind on dismissal.
    let dialog = adw::AlertDialog::builder()
        .heading(fill(&tr("Profile {profile} is already in use"), &[("profile", &name)]))
        .body(body)
        .build();
    // "Cancel", not "Close", beside "Close It and Launch".
    dialog.add_response("cancel", &tr("Cancel"));
    dialog.add_response("profile", &tr("Choose a Profile"));
    if ours.is_some() {
        dialog.add_response("stop", &tr("Close It and Launch"));
        dialog.set_response_appearance("stop", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("stop"));
    } else {
        dialog.set_response_appearance("profile", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("profile"));
    }

    let parent_window = parent.clone();
    let toasts = toasts.clone();
    let config = config.clone();
    let join = join.clone();
    let lifecycle = lifecycle.clone();
    let name = name.to_owned();
    dialog.connect_response(None, move |_, response| {
        match response {
            // The switcher is the header bar's profile button; activating the
            // window's action rather than building a second chooser here keeps one
            // construction site.
            "profile" => {
                let _ = parent_window.activate_action("win.profile", None);
            }
            "stop" => {
                if let Some(h) = ours.clone() {
                    close_then_launch(
                        parent_window.clone(),
                        toasts.clone(),
                        config.clone(),
                        join.clone(),
                        lifecycle.clone(),
                        mode,
                        &name,
                        h,
                    );
                }
            }
            _ => {}
        }
    });
    dialog.present(Some(parent));
}

/// What the refusal says, given who holds the profile; pure, so the wording is
/// tested.
pub(super) fn busy_body(holder: Option<&profile::Holder>) -> String {
    // Short on purpose: the buttons say what can be done.
    match holder {
        Some(h) if h.is_cordial() => match h.running_for {
            Some(up) => fill(
                &tr("Another Cordial client has it open (process {pid}, up {time})."),
                &[("pid", &h.pid), ("time", &up_text(up))],
            ),
            None => fill(&tr("Another Cordial client has it open (process {pid})."), &[("pid", &h.pid)]),
        },
        // Kept longer than the others, because this is the one case Cordial
        // will not act on and the user has to go and find the process itself.
        Some(h) => format!(
            "{}\n\n{}",
            fill(&tr("Process {pid} has it open, and it is not a Cordial client:"), &[("pid", &h.pid)]),
            h.command
        ),
        None => tr("Something else has it open, and Cordial cannot tell what."),
    }
}

/// [`profile::Holder::running_for_text`] in the user's language. That one is also logged.
fn up_text(up: Duration) -> String {
    let secs = up.as_secs();
    let (text, n) = match secs {
        0..=90 => (trn("{n} second", "{n} seconds", secs), secs),
        91..=5400 => {
            let n = (secs + 30) / 60;
            (trn("{n} minute", "{n} minutes", n), n)
        }
        _ => {
            let n = (secs + 1800) / 3600;
            (trn("{n} hour", "{n} hours", n), n)
        }
    };
    fill(&text, &[("n", &n)])
}

/// Stop the client holding a profile, then launch once it is gone. Waits on
/// [`profile::Holder::has_exited`], not a sleep, and escalates: see
/// [`escalation_for`] and [`profile::Holder::force_stop`].
// These are what a launch needs once the other client has gone, and no existing struct groups them.
#[allow(clippy::too_many_arguments)]
fn close_then_launch(
    window: gtk::Window,
    toasts: adw::ToastOverlay,
    config: Rc<RefCell<ShellConfig>>,
    join: PendingJoin,
    lifecycle: LaunchLifecycle,
    mode: Mode,
    name: &str,
    holder: profile::Holder,
) {
    // A link can put a second question over the first. One wait is enough, and a
    // second would leave the first one's message up for good.
    if lifecycle.closing.borrow().is_some() {
        return;
    }
    if let Err(message) = holder.ask_to_stop() {
        alert(&window, noop("Could not close the other client"), &message, &[]);
        return;
    }
    // The client logs who sent it; this says on whose behalf.
    tracing::info!(target: "launch", "sent SIGTERM to process {} and its family, to close it", holder.pid);
    // One toast for the whole wait, reworded as it goes on: a second one would
    // queue behind it and never be seen.
    let toast = adw::Toast::builder().title(tr("Closing the other Roblox client…")).timeout(0).build();
    toast.set_use_markup(false);
    lifecycle.closing.replace(Some((name.to_owned(), toast.clone())));
    toasts.add_toast(toast.clone());

    // Sampled before waiting, as `stuck_diagnosis` needs two samples to tell
    // slow from stopped.
    let started_cpu = holder.cpu_ticks();
    let waited = Cell::new(Duration::ZERO);
    let stage = Cell::new(Escalation::KeepWaiting);

    glib::timeout_add_local(STOP_POLL, move || {
        if holder.has_exited() {
            lifecycle.done_closing();
            activate_roblox(&window, &toasts, &config, &join, &lifecycle, mode);
            return glib::ControlFlow::Break;
        }
        waited.set(waited.get() + STOP_POLL);
        let now = escalation_for(waited.get());

        // Each tier's action fires once, on the tick the stage first advances
        // into it.
        if now != stage.get() {
            stage.set(now);
            match now {
                Escalation::KeepWaiting => {}
                Escalation::Warn => {
                    let diagnosis = stuck_diagnosis(started_cpu, holder.cpu_ticks(), holder.wchan().as_deref());
                    tracing::warn!(
                        target: "launch",
                        "process {} still stopping after {}s: {diagnosis}",
                        holder.pid,
                        waited.get().as_secs()
                    );
                    toast.set_title(&format!(
                        "{} {}",
                        fill(&tr("Still closing the other Roblox client (process {pid})."), &[("pid", &holder.pid)]),
                        describe_stuck(started_cpu, holder.cpu_ticks(), holder.wchan().as_deref(), tr)
                    ));
                }
                Escalation::Kill => {
                    tracing::warn!(
                        target: "launch",
                        "process {} has not stopped after {}s; forcing it closed",
                        holder.pid,
                        waited.get().as_secs()
                    );
                    if let Err(message) = holder.force_stop() {
                        lifecycle.done_closing();
                        alert(&window, noop("Could not close the other client"), &message, &[]);
                        return glib::ControlFlow::Break;
                    }
                    toast.set_title(&fill(
                        &tr("Process {pid} did not respond; closing it and continuing."),
                        &[("pid", &holder.pid)],
                    ));
                }
                Escalation::GiveUp => {
                    // Surviving `SIGKILL` means uninterruptible I/O in the
                    // kernel, so say that.
                    lifecycle.done_closing();
                    alert(
                        &window,
                        noop("The other client will not close"),
                        noop(
                            "Process {pid} did not stop even after being forced to close. This is \
                                 unusual — it is likely stuck waiting on the kernel rather than on \
                                 Roblox. Wait a moment and press Play again, or investigate the \
                                 process yourself (its pid is {pid}).",
                        ),
                        &[("pid", &holder.pid)],
                    );
                    return glib::ControlFlow::Break;
                }
            }
        }
        glib::ControlFlow::Continue
    });
}

/// What to do about a client asked to stop that has not, given how long ago.
/// Pure, so the thresholds are testable.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Escalation {
    /// Nothing worth doing or saying yet.
    KeepWaiting,
    /// Worth telling the user something, and worth naming what the wait looks
    /// like — see [`stuck_diagnosis`] — but not yet worth acting on: this is
    /// still within reach of an ordinary graceful shutdown.
    Warn,
    /// Long enough that it is no longer being treated as ordinary. `SIGKILL`,
    /// once, and keep waiting for the kernel to actually reap it.
    Kill,
    /// `SIGKILL` was sent and the process is still here. Nothing left to
    /// escalate to; say so.
    GiveUp,
}

/// When a client still running after `SIGTERM` is mentioned to the user. Real
/// shutdowns have outlasted this, so it is not the point to give up.
const STOP_WARN: Duration = Duration::from_secs(10);

/// When a client is treated as unresponsive and sent `SIGKILL`. A shutdown can
/// wait 5 s on a keyring write (`secrets::CALL_TIMEOUT`) and then flush
/// storage, well within this.
const STOP_KILL: Duration = Duration::from_secs(30);

/// When to give up on a client that survived `SIGKILL`, possible only in
/// uninterruptible I/O (`D`), which waiting does not shorten.
const STOP_GIVE_UP: Duration = Duration::from_secs(35);

pub(super) fn escalation_for(elapsed: Duration) -> Escalation {
    if elapsed >= STOP_GIVE_UP {
        Escalation::GiveUp
    } else if elapsed >= STOP_KILL {
        Escalation::Kill
    } else if elapsed >= STOP_WARN {
        Escalation::Warn
    } else {
        Escalation::KeepWaiting
    }
}

/// What to say about a client still running past [`STOP_WARN`], from two CPU
/// samples and the main thread's wait channel: CPU use separates "wait" from
/// "stuck".
pub(super) fn stuck_diagnosis(before: Option<u64>, after: Option<u64>, wchan: Option<&str>) -> String {
    describe_stuck(before, after, wchan, str::to_owned)
}

/// [`stuck_diagnosis`] with its texts put through `say`: as they are for the log, [`tr`] for the user.
fn describe_stuck(before: Option<u64>, after: Option<u64>, wchan: Option<&str>, say: fn(&str) -> String) -> String {
    let activity = match (before, after) {
        (Some(b), Some(a)) if a > b => noop(
            "It has used CPU time since being asked to close, so it is doing something rather \
                 than stuck.",
        ),
        (Some(_), Some(_)) => noop("It has used no CPU time since being asked to close."),
        _ => noop("Its CPU use could not be read."),
    };
    match wchan {
        Some(w) => {
            let waiting = fill(&say(noop("The kernel reports it waiting in {place}.")), &[("place", &w)]);
            format!("{} {waiting}", say(activity))
        }
        None => say(activity),
    }
}

/// How often to look for the old client having gone.
const STOP_POLL: Duration = Duration::from_millis(250);
