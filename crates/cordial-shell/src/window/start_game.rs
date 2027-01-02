//! A game from Play to its exit: starting the client, the card shown meanwhile,
//! what an exit means and Cordial (rosemary)'s own start.

use super::browser_join::PendingJoin;
use super::freeze::{after_freeze, freeze_watch_for, watch_for_freeze, FreezeState};
use super::profile_busy::profile_busy;
use super::{alert, Mode};
use crate::install::{self, NotFound};
use crate::shell_config::ShellConfig;
use crate::{crash, instructions, launch, multi_instance_warning, root_warning, settings};
use cordial_shell::i18n::{fill, noop, tr};
use cordial_shell::profile::Claim;
use cordial_shell::secrets::Store;
use cordial_shell::{freeze_recovery, profile};
use libadwaita as adw;
use libadwaita::prelude::*;
use libadwaita::{glib, gtk};
use std::cell::{Cell, RefCell};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::Duration;

/// A client to start again once it exits: its pid, and the game it was in.
type Restarting = Option<(u32, Option<u64>)>;

#[derive(Clone, Default)]
pub(super) struct LaunchLifecycle {
    pub(super) active_clients: Rc<Cell<usize>>,
    /// The user closed the window while a game ran, which hides it.
    pub(super) closed: Rc<Cell<bool>>,
    /// The profile whose client "Close It and Launch" is stopping, and the toast
    /// that says so for as long as it takes.
    pub(super) closing: Rc<RefCell<Option<(String, adw::Toast)>>>,
    /// The shell's own waiting link. A launch is not always handed this one:
    /// Home starts with an empty `PendingJoin`, so an exiting client that asked
    /// its own took the launcher away from a link still being looked up.
    pub(super) links: Option<PendingJoin>,
    /// The live settings and their file, for the crash page's switch.
    pub(super) settings: Option<(Rc<RefCell<ShellConfig>>, Rc<PathBuf>)>,
    /// The client "Restart" is stopping, and the game to go back to.
    pub(super) restarting: Rc<Cell<Restarting>>,
}

impl LaunchLifecycle {
    fn client_started(&self) {
        // A link can start a game from the hidden window. It is in use again.
        self.closed.set(false);
        self.active_clients.set(self.active_clients.get() + 1);
    }

    fn client_finished(&self) -> usize {
        let remaining = self.active_clients.get() - 1;
        self.active_clients.set(remaining);
        remaining
    }

    /// Whether the window is closed as far as the user is concerned. A browser
    /// start is hidden too and is not this.
    pub(super) fn dismissed(&self, window: &gtk::Window) -> bool {
        window.application().is_none() || (self.closed.get() && !window.is_visible())
    }

    /// Whether this launcher is stopping `profile`'s client itself, so that a
    /// `SIGKILL` of its own is not shown as Roblox crashing.
    fn is_closing(&self, profile: &str) -> bool {
        self.closing.borrow().as_ref().is_some_and(|(name, _)| name == profile)
    }

    fn closing_toast(&self) -> Option<adw::Toast> {
        self.closing.borrow().as_ref().map(|(_, toast)| toast.clone())
    }

    fn link_waiting(&self) -> bool {
        self.links.as_ref().is_some_and(|links| links.peek().is_some())
    }

    pub(super) fn done_closing(&self) {
        let closing = self.closing.take();
        if let Some((_, toast)) = closing {
            toast.dismiss();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExitPresentation {
    Keep,
    Close,
    Crash,
}

pub(super) const fn exit_presentation(
    crashed: bool,
    remaining_clients: usize,
    picker_visible: bool,
    lookup_pending: bool,
) -> ExitPresentation {
    if crashed {
        ExitPresentation::Crash
    } else if remaining_clients == 0 && !picker_visible && !lookup_pending {
        ExitPresentation::Close
    } else {
        ExitPresentation::Keep
    }
}

/// How long the "starting" dialog stays up. Only its timer: the process itself
/// is watched by `SIGCHLD`, not a clock, so a later crash is still seen (see
/// [`start_attempt`] for the ordering).
const EARLY_EXIT_CHECK: std::time::Duration = std::time::Duration::from_secs(3);

/// How long Rosemary's "Starting Roblox" window stays up. Measured nowhere yet:
/// a first launch took on the order of half a minute to a window.
const ROSEMARY_STARTING_LINGER: std::time::Duration = std::time::Duration::from_secs(25);

/// How long the "Roblox got stuck starting" line stays up on a restart.
const RECOVERY_NOTICE: std::time::Duration = std::time::Duration::from_secs(6);

/// The dialog shown while the client starts. The progress bar is indeterminate
/// because the shell holds a pid, not a progress channel. The icon is Cordial's
/// own: Roblox's are their assets (AGENTS.md).
#[cfg(test)]
pub(super) fn starting_dialog(parent: &gtk::Window, profile: &str, joining: bool) -> Option<gtk::Window> {
    starting_dialog_with(parent, profile, joining, None)
}

/// [`starting_dialog`] with a line of its own in place of the usual title, which
/// is what a restart after a startup freeze (#92) uses to say what happened.
fn starting_dialog_with(
    parent: &gtk::Window,
    profile: &str,
    joining: bool,
    notice: Option<&str>,
) -> Option<gtk::Window> {
    // Browser auto-launch has no launcher surface or progress animation.
    if !parent.is_visible() {
        return None;
    }
    let content = gtk::Box::new(gtk::Orientation::Vertical, 18);
    content.set_margin_top(28);
    content.set_margin_bottom(24);
    content.set_margin_start(36);
    content.set_margin_end(36);

    let icon = gtk::Image::from_icon_name("io.github.luohoa97.Cordial");
    icon.set_pixel_size(72);
    content.append(&icon);

    let title = gtk::Label::new(Some(&match (notice, joining) {
        (Some(notice), _) => notice.to_owned(),
        (None, true) => fill(&tr("Starting Roblox on {profile}, joining the link"), &[("profile", &profile)]),
        (None, false) => fill(&tr("Starting Roblox on {profile}"), &[("profile", &profile)]),
    }));
    title.add_css_class("title-4");
    title.set_wrap(true);
    title.set_justify(gtk::Justification::Center);
    title.set_max_width_chars(32);
    content.append(&title);

    let bar = gtk::ProgressBar::new();
    bar.set_width_request(260);
    content.append(&bar);

    // 12 pulses a second is the shell's own animation and costs nothing; it is
    // not tied to anything the client is doing and must not be read as though
    // it were.
    let pulse = glib::timeout_add_local(Duration::from_millis(80), {
        let bar = bar.clone();
        move || {
            bar.pulse();
            glib::ControlFlow::Continue
        }
    });

    let dialog = gtk::Window::builder()
        .transient_for(parent)
        .modal(true)
        .resizable(false)
        .deletable(false)
        .titlebar(&{
            let h = adw::HeaderBar::new();
            h.set_show_end_title_buttons(false);
            h.add_css_class("flat");
            h
        })
        .child(&content)
        .build();
    cordial_shell::host_window::disable_gtk_inspector(&dialog);

    // Stop the pulse however the dialog goes, or the timeout warns on a dropped
    // widget every frame.
    let pulse = std::cell::RefCell::new(Some(pulse));
    dialog.connect_close_request(move |_| {
        if let Some(id) = pulse.borrow_mut().take() {
            id.remove();
        }
        glib::Propagation::Proceed
    });

    dialog.present();
    Some(dialog)
}

/// The "Starting Roblox" window, which a timer, a log line or the client's exit
/// may each try to close. `closed` makes all but the first a no-op.
#[derive(Clone)]
struct StartingDialog {
    window: Option<gtk::Window>,
    closed: Rc<Cell<bool>>,
}

impl StartingDialog {
    fn new(window: Option<gtk::Window>) -> Self {
        let closed = Rc::new(Cell::new(window.is_none()));
        StartingDialog { window, closed }
    }

    fn close(&self) {
        if !self.closed.replace(true)
            && let Some(window) = &self.window
        {
            window.close();
        }
    }

    fn close_after(&self, linger: Duration) {
        if self.window.is_some() {
            let dialog = self.clone();
            glib::timeout_add_local_once(linger, move || dialog.close());
        }
    }
}

/// What pressing Play does. Also what the instructions window's "check again"
/// calls, so the retry cannot behave differently from the row.
pub(super) fn activate_roblox(
    window: &gtk::Window,
    toasts: &adw::ToastOverlay,
    config: &Rc<RefCell<ShellConfig>>,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    mode: Mode,
) {
    // Every start comes through here. While the old client is still closing its
    // lock would refuse the new one, so say it is closing; a queued link stays
    // queued for the launch that follows.
    if let Some(toast) = lifecycle.closing_toast() {
        window.present();
        toasts.add_toast(toast);
        return;
    }
    // Root gets one warning (`root_warning`), not a refusal: FreeBSD's
    // linuxulator has no other user.
    if root_warning::running_as_root() {
        window.present();
        let window = window.clone();
        let toasts = toasts.clone();
        let config = config.clone();
        let join = join.clone();
        let lifecycle = lifecycle.clone();
        root_warning::confirm(&window.clone(), move || {
            launch_now_tracked(&window, &toasts, &config, &join, &lifecycle, mode);
        });
        return;
    }

    // Multi-instancing warns once (`multi_instance_warning`), only for a launch
    // that puts up two different profiles; the same profile is refused by
    // `profile::acquire`.
    let target_profile = config.borrow().profile.clone();
    // Not asked of a game that was started on purpose from the command line:
    // somebody who typed `--profile P2 --play` while P1 runs has just answered
    // it, and the dialog would be a modal on a window nobody can see.
    if !crate::cli::playing()
        && !config.borrow().multi_instance_warning_seen
        && profile::other_profile_is_running(&target_profile)
    {
        window.present();
        let window = window.clone();
        let toasts = toasts.clone();
        let config = config.clone();
        let config_for_dialog = config.clone();
        let join = join.clone();
        let lifecycle = lifecycle.clone();
        multi_instance_warning::confirm(&window.clone(), &config_for_dialog, move || {
            launch_now_tracked(&window, &toasts, &config, &join, &lifecycle, mode);
        });
        return;
    }

    launch_now_tracked(window, toasts, config, join, lifecycle, mode);
}

/// How a game started from the command line says it could not start: stderr and
/// an exit status, since a program (ADR-058) cannot read a dialog.
fn give_up(window: &gtk::Window, message: &str, status: u8) {
    eprintln!("cordial: {message}");
    crate::cli::set_status(status);
    if let Some(app) = window.application() {
        app.quit();
    }
}

/// The launch itself, once anything that had to be asked has been.
fn launch_now_tracked(
    window: &gtk::Window,
    toasts: &adw::ToastOverlay,
    config: &Rc<RefCell<ShellConfig>>,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    mode: Mode,
) {
    let profile = config.borrow().profile.clone();
    match try_launch_tracked(window, config, join, lifecycle, mode, profile) {
        Outcome::Started => {}
        Outcome::Failed(message) => {
            if crate::cli::playing() {
                return give_up(window, &message, 1);
            }
            window.present();
            alert(window, noop("Roblox could not start"), &message, &[]);
        }
        Outcome::ProfileBusy(name, holder) => {
            if crate::cli::playing() {
                // 3, as `cordial-run` exits for the same refusal.
                let refusal = profile::Error::Busy(name, holder);
                return give_up(window, &refusal.to_string(), 3);
            }
            window.present();
            profile_busy(window, toasts, config, join, lifecycle, mode, &name, holder)
        }
        Outcome::ProfileChanged => {
            window.present();
            join.banner()
                .set_title(&tr("Roblox link waiting — the matched profile changed; choose a profile and press Play"));
        }
        Outcome::NoBuild => {
            if crate::cli::playing() {
                return give_up(
                    window,
                    "there is no Roblox build to run; download one with cordial --update-roblox, \
                     or set CORDIAL_APK",
                    4,
                );
            }
            window.present();
            // For the setup window, which says in the log if its download fails.
            crate::log_report::ran(&config.borrow().profile);
            let rosemary =
                crate::launch::effective_runtime(config.borrow().game_runtime.as_deref()) == Some("rosemary");
            let window = window.clone();
            let config = config.clone();
            let join = join.clone();
            let lifecycle = lifecycle.clone();
            let present = if rosemary { instructions::present_rosemary } else { instructions::present };
            present(&window.clone(), move || {
                // Returning whether it worked is what lets the instructions
                // window stay up while the user is still following them.
                let profile = config.borrow().profile.clone();
                matches!(try_launch_tracked(&window, &config, &join, &lifecycle, mode, profile), Outcome::Started)
            });
        }
    }
}

#[cfg(test)]
pub(super) fn launch_now(
    window: &gtk::Window,
    toasts: &adw::ToastOverlay,
    config: &Rc<RefCell<ShellConfig>>,
    join: &PendingJoin,
) {
    launch_now_tracked(window, toasts, config, join, &LaunchLifecycle::default(), Mode::Phone);
}

pub(super) enum Outcome {
    Started,
    NoBuild,
    /// The profile is held by another instance. Not a fault, and the answer is
    /// another profile or stopping the holder, which often has no window, so it
    /// is carried to be named.
    ProfileBusy(String, Option<profile::Holder>),
    /// Account routing matched one session, but that profile changed before its
    /// lock could bind the decision to a launch. The ticketless join remains
    /// queued for an explicit choice instead.
    ProfileChanged,
    Failed(String),
}

impl Outcome {
    /// [`Outcome::Failed`], and in the log which `step` of starting `profile` it was. The
    /// message can name files, so the log has only what it comes to (ADR-101).
    fn failed(step: &'static str, profile: &str, message: String) -> Outcome {
        crate::log_report::ran(profile);
        crate::log_report::could_not_start(step, &message);
        Outcome::Failed(message)
    }
}

fn try_launch_tracked(
    window: &gtk::Window,
    config: &Rc<RefCell<ShellConfig>>,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    mode: Mode,
    profile_name: String,
) -> Outcome {
    // Choosing Cordial (android VR) on the Version page makes the ordinary
    // Play control start the Quest build, the same launch "Play in VR" makes.
    let mode = if mode == Mode::Phone
        && config.borrow().game_runtime.as_deref() == Some(crate::runtime_versions::ANDROID_VR_ID)
    {
        Mode::Vr
    } else {
        mode
    };

    // "Play in VR" takes the imported Quest build and nothing about the phone
    // build. Re-checked, since the button's state was gathered when drawn.
    if mode == Mode::Vr {
        // A build without the `vr` feature has no Settings page to reach this
        // from, but `win.launch-vr` is still a named action, so say why rather
        // than start a client that would refuse `--guest-arm64`.
        if !cordial_shell::vr::HOST_SUPPORTED {
            return Outcome::Failed("This build of Cordial has no VR support.".into());
        }
        let readiness = cordial_shell::vr::Readiness::gather(config.borrow().vr_openxr_runtime.as_deref());
        if !readiness.ready() {
            return Outcome::Failed(readiness.missing().join("\n\n"));
        }
        let entry = readiness.quest_build.clone().expect("ready means a Quest build is present");
        let Some(apk) = entry.base_apk() else {
            let message = format!("The Quest build in {} has no APK beside it.", entry.dir.display());
            return Outcome::failed("Quest build without its APK", &profile_name, message);
        };
        let build = install::Build { apk, lib_dir: entry.dir.clone() };
        let vr = Some(launch::VrLaunch { openxr_runtime: readiness.manifest_for_launch() });
        return start(window, join, lifecycle, &profile_name, build, vr);
    }

    // Cordial (rosemary) (ADR-066). Never a download from the button: with
    // nothing kept the answer points at the Version page.
    if crate::launch::effective_runtime(config.borrow().game_runtime.as_deref()) == Some("rosemary") {
        // No Rosemary is the same answer as no build (ADR-068), unless
        // CORDIAL_ROSEMARY names a missing file: nothing would fetch, so the
        // runtime's message is better than a download loop.
        if cordial_update::rosemary::present_now().is_none() && cordial_update::rosemary::fetchable() {
            return Outcome::NoBuild;
        }
        let root = cordial_update::store::macos_root();
        let pinned = config.borrow().rosemary_build.clone();
        let Some(app) = cordial_update::mac::install::playable(&root, pinned.as_deref())
            .and_then(|upload| cordial_update::mac::install::installed_app(&root, &upload))
        else {
            return Outcome::NoBuild;
        };
        return start_rosemary(window, join, lifecycle, &profile_name, &app);
    }

    // The profile's pin or Latest; a pin that cannot be honoured refuses rather
    // than handing back another build.
    let build = match profile::dir(&profile_name).map_err(NotFound::Unusable).and_then(|d| install::resolve(&d)) {
        Ok(build) => build,
        Err(NotFound::NoBuild) => return Outcome::NoBuild,
        Err(NotFound::Unusable(message)) => return Outcome::failed("build refused", &profile_name, message),
    };
    start(window, join, lifecycle, &profile_name, build, None)
}

/// From the profile's claim to a running client, for either build.
fn start(
    window: &gtk::Window,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    profile_name: &str,
    build: install::Build,
    vr: Option<launch::VrLaunch>,
) -> Outcome {
    start_attempt(window, join, lifecycle, profile_name, build, vr, Attempt::first())
}

/// Where a press of Play is in the freeze recovery (#92) and what a restart
/// carries over, the link and account routing having been consumed by the first
/// spawn.
#[derive(Clone)]
pub(super) struct Attempt {
    pub(super) restarts: u32,
    pub(super) carried: Option<(Option<String>, Option<Store>)>,
}

impl Attempt {
    fn first() -> Self {
        Attempt { restarts: 0, carried: None }
    }
}

fn record_last_build(profile_name: &str, lib_dir: &std::path::Path) {
    // What this profile's client is running, for the Version page's warning
    // about moving it to an older build. Only a store entry is recorded: the
    // `CORDIAL_APK` override and the Quest build are not versions of the store.
    if let Some(entry) = cordial_update::store::entry_at(lib_dir)
        && let Some(version) = entry.file_name().and_then(|n| n.to_str())
        && let Ok(dir) = profile::dir(profile_name)
        && let Err(e) = profile::record_last_roblox_version(&dir, version)
    {
        tracing::warn!(target: "launch", "could not record the build {profile_name:?} last ran: {e}");
    }
}

/// Claim the profile and settle what this launch carries: the account store a
/// routed link matched and the link itself. `Err` is why nothing is started.
fn claim_for(
    join: &PendingJoin,
    profile_name: &str,
    attempt: &Attempt,
) -> Result<(Claim, Option<Store>, Option<String>), Outcome> {
    // ADR-012's claim, before the process exists so a refusal costs nothing.
    // One lock covers both builds: the Quest storage is inside the profile
    // (ADR-053).
    let claim = match profile::acquire(profile_name) {
        Ok(claim) => claim,
        Err(profile::Error::Busy(name, holder)) => return Err(Outcome::ProfileBusy(name, holder)),
        Err(e) => return Err(Outcome::failed("profile not usable", profile_name, e.to_string())),
    };

    // Account routing authenticated exact identity and cookie bytes before the
    // old client released the lock. Re-check them under it; returning drops the
    // claim before manual recovery.
    let secret_store = match &attempt.carried {
        Some((_, store)) => *store,
        None => match join.matched_store_if_current(profile_name, claim.profile_dir()) {
            Ok(store) => store,
            Err(()) => {
                join.clear_profile_match();
                return Err(Outcome::ProfileChanged);
            }
        },
    };

    // Read rather than taken: everything above this can still refuse, and a
    // busy profile that also cost the user their link would be two failures for
    // one press. It is cleared below, once there is a process holding it.
    let url = match &attempt.carried {
        Some((url, _)) => url.clone(),
        None => join.peek(),
    };

    Ok((claim, secret_store, url))
}

pub(super) fn start_attempt(
    window: &gtk::Window,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    profile_name: &str,
    build: install::Build,
    vr: Option<launch::VrLaunch>,
    attempt: Attempt,
) -> Outcome {
    let (claim, secret_store, url) = match claim_for(join, profile_name, &attempt) {
        Ok(claimed) => claimed,
        Err(refused) => return refused,
    };

    let relaunch = (url.clone(), secret_store, vr.clone());
    let mode = if vr.is_some() { Mode::Vr } else { Mode::Phone };
    // A restart after a freeze carries its link with it, so whatever is waiting
    // by now was clicked since and is not this launch's to clear.
    let first = attempt.carried.is_none();
    let freeze_watch = freeze_watch_for(claim.profile_dir(), vr.is_some());
    let instance = match launch::spawn(
        &build,
        claim,
        launch::LaunchRequest { run_seconds: run_seconds_override(), join_url: url.as_deref(), secret_store, vr },
    ) {
        Ok(instance) => instance,
        Err(message) => return Outcome::failed("game not launched", profile_name, message),
    };
    crate::log_report::ran(profile_name);
    let started_at = std::time::Instant::now();
    let pinned = profile::dir(profile_name).ok().and_then(|d| profile::pinned_version(&d)).is_some();
    if first {
        join.clear();
    }
    record_last_build(profile_name, &build.lib_dir);
    lifecycle.client_started();
    // From here Settings changes reach this client as well as the next launch:
    // see `live_settings`. Registered with the values its environment carried, so a
    // change made while it loads is sent once its socket exists.
    if let Some(session) = instance.session.clone() {
        crate::live_settings::register(instance.pid(), session, instance.launched_with.clone());
        if let Ok(dir) = profile::dir(profile_name) {
            crate::live_settings::watch_profile(instance.pid(), dir);
        }
    }

    let notice = (attempt.restarts > 0).then(|| {
        let (n, of) = (attempt.restarts + 1, freeze_recovery::MAX_RESTARTS + 1);
        fill(&tr(freeze_recovery::STATUS), &[("attempt", &n), ("of", &of)])
    });
    let starting = starting_dialog_with(window, profile_name, url.is_some(), notice.as_deref());

    // `SIGCHLD` through `child_watch_add_local`, not a timer, and GLib must be
    // the only reaper (`launch::Instance::pid`). The one-shot below only closes
    // the dialog; the child watch closes it and then decides about the crash
    // page in one callback.

    // A restart's status line is the only thing the user is told, so it
    // stays up long enough to be read rather than for the early-exit check.
    let linger = if notice.is_some() { RECOVERY_NOTICE } else { EARLY_EXIT_CHECK };
    let starting = StartingDialog::new(starting);
    starting.close_after(linger);

    // Hold the application while a client runs: this process reads the child's
    // pipes, so closing the launcher would lose the session file and crash page
    // (ADR-031). The child watch drops the guard.
    let hold = window.application().map(|app| app.hold());

    let freeze = FreezeState::default();
    if let Some(supervisor) = freeze_watch {
        watch_for_freeze(window, lifecycle, instance.pid(), supervisor, freeze.clone());
    }
    let build_again = build.clone();
    let profile_again = profile_name.to_owned();

    let window = window.clone();
    let join = join.clone();
    let lifecycle = lifecycle.clone();
    let pid = glib::Pid(instance.pid() as i32);
    glib::child_watch_add_local(pid, move |_, wait_status| {
        crate::live_settings::unregister(pid.0 as u32);
        freeze.exited.set(true);
        // Named rather than left to the closure's drop, because *when* it is
        // released is the whole point: the application must not quit before
        // the crash page below has been put on screen.
        let _released_once_this_client_is_gone = &hold;
        starting.close();
        let remaining_clients = lifecycle.client_finished();
        // A closed launcher must not pop a crash page over the desktop. Hidden
        // is not the test: a browser-started launcher is hidden but not closed
        // (`LaunchLifecycle::dismissed`).
        if left_dismissed(&window, &lifecycle, remaining_clients) {
            return;
        }
        let _ = WidgetExt::activate_action(&window, "win.game-closed", None);
        if let Some((_, place)) = lifecycle.restarting.get().filter(|(p, _)| *p == pid.0 as u32) {
            lifecycle.restarting.set(None);
            restart(&window, &lifecycle, &profile_again, mode, place);
            return;
        }
        // Before the freeze recovery too, which would restart the client that the
        // user just asked to have closed.
        if lifecycle.is_closing(&profile_again) {
            let status = std::process::ExitStatus::from_raw(wait_status);
            tracing::info!(target: "launch", "the client {status}, closed for the next launch; no crash page");
            return;
        }
        // Stopped by us for freezing at startup (#92): neither crash nor clean
        // exit. It is reaped, so its lock is free for the relaunch.
        if freeze.stopped.get() {
            let (url, store, vr) = relaunch.clone();
            let next = Attempt { restarts: attempt.restarts + 1, carried: Some((url, store)) };
            after_freeze(&window, &join, &lifecycle, &profile_again, build_again.clone(), vr, next);
            return;
        }
        // GLib hands back the raw `waitpid` status, which is what `ExitStatusExt::from_raw`
        // takes, so signal deaths keep their signal for `crash::is_crash`.
        let status = std::process::ExitStatus::from_raw(wait_status);
        let keep_open = !crate::cli::playing() && super::tell_unsaved(&window, &profile_again);
        let exit = Exit { client: "client", clean_note: "; no crash page", pinned, started_at, keep_open };
        // The same launch again, with the link it carried.
        let try_again = {
            let (window, join, lifecycle) = (window.clone(), join.clone(), lifecycle.clone());
            let (profile, build, (url, store, vr)) = (profile_again.clone(), build_again.clone(), relaunch.clone());
            move || {
                let carried = Attempt { restarts: 0, carried: Some((url, store)) };
                match start_attempt(&window, &join, &lifecycle, &profile, build, vr, carried) {
                    Outcome::Started => {}
                    Outcome::Failed(message) => alert(&window, noop("Roblox could not start"), &message, &[]),
                    _ => alert(
                        &window,
                        noop("Roblox could not start"),
                        noop("The profile is in use. Press Play to try once more."),
                        &[],
                    ),
                }
            }
        };
        report_exit(&window, &lifecycle, remaining_clients, status, &instance, exit, try_again);
    });

    Outcome::Started
}

/// Whether the user has closed the launcher, in which case there is nothing to
/// show for this client's exit. Destroys the window if it was the last one.
fn left_dismissed(window: &gtk::Window, lifecycle: &LaunchLifecycle, remaining_clients: usize) -> bool {
    if !lifecycle.dismissed(window) {
        return false;
    }
    // Nothing left to stay for, unless a link is still being looked up.
    if remaining_clients == 0 && !lifecycle.link_waiting() {
        window.destroy();
    }
    true
}

/// How one runtime's client is named when it exits, and what the crash page
/// needs to know about how it was started.
struct Exit {
    client: &'static str,
    /// Ends the log line for a clean exit.
    clean_note: &'static str,
    pinned: bool,
    started_at: std::time::Instant,
    /// Something was just said in the window, so it must not close.
    keep_open: bool,
}

/// Decide what an exited client's status means and put that on screen.
fn report_exit(
    window: &gtk::Window,
    lifecycle: &LaunchLifecycle,
    remaining_clients: usize,
    status: std::process::ExitStatus,
    instance: &launch::Instance,
    exit: Exit,
    try_again: impl FnOnce() + 'static,
) {
    let Exit { client, clean_note, pinned, started_at, keep_open } = exit;
    // The reaped status can arrive before the reader thread records Xlib's last
    // line, which `is_crash` needs; a short grace, at worst leading to a crash
    // page.
    std::thread::sleep(Duration::from_millis(50));
    let output = instance.recent_output();
    // Without the client's output, which belongs on the page only; `launch.rs`
    // keeps it in memory.
    let presentation = exit_presentation(
        crash::is_crash(&status, &output),
        remaining_clients,
        window.is_visible(),
        lifecycle.link_waiting(),
    );
    match presentation {
        ExitPresentation::Crash if crate::cli::playing() => quit_after_crash(window, &status, &output),
        ExitPresentation::Crash if crash::is_profile_refusal(&status, &output) => {
            tracing::warn!(target: "launch", "the {client} did not start: its profile was in use");
            window.present();
            alert(
                window,
                noop("Roblox could not start"),
                noop("The profile is in use. Press Play to try once more."),
                &[],
            );
        }
        ExitPresentation::Crash => {
            tracing::warn!(target: "launch", "the {client} {status}; showing the crash page");
            window.present();
            let send_logs = lifecycle.settings.as_ref().filter(|_| crate::usage::counted_here());
            let send_logs = send_logs.map(|(config, path)| {
                let row = settings::send_logs_row(config, path);
                let describe = |row: &adw::SwitchRow| {
                    row.set_subtitle(&tr(if row.is_active() {
                        noop("This crash will be reported the next time Cordial starts.")
                    } else {
                        noop("Turn on to report this crash the next time Cordial starts. Later sessions are reported too.")
                    }));
                };
                describe(&row);
                row.connect_active_notify(describe);
                row
            });
            crash::present(
                window,
                &status,
                &instance.command_line,
                &output,
                crash::pinned_hint(pinned, started_at.elapsed()),
                send_logs.as_ref(),
                try_again,
            );
        }
        // Quitting would take the dialog just put up with it.
        ExitPresentation::Close if keep_open => {
            tracing::info!(target: "launch", "the {client} exited cleanly ({status}){clean_note}");
        }
        ExitPresentation::Close => {
            tracing::info!(target: "launch", "the {client} exited cleanly ({status}){clean_note}");
            // A browser launch never mapped its picker, but it still counts as
            // an application window. Close only after the final clean client;
            // `close()` does not remove a never-mapped window, hence `quit`
            // too. `hold` lasts until both return (ADR-031).
            window.close();
            if let Some(app) = window.application() {
                app.quit();
            }
        }
        ExitPresentation::Keep => {
            tracing::info!(target: "launch", "the {client} exited cleanly ({status}){clean_note}");
        }
    }
}

/// What a crash does under `--play`, where nobody is looking at a window that
/// was never shown. What the crash page would have quoted goes to stderr
/// instead, and the exit status says it was not a clean exit.
fn quit_after_crash(window: &gtk::Window, status: &std::process::ExitStatus, output: &str) {
    tracing::warn!(target: "launch", "the client {status}; quitting");
    eprintln!("cordial: the game {status}\n{output}");
    crate::cli::set_status(status.code().map_or(1, |c| c.clamp(1, 255) as u8));
    window.close();
    if let Some(app) = window.application() {
        app.quit();
    }
}

/// From the profile's claim to a running macOS client (ADR-066):
/// [`start_attempt`] without the Android parts (no freeze watch, build record
/// or restart), with the same hold and child watch.
fn start_rosemary(
    window: &gtk::Window,
    join: &PendingJoin,
    lifecycle: &LaunchLifecycle,
    profile_name: &str,
    app: &std::path::Path,
) -> Outcome {
    let claim = match profile::acquire(profile_name) {
        Ok(claim) => claim,
        Err(profile::Error::Busy(name, holder)) => return Outcome::ProfileBusy(name, holder),
        Err(e) => return Outcome::failed("profile not usable", profile_name, e.to_string()),
    };
    // Read, not taken, so a refusal does not cost the link. The routed account
    // is not carried: `spawn_rosemary` hands over the profile's own sign-in
    // when its prefix is first made.
    let url = join.peek();
    let instance = match launch::spawn_rosemary(app, claim, url.as_deref()) {
        Ok(instance) => instance,
        Err(message) => return Outcome::failed("game not launched", profile_name, message),
    };
    crate::log_report::ran(profile_name);
    let started_at = std::time::Instant::now();
    let joining = join.peek().is_some();
    join.clear();
    lifecycle.client_started();
    // The same registration Android's client gets, so Settings reach it and
    // the launcher can ask it to stop over cordial.runtime/1.
    if let Some(session) = instance.session.clone() {
        crate::live_settings::register_runtime(
            instance.pid(),
            session,
            instance.launched_with.clone(),
            launch::ROSEMARY_RUNTIME_ID,
        );
        if let Ok(dir) = profile::dir(profile_name) {
            crate::live_settings::watch_profile(instance.pid(), dir);
        }
    }
    // The same "Starting Roblox" window Android shows. Rosemary has no event
    // that says the game is up yet, so it lingers for a fixed time, longer than
    // Android's because the macOS client takes far longer to load.
    let starting = starting_dialog_with(window, profile_name, joining, None);
    let starting = StartingDialog::new(starting);
    starting.close_after(ROSEMARY_STARTING_LINGER);
    // Closed once the client logs its render view (INFERRED stable across
    // Roblox builds); the timer is the fallback.
    if starting.window.is_some() {
        let starting = starting.clone();
        let tail = instance.tail_handle();
        glib::timeout_add_local(Duration::from_millis(200), move || {
            if starting.closed.get() {
                return glib::ControlFlow::Break;
            }
            let up = tail.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|l| l.contains("RenderView created"));
            if up {
                starting.close();
                return glib::ControlFlow::Break;
            }
            glib::ControlFlow::Continue
        });
    }
    let hold = window.application().map(|app| app.hold());
    let window = window.clone();
    let lifecycle = lifecycle.clone();
    let profile_name = profile_name.to_owned();
    let pid = glib::Pid(instance.pid() as i32);
    glib::child_watch_add_local(pid, move |_, wait_status| {
        crate::live_settings::unregister(pid.0 as u32);
        let _released_once_this_client_is_gone = &hold;
        starting.close();
        let remaining_clients = lifecycle.client_finished();
        if left_dismissed(&window, &lifecycle, remaining_clients) {
            return;
        }
        let _ = WidgetExt::activate_action(&window, "win.game-closed", None);
        if let Some((_, place)) = lifecycle.restarting.get().filter(|(p, _)| *p == pid.0 as u32) {
            lifecycle.restarting.set(None);
            restart(&window, &lifecycle, &profile_name, Mode::Phone, place);
            return;
        }
        let status = std::process::ExitStatus::from_raw(wait_status);
        if lifecycle.is_closing(&profile_name) {
            tracing::info!(target: "launch", "the macOS client {status}, closed for the next launch; no crash page");
            return;
        }
        let exit = Exit { client: "macOS client", clean_note: "", pinned: false, started_at, keep_open: false };
        // Rosemary fetches no settings, so its page offers no retry.
        report_exit(&window, &lifecycle, remaining_clients, status, &instance, exit, || {});
    });
    Outcome::Started
}

/// Start `profile` again after "Restart" stopped its client, through the same
/// path as Play, joining `place` if it was in a game.
fn restart(window: &gtk::Window, lifecycle: &LaunchLifecycle, profile: &str, mode: Mode, place: Option<u64>) {
    let Some((config, _)) = lifecycle.settings.clone() else { return };
    let join = PendingJoin::new();
    if let Some(Ok(pasted)) = place.map(|p| crate::deep_link::from_pasted(&p.to_string())) {
        join.queue(pasted.url);
    }
    let message = match try_launch_tracked(window, &config, &join, lifecycle, mode, profile.to_owned()) {
        Outcome::Started => return,
        Outcome::Failed(message) => message,
        Outcome::ProfileBusy(..) => noop("The profile is in use. Press Play to try once more.").to_owned(),
        Outcome::ProfileChanged | Outcome::NoBuild => {
            noop("Roblox did not start again. Press Play to start it.").to_owned()
        }
    };
    window.present();
    alert(window, noop("Roblox could not restart"), &message, &[]);
}

/// Shorten a session, for testing. `--run` is a hard timer in `cordial-run` and
/// the launcher's own default is a day, which is unhelpful when what is being
/// checked is that a launch happens at all.
fn run_seconds_override() -> Option<u64> {
    std::env::var("CORDIAL_SHELL_RUN_SECONDS").ok().and_then(|v| v.parse().ok())
}
