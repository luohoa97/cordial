//! Feral Interactive's GameMode, asked for over D-Bus
//! (`com.feralinteractive.GameMode`, `RegisterGame(pid)`).
//!
//! **Absence is the ordinary case and must not fail a launch.** On by default, as
//! Sober does; `CORDIAL_GAMEMODE=0` turns it off. It lives here rather than in
//! `bin/load/` so a live `settings.set` can reach it (ADR-044).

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
                let msg = format!("gamemoded declined to register this process (rc {rc})");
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
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    /// A daemon that records what it was asked and answers from a script.
    struct Fake {
        log: RefCell<Vec<String>>,
        answer: Result<i32, String>,
    }
    impl Fake {
        fn new(answer: Result<i32, String>) -> Self {
            Fake { log: RefCell::new(Vec::new()), answer }
        }
        fn call(&self, method: &str) -> Result<i32, String> {
            self.log.borrow_mut().push(method.to_string());
            self.answer.clone()
        }
        fn calls(&self) -> Vec<String> {
            self.log.borrow().clone()
        }
    }

    fn fresh() -> State {
        State { enabled: Some(true), registered: false, started: true }
    }

    fn quiet(_: String) {}

    fn all() -> usize {
        12
    }

    #[test]
    fn turning_it_on_registers_once_and_turning_it_off_unregisters_once() {
        let d = Fake::new(Ok(0));
        let mut st = fresh();
        assert_eq!(reconcile(&mut st, true, &|m| d.call(m), &all, &quiet), None);
        assert!(st.registered);
        // Already registered: asking again must not call the daemon, which
        // answers -1 to a pid it already has.
        assert_eq!(reconcile(&mut st, true, &|m| d.call(m), &all, &quiet), None);
        assert_eq!(reconcile(&mut st, false, &|m| d.call(m), &all, &quiet), None);
        assert!(!st.registered);
        assert_eq!(reconcile(&mut st, false, &|m| d.call(m), &all, &quiet), None);
        assert_eq!(d.calls(), vec!["RegisterGame", "UnregisterGame"]);
    }

    #[test]
    fn a_daemon_that_declines_or_is_absent_leaves_us_unregistered_and_says_so() {
        let mut st = fresh();
        let declined = Fake::new(Ok(-1));
        let note = reconcile(&mut st, true, &|m| declined.call(m), &all, &quiet).expect("a note");
        assert!(note.contains("declined") && note.contains("-1"), "{note}");
        assert!(!st.registered);

        let absent = Fake::new(Err("no session bus".into()));
        let note = reconcile(&mut st, true, &|m| absent.call(m), &all, &quiet).expect("a note");
        assert!(note.contains("not available"), "{note}");
        assert!(!st.registered);
        // And so turning it off has nothing to withdraw: no call is made.
        assert_eq!(reconcile(&mut st, false, &|m| absent.call(m), &all, &quiet), None);
        assert_eq!(absent.calls(), vec!["RegisterGame"]);
    }

    #[test]
    fn a_refused_unregister_still_ends_our_claim() {
        let mut st = fresh();
        st.registered = true;
        let d = Fake::new(Ok(-1));
        let note = reconcile(&mut st, false, &|m| d.call(m), &all, &quiet).expect("a note");
        assert!(note.contains("UnregisterGame returned -1"));
        assert!(!st.registered, "retrying a call the daemon refused would never end");
    }

    #[test]
    fn a_registration_that_leaves_fewer_cpus_says_how_many() {
        let (cpus, said) = (Cell::new(12), RefCell::new(Vec::<String>::new()));
        let pinning = |_: &str| {
            cpus.set(8);
            Ok(0)
        };
        reconcile(&mut fresh(), true, &pinning, &|| cpus.get(), &|line| said.borrow_mut().push(line));
        assert!(said.borrow().iter().any(|l| l.contains("8 of 12 CPU threads")), "{:?}", said.borrow());
    }

    #[test]
    fn only_a_shrink_is_reported_and_a_small_remainder_is_a_warning() {
        assert_eq!(limit_notice(12, 12), None);
        assert_eq!(limit_notice(2, 4), None);
        assert_eq!(limit_notice(12, 8).map(|n| n.0), Some(Level::INFO));
        assert_eq!(limit_notice(12, 4).map(|n| n.0), Some(Level::WARN));
    }

    #[test]
    fn the_environment_spellings_that_turn_it_off() {
        assert!(enabled_for(None));
        assert!(enabled_for(Some("1")));
        assert!(enabled_for(Some("")));
        for off in ["0", "off", "false", "no", " 0 "] {
            assert!(!enabled_for(Some(off)), "{off:?}");
        }
    }

    /// A Flatpak's pid is the sandbox's, and names another process to gamemoded;
    /// only the portal translates it.
    #[test]
    fn a_sandbox_asks_the_portal_and_a_host_asks_gamemoded() {
        assert_eq!(
            destination(true),
            ("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.GameMode")
        );
        assert_eq!(destination(false), (SERVICE, OBJECT, SERVICE));
    }

    use super::TEST_GUARD as GLOBALS;

    #[test]
    fn a_live_change_before_startup_only_records_the_wish() {
        let _g = GLOBALS.lock().unwrap_or_else(|e| e.into_inner());
        *state() = State { enabled: None, registered: false, started: false };
        let asked = std::sync::Arc::new(Mutex::new(Vec::<String>::new()));
        let seen = asked.clone();
        let note = set_enabled_with(
            false,
            move |m| {
                seen.lock().unwrap().push(m.to_string());
                Ok(0)
            },
            Duration::from_secs(2),
        );
        assert_eq!(note, None);
        assert!(asked.lock().unwrap().is_empty(), "nothing to ask before startup registration");
        assert!(!current(), "startup registration will read this, not the environment");
        *state() = State { enabled: None, registered: false, started: false };
    }

    #[test]
    fn a_live_change_after_startup_reaches_the_daemon_and_the_opposite_flips_it_back() {
        let _g = GLOBALS.lock().unwrap_or_else(|e| e.into_inner());
        *state() = State { enabled: Some(false), registered: false, started: true };
        let asked = std::sync::Arc::new(Mutex::new(Vec::<String>::new()));
        let call = |asked: &std::sync::Arc<Mutex<Vec<String>>>| {
            let seen = asked.clone();
            move |m: &str| {
                seen.lock().unwrap().push(m.to_string());
                Ok(0)
            }
        };

        assert_eq!(set_enabled_with(true, call(&asked), Duration::from_secs(2)), None);
        assert!(registered());
        assert!(current());
        // Control: the opposite message withdraws it in the same process.
        assert_eq!(set_enabled_with(false, call(&asked), Duration::from_secs(2)), None);
        assert!(!registered());
        assert!(!current());
        assert_eq!(*asked.lock().unwrap(), vec!["RegisterGame", "UnregisterGame"]);
        *state() = State { enabled: None, registered: false, started: false };
    }

    #[test]
    fn a_slow_daemon_is_reported_as_still_pending_not_as_a_result() {
        let _g = GLOBALS.lock().unwrap_or_else(|e| e.into_inner());
        *state() = State { enabled: Some(false), registered: false, started: true };
        let note = set_enabled_with(
            true,
            |_| {
                std::thread::sleep(Duration::from_millis(400));
                Ok(0)
            },
            Duration::from_millis(50),
        );
        assert!(note.expect("a note").contains("not answered yet"));
        // The request still lands afterwards; wait for it so the next test sees a
        // settled state.
        let end = std::time::Instant::now() + Duration::from_secs(3);
        while !registered() && std::time::Instant::now() < end {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(registered());
        *state() = State { enabled: None, registered: false, started: false };
    }

    /// What gamemoded says about this pid: 0 not active, 1 active but this
    /// client is not registered, 2 registered (`QueryStatus` in its D-Bus API).
    fn status() -> Result<i32, String> {
        call_daemon("QueryStatus")
    }

    /// Against the real `gamemoded`, checked through a different call. Briefly
    /// raises the CPU governor.
    #[test]
    #[ignore = "needs gamemoded on the session bus; briefly raises the CPU governor"]
    fn against_the_real_daemon_a_live_change_registers_and_withdraws_this_process() {
        let _g = GLOBALS.lock().unwrap_or_else(|e| e.into_inner());
        cordial_log::init(false);
        *state() = State { enabled: Some(false), registered: false, started: true };
        let before = status().expect("gamemoded must answer QueryStatus");
        println!("status before: {before}, CPU threads: {}", cpus());
        assert_ne!(before, 2, "this process must not start out registered");

        assert_eq!(set_enabled(true), None, "gamemoded should have said yes");
        let during = status().unwrap();
        println!("status after enabling: {during}, CPU threads: {}", cpus());
        assert_eq!(during, 2, "gamemoded does not list this process as registered");

        assert_eq!(set_enabled(false), None);
        let after = status().unwrap();
        println!("status after disabling: {after}, CPU threads: {}", cpus());
        assert_ne!(after, 2, "gamemoded still lists this process as registered");
        *state() = State { enabled: None, registered: false, started: false };
    }
}
