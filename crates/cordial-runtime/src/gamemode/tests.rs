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
    // The daemon answers only once the caller has given up waiting.
    let (answer, answered) = std::sync::mpsc::channel::<()>();
    let note = set_enabled_with(
        true,
        move |_| {
            let _ = answered.recv_timeout(Duration::from_secs(10));
            Ok(0)
        },
        Duration::from_millis(50),
    );
    answer.send(()).unwrap();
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

#[test]
fn the_portals_minus_two_is_not_called_a_refusal() {
    assert!(refusal(-2, true).contains("may not be installed"));
    assert!(refusal(-2, false).contains("declined"));
    assert!(refusal(-1, true).contains("declined"));
}
