//! Changing a running game's settings from Settings (ADR-044), over the runtime
//! protocol (ADR-055): a change to `shell.json` is noticed, and only the live
//! keys that moved are sent, as `settings.set`, to each client over one
//! `cordial.runtime/1` connection held until it exits
//! (`cordial_runtime::control`). Closing the launcher window leaves it
//! (ADR-031), a dropped one is reconnected with `reattach`, and a later
//! launcher adopts a runtime it finds listening.
//!
//! `settings.get` declares each key `live` or `next-launch`, with
//! `settings_table` the fallback for a runtime that did not answer.
//!
//! Watching the file covers every source of change. The directory is watched,
//! not the file: saves rename over `shell.json`, and a watch on the old inode
//! goes quiet. A half-written file is not the defaults: `shell_config::load`
//! answers defaults for what it cannot parse, which would push every live
//! setting back, so this parses strictly and changes nothing on failure.

use crate::shell_config::{self, ShellConfig};
use cordial_protocol::settings::{Accel, Applies as Declared, Throttle};
use cordial_protocol::{msg, socket, Event, Update};
use cordial_shell::i18n::{fill, noop, tr};
use cordial_shell::runtime_session::{self as session, Link, OpenError, OpenOptions, SessionDir};
use cordial_shell::settings_table::{setting, Applies};
use libadwaita::gio;
use libadwaita::glib;
use libadwaita::prelude::*;
use serde_json::Value;
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

// ---- reading the live values out of a config --------------------------------

/// The live keys of a config, as wire updates, in `KEYS` order.
pub fn live_updates(config: &ShellConfig) -> Vec<Update> {
    use shell_config::{PointerAcceleration, ThrottleWhen};
    vec![
        Update::PointerAcceleration(match config.pointer_acceleration {
            PointerAcceleration::UnlockedCursor => Accel::Unlocked,
            PointerAcceleration::Always => Accel::Always,
        }),
        Update::Throttle(match config.throttle {
            ThrottleWhen::Visible => Throttle::Visible,
            ThrottleWhen::Unfocused => Throttle::Unfocused,
            ThrottleWhen::Off => Throttle::Off,
        }),
        Update::CloseOnLeave(config.close_on_leave),
        Update::Gamemode(config.gamemode),
        Update::Gamepad(config.gamepad),
        Update::TitleBar(config.title_bar),
    ]
}

/// The updates in `wanted` that differ from what `have` says is in force. A key
/// `have` lacks counts as different.
pub fn changed(have: &[Update], wanted: &[Update]) -> Vec<Update> {
    wanted.iter().filter(|w| !have.contains(w)).cloned().collect()
}

/// Read `shell.json`. `None` for a missing file or one that is not JSON; see the
/// module comment for why that is not "defaults". One value this Cordial does
/// not know is not that: the rest of the file still counts.
pub fn read_strict(path: &Path) -> Option<ShellConfig> {
    let text = std::fs::read_to_string(path).ok()?;
    shell_config::parse(&text).ok()
}

// ---- what is running, and what it has been told ----------------------------

struct Target {
    pid: u32,
    /// Where the client's `ctl.sock` is. The shell made it for a client it
    /// spawned and found it for one it adopted.
    session: SessionDir,
    link: Option<Arc<Link>>,
    /// Whether a link to this client has ever been up, which is what makes the
    /// next `hello` a reattach.
    ever_linked: bool,
    /// What this client is known to be running with: the launch environment
    /// until the first connection, and what the runtime reports in force after.
    sent: Vec<Update>,
    /// How the runtime says each key reaches it. Empty until it has answered.
    declared: std::collections::BTreeMap<String, Declared>,
    runtime: Option<String>,
    /// Failed attempts since the wanted values last changed or a link was up.
    failures: u32,
    /// Found running rather than started by this shell, so there is no child to
    /// watch and the link ending for good is how it is known to be gone.
    adopted: bool,
    /// A newer controller replaced this launcher. Not reconnected to: two
    /// controllers each replacing the other is not control.
    superseded: bool,
    /// The runtime id its handshake must name, when it is not the built-in
    /// Android runtime. The launcher knows what it started.
    expect_id: Option<String>,
}

/// A client that has not answered in this many tries stops being retried until
/// the wanted values change again. Once a second, so about half a minute: long
/// enough to cover the engine loading before the socket exists.
const GIVE_UP_AFTER: u32 = 30;

/// A change the running runtime cannot take now, kept so a window that wants to
/// say so (and a test) can read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Notice {
    pub pid: u32,
    pub key: String,
    pub text: String,
}

const MAX_NOTICES: usize = 32;

#[derive(Default)]
struct State {
    targets: Vec<Target>,
    wanted: Vec<Update>,
    /// The whole config as JSON at the last `want`, to tell which keys moved.
    /// `None` until the first, which is a baseline and reports nothing.
    wanted_json: Option<Value>,
    notices: std::collections::VecDeque<Notice>,
}

/// One delivery to attempt, copied out so no lock is held across a socket call:
/// a client that takes its two-second timeout must not stop the GTK thread
/// registering the next one.
struct Job {
    pid: u32,
    session: SessionDir,
    link: Option<Arc<Link>>,
    reattach: bool,
    expect_id: Option<String>,
}

impl State {
    fn register(
        &mut self,
        pid: u32,
        session: SessionDir,
        launched_with: Vec<Update>,
        link: Option<Arc<Link>>,
        adopted: bool,
    ) {
        self.targets.retain(|t| t.pid != pid);
        let ever_linked = link.is_some();
        self.targets.push(Target {
            pid,
            session,
            link,
            ever_linked,
            sent: launched_with,
            declared: Default::default(),
            runtime: None,
            failures: 0,
            adopted,
            superseded: false,
            expect_id: None,
        });
    }

    fn unregister(&mut self, pid: u32) -> Option<Target> {
        let at = self.targets.iter().position(|t| t.pid == pid)?;
        Some(self.targets.remove(at))
    }

    /// Record the newest wanted values. `true` when anything needs doing.
    fn want(&mut self, wanted: Vec<Update>) -> bool {
        if wanted != self.wanted {
            self.wanted = wanted;
            for t in &mut self.targets {
                t.failures = 0;
            }
        }
        self.outstanding()
    }

    /// What `target` still needs sent: the wanted values it is not running,
    /// less the keys its runtime declared it has no use for.
    fn diff(&self, t: &Target) -> Vec<Update> {
        changed(&t.sent, &self.wanted)
            .into_iter()
            .filter(|u| t.declared.get(u.key()) != Some(&Declared::Unsupported))
            .collect()
    }

    fn needs_link(t: &Target) -> bool {
        t.link.as_ref().is_none_or(|l| !l.alive())
    }

    /// Whether another launcher has this client now. The link is asked as well
    /// as the flag, as it learns this on its reader thread first: connecting in
    /// that gap takes control back, and two launchers would do that to each
    /// other for ever.
    fn replaced(t: &Target) -> bool {
        t.superseded || t.link.as_ref().is_some_and(|l| l.superseded())
    }

    /// Whether `t` has anything to be done: a link to open or a value to send.
    /// Never for a replaced launcher, as sending a value opens a link.
    fn due(&self, t: &Target) -> bool {
        !Self::replaced(t) && t.failures < GIVE_UP_AFTER && (Self::needs_link(t) || !self.diff(t).is_empty())
    }

    fn outstanding(&self) -> bool {
        self.targets.iter().any(|t| self.due(t))
    }

    fn plan(&self) -> Vec<Job> {
        self.targets
            .iter()
            .filter(|t| self.due(t))
            .map(|t| Job {
                pid: t.pid,
                session: t.session.clone(),
                link: t.link.clone().filter(|l| l.alive()),
                reattach: t.ever_linked,
                expect_id: t.expect_id.clone(),
            })
            .collect()
    }

    /// A link is up. What the runtime says it is running replaces what the
    /// launch environment was assumed to have given it, so the diff after this
    /// is against the truth and a value it already holds is not sent again.
    fn linked(&mut self, pid: u32, link: Arc<Link>) {
        let Some(t) = self.targets.iter_mut().find(|t| t.pid == pid) else { return };
        let est = link.established();
        t.declared = est.declared.clone();
        t.runtime = Some(format!("{} {}", est.runtime.id, est.runtime.version));
        if !est.values.is_empty() {
            // One key at a time: `from_payload` refuses a whole object for one
            // bad value, and a value set by hand in the environment must cost
            // only its own key.
            let reported: Vec<Update> = est
                .values
                .iter()
                .filter_map(|(k, v)| {
                    let one = Value::Object([(k.clone(), v.clone())].into_iter().collect());
                    msg::SettingsSet::from_payload(&one).ok().and_then(|b| b.updates.into_iter().next())
                })
                .collect();
            if !reported.is_empty() {
                t.sent = reported;
            }
        }
        t.link = Some(link);
        t.ever_linked = true;
        t.failures = 0;
    }

    fn delivered(&mut self, pid: u32, updates: &[Update]) {
        if let Some(t) = self.targets.iter_mut().find(|t| t.pid == pid) {
            for u in updates {
                t.sent.retain(|s| s.key() != u.key());
                t.sent.push(u.clone());
            }
            t.failures = 0;
        }
    }

    fn failed(&mut self, pid: u32) -> u32 {
        match self.targets.iter_mut().find(|t| t.pid == pid) {
            Some(t) => {
                t.failures += 1;
                t.failures
            }
            None => 0,
        }
    }

    fn give_up(&mut self, pid: u32) {
        if let Some(t) = self.targets.iter_mut().find(|t| t.pid == pid) {
            t.failures = GIVE_UP_AFTER;
        }
    }

    /// How a key reaches this client: the runtime's own word when it has given
    /// one, and this shell's table when it has not.
    fn applies_to(t: &Target, key: &str) -> Option<Declared> {
        t.declared.get(key).copied().or_else(|| match setting(key)?.applies {
            Applies::Live => Some(Declared::Live),
            Applies::NextLaunch => Some(Declared::NextLaunch),
            Applies::Shell => None,
        })
    }

    /// Note which changed keys a running client will not take until its next
    /// launch, or at all.
    fn note_changes(&mut self, now: &Value) {
        let before = self.wanted_json.replace(now.clone());
        let (Some(Value::Object(before)), Value::Object(after)) = (before, now) else { return };
        let moved: Vec<&String> = after.iter().filter(|(k, v)| before.get(*k) != Some(*v)).map(|(k, _)| k).collect();
        let mut fresh = Vec::new();
        for t in &self.targets {
            for key in &moved {
                let text = match Self::applies_to(t, key) {
                    Some(Declared::NextLaunch) => "applies at next launch".to_string(),
                    Some(Declared::Unsupported) => "this runtime has no use for it".to_string(),
                    _ => continue,
                };
                let by = t.runtime.as_deref().map(|r| format!(" ({r} declares it)")).unwrap_or_default();
                fresh.push(Notice { pid: t.pid, key: (*key).clone(), text: format!("{text}{by}") });
            }
        }
        for n in fresh {
            tracing::info!(target: "live", "pid {}: {}: {}", n.pid, n.key, n.text);
            if self.notices.len() == MAX_NOTICES {
                self.notices.pop_front();
            }
            self.notices.push_back(n);
        }
    }
}

static STATE: Mutex<State> = Mutex::new(State {
    targets: Vec::new(),
    wanted: Vec::new(),
    wanted_json: None,
    notices: std::collections::VecDeque::new(),
});
static WAKE: OnceLock<Sender<()>> = OnceLock::new();

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn wake() {
    if let Some(tx) = WAKE.get() {
        let _ = tx.send(());
    }
}

/// Start the delivery thread. Idempotent.
fn ensure_worker() {
    WAKE.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("cordial-live".into())
            .spawn(move || worker(rx))
            .expect("a thread can be spawned");
        tx
    });
}

fn worker(rx: Receiver<()>) {
    loop {
        deliver_once();
        let retry = state().outstanding();
        if retry {
            match rx.recv_timeout(Duration::from_secs(1)) {
                Ok(()) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return,
            }
        } else if rx.recv().is_err() {
            return;
        }
    }
}

/// What an event is worth a line in the shell's output. Never an id of a person.
fn narrate_event(pid: u32, ev: &Event) {
    let what = match ev.ev.as_str() {
        msg::names::GAME_JOINED => match ev.payload::<msg::GameJoined>() {
            Ok(j) => format!("game.joined place {}", j.place_id),
            Err(_) => return,
        },
        msg::names::GAME_LEFT => "game.left".to_string(),
        msg::names::SESSION_STATE => match ev.payload::<msg::SessionState>() {
            Ok(s) => format!("session.state signed_in={}", s.signed_in),
            Err(_) => return,
        },
        msg::names::ENGINE_VERSION => match ev.payload::<msg::EngineVersion>() {
            Ok(v) => format!("engine.version {}", v.version),
            Err(_) => return,
        },
        msg::names::GAME_PRESENCE => "game.presence".to_string(),
        msg::names::EVENTS_DROPPED => format!("events.dropped {}", ev.p["count"]),
        msg::names::BYE => format!("bye {}", ev.p["reason"].as_str().unwrap_or("")),
        // Anything else, including a runtime's private `x-` events, is the
        // report's business and not the terminal's.
        _ => return,
    };
    tracing::debug!(target: "live", "pid {pid}: runtime event: {what}");
}

fn options(pid: u32, session_id: &str, reattach: bool, expect_id: Option<String>) -> OpenOptions {
    let mut o = OpenOptions::new(session_id);
    if expect_id.is_some() {
        o.expect_id = expect_id;
    }
    o.reattach = reattach;
    o.on_event = Arc::new(move |ev| narrate_event(pid, ev));
    // The reader thread ends when the connection does. Waking the worker is
    // what turns that into a reconnect within the second, instead of whenever
    // the next settings change happens to come.
    o.on_close = Arc::new(wake);
    o
}

/// Connect to a job's runtime, or say why not.
fn connect(job: &Job) -> Option<Arc<Link>> {
    match Link::open(&job.session.dir, options(job.pid, &job.session.id, job.reattach, job.expect_id.clone())) {
        Ok(link) => {
            let est = link.established();
            tracing::info!(
                target: "live",
                "pid {}: runtime {} {} ({}), {}, protocol {}, live: {}",
                job.pid,
                est.runtime.id,
                est.runtime.version,
                est.client.name,
                if job.reattach { "reattached" } else { "attached" },
                est.protocol,
                est.caps.keys().cloned().collect::<Vec<_>>().join(" ")
            );
            Some(Arc::new(link))
        }
        Err(OpenError::Unreachable(e)) => {
            let n = state().failed(job.pid);
            // The first failure is expected while the engine is still loading,
            // so say nothing until it has gone on a while.
            if n == 5 || n == GIVE_UP_AFTER {
                tracing::warn!(target: "live", "live settings could not reach pid {} ({e}); try {n}", job.pid);
            }
            None
        }
        Err(OpenError::Failed(why)) => {
            // An exchange that happened and failed will not improve by being
            // repeated, and repeating it would be a stream of refused hellos at
            // a process that already answered.
            state().give_up(job.pid);
            tracing::warn!(target: "live", "pid {}: the runtime's handshake failed ({why}); not retrying", job.pid);
            None
        }
    }
}

fn deliver_once() {
    {
        let mut s = state();
        for t in s.targets.iter_mut().filter(|t| !t.superseded) {
            if t.link.as_ref().is_some_and(|l| l.superseded()) {
                t.superseded = true;
                tracing::info!(target: "live", "pid {}: another controller took over this runtime; leaving it", t.pid);
            }
        }
    }
    let plan = state().plan();
    for job in plan {
        let link = match job.link.clone() {
            Some(l) => l,
            None => match connect(&job) {
                Some(l) => {
                    state().linked(job.pid, l.clone());
                    l
                }
                None => {
                    drop_if_gone(&job);
                    continue;
                }
            },
        };
        if link.superseded() {
            continue;
        }
        let diff = {
            let s = state();
            s.targets.iter().find(|t| t.pid == job.pid).map(|t| s.diff(t)).unwrap_or_default()
        };
        if diff.is_empty() {
            continue;
        }
        match link.settings_set(&diff) {
            Ok(reply) => {
                state().delivered(job.pid, &diff);
                // What the client applied but could not fully do (a sink change
                // with nothing playing). The settings window has no place to
                // show it.
                for (key, note) in &reply.notes {
                    tracing::info!(target: "live", "pid {}: {key}: {note}", job.pid);
                }
                tracing::debug!(
                    target: "live",
                    "live settings -> pid {}: {}",
                    job.pid,
                    diff.iter().map(|u| u.key()).collect::<Vec<_>>().join(", ")
                );
            }
            Err(why) => {
                let n = state().failed(job.pid);
                if n == 5 || n == GIVE_UP_AFTER {
                    tracing::warn!(target: "live", "live settings could not reach pid {} ({why}); try {n}", job.pid);
                }
            }
        }
    }
}

/// A client found running that has stopped answering for good is gone, and
/// nothing else will say so: it has no child to reap.
fn drop_if_gone(job: &Job) {
    let mut s = state();
    let gone = s.targets.iter().any(|t| t.pid == job.pid && t.adopted && t.failures >= GIVE_UP_AFTER);
    if gone {
        s.unregister(job.pid);
        tracing::info!(target: "live", "pid {}: no longer answering; no longer controlling it", job.pid);
    }
}

/// Remember a client this shell started, with the values its environment gave
/// it. If the file has moved on since, the difference is sent as soon as its
/// socket answers.
pub fn register(pid: u32, session: SessionDir, launched_with: Vec<Update>) {
    ensure_worker();
    let outstanding = {
        let mut s = state();
        s.register(pid, session, launched_with, None, false);
        s.outstanding()
    };
    if outstanding {
        wake();
    }
}

/// As [`register`], for a runtime that is not the built-in one: its handshake
/// must name `runtime_id`, which is what the launcher started.
pub fn register_runtime(pid: u32, session: SessionDir, launched_with: Vec<Update>, runtime_id: &str) {
    ensure_worker();
    let outstanding = {
        let mut s = state();
        s.register(pid, session, launched_with, None, false);
        if let Some(t) = s.targets.iter_mut().find(|t| t.pid == pid) {
            t.expect_id = Some(runtime_id.to_string());
        }
        s.outstanding()
    };
    if outstanding {
        wake();
    }
}

pub fn unregister(pid: u32) {
    let gone = state().unregister(pid);
    // Dropping the target closes its link; the runtime is exiting or has, and
    // the directory it made is no use to the next launch.
    if let Some(t) = gone {
        t.session.remove();
    }
}

/// What the Settings window says about the game that is running, from the
/// runtime's own declaration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Running {
    pub version: String,
    /// The names of the settings that apply now, at next launch, and not at all.
    pub now: Option<String>,
    pub later: Option<String>,
    pub unused: Option<String>,
    /// About the last change the running game did not take.
    pub notice: Option<String>,
}

/// The title of the setting's row in Settings. The runtime only names the key,
/// so one with no row here is spelled out.
fn label(key: &str) -> String {
    let title = match key {
        "title_bar" => noop("Title bar"),
        "close_on_leave" => noop("Quit when you leave a game"),
        "gamemode" => noop("Feral GameMode"),
        "gamepad" => noop("Controllers"),
        "pointer_acceleration" => noop("Raw mouse input"),
        "throttle" => noop("Slow down in the background"),
        "graphics" => noop("Renderer"),
        "graphics_optimization_mode" => noop("Reported device"),
        "present_mode" => noop("Frame pacing"),
        "mangohud" => noop("MangoHUD overlay"),
        "vkbasalt" => noop("Shaders (vkBasalt)"),
        "gpu" => noop("Graphics card"),
        "frame_spacing" => noop("Smooth Frames (frame spacing)"),
        "render_scale" => noop("Render scale"),
        "sound_delay" => noop("Audio latency"),
        "touchscreen" => noop("Touchscreen"),
        "unpacked_plugins" => noop("Plugin folders"),
        "launch_wrapper" => noop("Launch wrapper"),
        "launch_env" => noop("Environment variables"),
        "roblox" => noop("Roblox build"),
        "game_runtime" => noop("Game runtime"),
        _ => {
            let spaced = key.replace('_', " ");
            let mut chars = spaced.chars();
            return chars.next().map(|c| c.to_uppercase().collect::<String>() + chars.as_str()).unwrap_or_default();
        }
    };
    tr(title)
}

fn summarize(t: &Target, last: Option<&Notice>) -> Option<Running> {
    // "<id> <version>". The id is for logs, not for people.
    let version = t.runtime.as_deref()?.rsplit(' ').next()?;
    let list = |want: Declared| {
        let keys: Vec<String> = t.declared.iter().filter(|(_, a)| **a == want).map(|(k, _)| label(k)).collect();
        (!keys.is_empty()).then(|| keys.join(", "))
    };
    let notice = last.filter(|n| n.pid == t.pid).map(|n| {
        let text = match State::applies_to(t, &n.key) {
            Some(Declared::Unsupported) => tr("{name} is not used by this runtime."),
            _ => tr("{name} applies at next launch."),
        };
        fill(&text, &[("name", &label(&n.key))])
    });
    Some(Running {
        version: fill(&tr("Version {version}"), &[("version", &version)]),
        now: list(Declared::Live),
        later: list(Declared::NextLaunch),
        unused: list(Declared::Unsupported),
        notice,
    })
}

/// The first running client that has told us how it takes settings, for the
/// Settings window. `None` when nothing is running, and the window then shows
/// nothing, which is what it showed before there was a running client to ask.
pub fn running_summary() -> Option<Running> {
    let s = state();
    s.targets.iter().find_map(|t| summarize(t, s.notices.back()))
}

/// Whether a client started or adopted by this launcher is running.
pub fn any_running() -> bool {
    !state().targets.is_empty()
}

/// The values the shell currently wants running clients to have.
pub fn want(config: &ShellConfig) {
    ensure_worker();
    let json = serde_json::to_value(config).unwrap_or(Value::Null);
    let outstanding = {
        let mut s = state();
        s.note_changes(&json);
        s.want(live_updates(config))
    };
    if outstanding {
        wake();
    }
}

/// Take over runtimes already running in this user's profiles, for a restarted
/// launcher (a closed window keeps the same process and link, ADR-031). Run
/// once, off the GTK thread, since opening a link can take two seconds. A
/// socket that does not answer is left alone: the runtime may be loading, and
/// removing its directory would take its channel.
pub fn adopt_running() {
    ensure_worker();
    let spawned = std::thread::Builder::new().name("cordial-adopt".into()).spawn(|| {
        for name in cordial_shell::profile::list() {
            let Ok(profile_dir) = cordial_shell::profile::dir(&name) else { continue };
            for found in session::list_sessions(&profile_dir.join("runtime")) {
                let Ok(stream) = socket::connect(&found.dir) else { continue };
                let Some(pid) = session::peer_pid(&stream) else { continue };
                if state().targets.iter().any(|t| t.pid == pid) {
                    continue;
                }
                match Link::open_stream(stream, options(pid, &found.id, true, None)) {
                    Ok(link) => {
                        let link = Arc::new(link);
                        let est = link.established();
                        tracing::info!(
                            target: "live",
                            "found {} {} running as pid {pid} in profile {name:?}; reattached, live: {}",
                            est.runtime.id,
                            est.runtime.version,
                            est.caps.keys().cloned().collect::<Vec<_>>().join(" ")
                        );
                        let outstanding = {
                            let mut s = state();
                            s.register(pid, found, Vec::new(), Some(link.clone()), true);
                            s.linked(pid, link);
                            s.outstanding()
                        };
                        if outstanding {
                            wake();
                        }
                    }
                    Err(e) => {
                        tracing::warn!(target: "live", "pid {pid} in profile {name:?} did not take a reattach ({e})")
                    }
                }
            }
        }
    });
    if let Err(e) = spawned {
        tracing::warn!(target: "live", "could not look for running clients ({e})");
    }
}

// ---- watching the file ------------------------------------------------------

/// How long the directory must be quiet before the file is read. A save is a
/// burst of events; reading in the middle of it is the half-written case.
pub const DEBOUNCE: Duration = Duration::from_millis(150);

/// Keeps a directory monitor alive. Dropping it stops the watch.
pub struct FileWatch {
    _monitor: gio::FileMonitor,
}

/// Call `on_settled` once after `path` has changed and gone quiet. The calling
/// thread must have acquired the GLib main context that runs it (the GTK
/// thread).
pub fn watch_file(path: &Path, on_settled: impl Fn() + 'static) -> Result<FileWatch, String> {
    let name = path.file_name().ok_or("the config path has no file name")?.to_owned();
    let dir = path.parent().ok_or("the config path has no directory")?;
    // Created if absent: nobody has saved a setting yet on a fresh install, and
    // a watch that failed for that reason would never start.
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let monitor = gio::File::for_path(dir)
        .monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE)
        .map_err(|e| e.to_string())?;
    monitor.set_rate_limit(50);

    let latest: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    let on_settled = Rc::new(on_settled);
    monitor.connect_changed(move |_, file, other, event| {
        use gio::FileMonitorEvent as E;
        if !matches!(event, E::Created | E::Changed | E::ChangesDoneHint | E::Renamed | E::MovedIn | E::Deleted) {
            return;
        }
        let mentions =
            |f: Option<&gio::File>| f.and_then(|f| f.basename()).is_some_and(|b| b.as_os_str() == name.as_os_str());
        if !(mentions(Some(file)) || mentions(other)) {
            return;
        }
        // Trailing edge: each event pushes the read back. A generation counter
        // and a future on the thread-default context, because these handles are
        // not `Send`, and `timeout_add_local_once` would attach to the process
        // default, which a test spinning its own context does not run.
        let generation = latest.get().wrapping_add(1);
        latest.set(generation);
        let latest = Rc::clone(&latest);
        let done = Rc::clone(&on_settled);
        glib::MainContext::ref_thread_default().spawn_local(async move {
            glib::timeout_future(DEBOUNCE).await;
            if latest.get() == generation {
                done();
            }
        });
    });
    Ok(FileWatch { _monitor: monitor })
}

/// Watch `shell.json` and keep the running clients in step with it. The
/// returned guard must be kept for the life of the application.
pub fn start(config_path: &Path, current: &ShellConfig) -> Option<FileWatch> {
    want(current);
    // A runtime that outlived the launcher that started it is still listening.
    adopt_running();
    let path = config_path.to_path_buf();
    // The last successful read, the whole document: an unchanged save sends
    // nothing, and a `next-launch` change is worth a line in the log.
    let seen = Rc::new(RefCell::new(serde_json::to_value(current).unwrap_or(Value::Null)));
    let announced_bad = Rc::new(Cell::new(false));
    let watch_path = path.clone();
    let result = watch_file(&watch_path, move || match read_strict(&path) {
        Some(config) => {
            announced_bad.set(false);
            let now = serde_json::to_value(&config).unwrap_or(Value::Null);
            if *seen.borrow() != now {
                *seen.borrow_mut() = now;
                want(&config);
            }
        }
        None => {
            if !announced_bad.replace(true) {
                tracing::warn!(
                    target: "live",
                    "{} changed but could not be read; keeping the running settings",
                    path.display()
                );
            }
        }
    });
    match result {
        Ok(w) => Some(w),
        Err(e) => {
            tracing::warn!(target: "live", "not watching {} ({e}); running games keep their settings", watch_path.display());
            None
        }
    }
}

#[cfg(test)]
mod tests;
