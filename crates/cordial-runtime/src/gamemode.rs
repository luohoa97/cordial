//! Feral Interactive's GameMode, asked for over D-Bus
//! (`com.feralinteractive.GameMode`, `RegisterGame(pid)`).
//!
//! **Absence is the ordinary case and must not fail a launch.** On by default, as
//! Sober does; `CORDIAL_GAMEMODE=0` turns it off. It lives here rather than in
//! `bin/cordial-run/` so a live `settings.set` can reach it (ADR-044).

use std::sync::mpsc;
use std::sync::Mutex;
use std::time::Duration;
use tracing::Level;

const SERVICE: &str = "com.feralinteractive.GameMode";
const OBJECT: &str = "/com/feralinteractive/GameMode";

/// How long a live change waits before reporting it is still waiting: the
/// launcher gives up on a request after two seconds.
const LIVE_WAIT: Duration = Duration::from_millis(1500);

/// Held for the process so that [`unregister`] need not open a bus connection
/// during teardown.
static CONNECTION: std::sync::OnceLock<zbus::Connection> = std::sync::OnceLock::new();

/// A failure is not kept, so turning the setting on again tries again.
fn connection() -> Option<&'static zbus::Connection> {
    if CONNECTION.get().is_none() {
        let _ = CONNECTION.set(cordial_bus::session().ok()?);
    }
    CONNECTION.get()
}

/// Service, object and interface to ask. In a Flatpak our pid is the sandbox's,
/// which to gamemoded names some other process on the host, so the request goes
/// to the portal, which translates it. There is no fallback to the direct call
/// there: it could tune a stranger. The portal route is INFERRED, not run in a
/// Flatpak.
fn destination(sandboxed: bool) -> (&'static str, &'static str, &'static str) {
    if sandboxed {
        ("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.GameMode")
    } else {
        (SERVICE, OBJECT, SERVICE)
    }
}

/// gamemoded answers a successful method call with `-1` (refused, or already
/// registered) or `-2` (its config asks for a supervisor), so read the reply.
fn call_daemon(method: &str) -> Result<i32, String> {
    let conn = connection().ok_or_else(|| "no session bus".to_string())?;
    let pid = std::process::id() as i32;
    let (service, object, interface) = destination(cordial_plugins::sandbox::in_flatpak());
    cordial_bus::call(conn, service, object, interface, method, &(pid,)).map_err(|e| e.to_string())
}

/// What this process has asked of gamemoded, and what it was told.
struct State {
    /// The setting. `None` until first read, so the launch environment seeds it
    /// exactly once and a live change made before startup registration runs is
    /// not overwritten by it.
    enabled: Option<bool>,
    /// Whether gamemoded answered yes, so an `UnregisterGame` is never sent for
    /// a registration that did not happen.
    registered: bool,
    /// [`register`] has run. Before that a live change only records the wish:
    /// startup registration is still to come and will honour it.
    started: bool,
}

static STATE: Mutex<State> = Mutex::new(State { enabled: None, registered: false, started: false });

/// The state is process-global, so every test that changes it, here and in
/// `live_settings`, takes this one lock.
#[cfg(test)]
pub(crate) static TEST_GUARD: Mutex<()> = Mutex::new(());

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|e| e.into_inner())
}

fn enabled_from_env() -> bool {
    enabled_for(std::env::var("CORDIAL_GAMEMODE").ok().as_deref())
}

/// The gate's decision, separate from where it reads it so it can be tested.
fn enabled_for(v: Option<&str>) -> bool {
    !matches!(v.map(str::trim), Some("0" | "off" | "false" | "no"))
}

/// CPU threads the calling thread may run on. gamemoded pins all alike.
fn cpus() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// Warned about at or below this. gamemoded will not pin below four, so four is
/// the worst it does: two cores and their siblings.
const FEW_CPUS: usize = 4;

/// What to say when registering left fewer CPU threads than there were.
fn limit_notice(before: usize, after: usize) -> Option<(Level, String)> {
    if after >= before {
        return None;
    }
    let level = if after <= FEW_CPUS { Level::WARN } else { Level::INFO };
    let line =
        format!("GameMode limits Roblox to {after} of {before} CPU threads (pin_cores or park_cores in gamemode.ini)");
    Some((level, line))
}

/// Why a registration was turned down. The portal also answers -2 when it cannot
/// reach GameMode at all, so in a Flatpak that is not known to be a refusal.
fn refusal(rc: i32, sandboxed: bool) -> String {
    if sandboxed && rc == -2 {
        "GameMode is not available and may not be installed (the portal answered -2)".to_string()
    } else {
        format!("gamemoded declined to register this process (rc {rc})")
    }
}

/// Ask gamemoded for what `want` says, if not already so: the one place for
/// startup, teardown and live changes. `call` and `cpus` are faked in tests.
/// Returns what to say, or `None`.
fn reconcile(
    st: &mut State,
    want: bool,
    call: &dyn Fn(&str) -> Result<i32, String>,
    cpus: &dyn Fn() -> usize,
    say: &dyn Fn(String),
) -> Option<String> {
    if want == st.registered {
        return None;
    }
    if want {
        let before = cpus();
        match call("RegisterGame") {
            Ok(0) => {
                st.registered = true;
                say(format!(
                    "registered pid {}: performance governor, raised priority, \
                     GPU performance profile, screensaver inhibited",
                    std::process::id()
                ));
                // gamemoded has set the affinity by the time it replies.
                match limit_notice(before, cpus()) {
                    Some((Level::WARN, line)) => tracing::warn!(target: "gamemode", "{line}"),
                    Some((_, line)) => say(line),
                    None => {}
                }
                None
            }
            // Said plainly rather than folded into the error path below. A
            // daemon that answered and declined is a different situation from
            // one that is not there, and only the second is the ordinary case.
            Ok(rc) => {
                let msg = refusal(rc, cordial_plugins::sandbox::in_flatpak());
                say(msg.clone());
                Some(msg)
            }
            Err(e) => {
                let msg = format!("not available, continuing without it: {e}");
                say(msg.clone());
                Some(msg)
            }
        }
    } else {
        match call("UnregisterGame") {
            Ok(0) => {
                st.registered = false;
                say("unregistered".to_string());
                None
            }
            // Whatever it answered, this process is no longer asking. Keeping
            // `registered` true after a refusal would make every later "off"
            // retry a call the daemon has already told us it will not honour.
            Ok(rc) => {
                st.registered = false;
                let msg = format!("UnregisterGame returned {rc}");
                say(msg.clone());
                Some(msg)
            }
            Err(e) => {
                st.registered = false;
                let msg = format!("UnregisterGame failed: {e}");
                say(msg.clone());
                Some(msg)
            }
        }
    }
}

fn print(line: String) {
    tracing::info!(target: "gamemode", "{line}");
}

/// Startup: register if the setting says so. Called once, before the engine
/// loads, so the governor is already up when the shader compiles and the asset
/// cache warms.
pub fn register() {
    let mut st = state();
    st.started = true;
    let want = *st.enabled.get_or_insert_with(enabled_from_env);
    if !want {
        tracing::info!(target: "gamemode", "off (CORDIAL_GAMEMODE=0)");
        return;
    }
    reconcile(&mut st, true, &call_daemon, &cpus, &print);
}

/// Teardown: withdraw the registration now, rather than leaving the governor
/// raised until gamemoded's poll notices the pid is gone.
pub fn unregister() {
    let mut st = state();
    // `enabled` is left alone: this is the process ending, not a choice.
    reconcile(&mut st, false, &call_daemon, &cpus, &print);
}

/// The setting as it stands, for the live `get` reply.
pub fn current() -> bool {
    *state().enabled.get_or_insert_with(enabled_from_env)
}

/// Whether this process is registered with gamemoded right now, which is not
/// the same as whether it is enabled: a machine with no daemon is enabled and
/// never registered.
pub fn registered() -> bool {
    state().registered
}

/// A live change. Records the wish and, once startup registration has run, tells
/// gamemoded. Returns a note for the shell, `None` for a plain yes.
///
/// Called on its own thread and waited for only [`LIVE_WAIT`], since the calling
/// socket serves one peer at a time.
pub fn set_enabled(on: bool) -> Option<String> {
    set_enabled_with(on, call_daemon, LIVE_WAIT)
}

fn set_enabled_with(
    on: bool,
    call: impl Fn(&str) -> Result<i32, String> + Send + 'static,
    wait: Duration,
) -> Option<String> {
    {
        let mut st = state();
        st.enabled = Some(on);
        if !st.started {
            // Startup registration has not happened, and will read the value
            // just stored. Nothing to ask the daemon yet.
            return None;
        }
    }
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("cordial-gamemode".into()).spawn(move || {
        // The lock is held across the daemon call on purpose: two quick flips
        // must reach gamemoded in the order they were made, and this is what
        // serialises them.
        let mut st = state();
        // Decided under the lock, from the wish as it stands now, so a flip that
        // overtook this one is honoured rather than undone by it.
        let want = st.enabled.unwrap_or(on);
        let note = reconcile(&mut st, want, &call, &cpus, &print);
        let _ = tx.send(note);
    });
    if spawned.is_err() {
        return Some("could not start a thread to ask gamemoded".to_string());
    }
    match rx.recv_timeout(wait) {
        Ok(note) => note,
        Err(_) => Some("gamemoded has not answered yet; the result is in the client's log".to_string()),
    }
}

#[cfg(test)]
mod tests;
