//! The properties that stop gamepad support being a stub that lies, chiefly that
//! a partial set of natives is refused: a connected pad whose buttons the engine
//! never hears of looks like support that half works.
//!
//! **One test for the gate, on purpose.** The six pointers are process-wide, and
//! `set_gamepad_natives` does not clear a previous store when refusing, so the
//! partial case must run before the complete one. The environment cases need
//! child processes, since `enabled()` and `type_override()` are `OnceLock`s.

use std::process::Command;

/// Four fake pointers. Never dereferenced: the gate only ever asks whether a
/// pointer is null, and a real one would need an engine to resolve it against.
fn fake(n: usize) -> *mut std::ffi::c_void {
    n as *mut std::ffi::c_void
}

/// A partial symbol set, as when a build renames one of the six, must be refused
/// whole and arm nothing. The order below is load-bearing (module comment).
#[test]
fn a_missing_native_refuses_the_whole_set_and_arms_nothing() {
    use cordial_runtime::android::input::{gamepad_natives_ready, set_gamepad_natives};

    assert!(
        !gamepad_natives_ready(),
        "the statics must start null, or the partial case below is measuring a previous store"
    );

    // Five resolve, the capability-declaration native does not.
    let missing = set_gamepad_natives(fake(1), fake(2), fake(3), fake(4), std::ptr::null_mut(), fake(6));
    assert_eq!(
        missing,
        vec!["nativeSetGamepadSupportedKeyWithGamepadType"],
        "the refusal must name what was missing; a bare bool would leave a build \
         with a renamed symbol undiagnosable from a log"
    );
    assert!(
        !gamepad_natives_ready(),
        "a refused set must store nothing -- storing five of six is the half-armed \
         state this gate exists to make unreachable"
    );

    // Two missing, to show the report is not a special case for one name.
    let missing = set_gamepad_natives(std::ptr::null_mut(), fake(2), fake(3), fake(4), fake(5), std::ptr::null_mut());
    assert_eq!(
        missing,
        vec!["nativeGamepadConnectEventWithGamepadType", "nativeSetGamepadSupportedMotionWithGamepadType"]
    );
    assert!(!gamepad_natives_ready());

    // All six, which is the only state that may arm it.
    let missing = set_gamepad_natives(fake(1), fake(2), fake(3), fake(4), fake(5), fake(6));
    assert!(missing.is_empty(), "a complete set must report nothing missing");
    assert!(gamepad_natives_ready(), "a complete set must arm the path");
}

/// Re-run this test binary as a child with `vars` set, and return its stderr.
fn poll_in_child(vars: &[(&str, &str)]) -> String {
    let exe = std::env::current_exe().expect("test binary path");
    let mut cmd = Command::new(exe);
    // Run only the hook, and let its output through: libtest swallows stderr
    // unless told not to, and the announce this reads is an `eprintln!`.
    cmd.args(["--exact", "poll_child_hook", "--nocapture", "--test-threads", "1"]);
    cmd.env("CORDIAL_GAMEPAD_POLL_CHILD", "1");
    // Cleared rather than assumed absent: the developer's own `CORDIAL_GAMEPAD`
    // would otherwise decide the result.
    cmd.env_remove("CORDIAL_GAMEPAD");
    cmd.env_remove("CORDIAL_LOG");
    cmd.env_remove("CORDIAL_GAMEPAD_PROBE");
    cmd.env_remove("CORDIAL_GAMEPAD_TYPE");
    for (k, v) in vars {
        cmd.env(k, v);
    }
    let out = cmd.output().expect("re-run self");
    String::from_utf8_lossy(&out.stderr).into_owned()
}

/// Gamepad support runs unless switched off, and `CORDIAL_GAMEPAD=0` must work:
/// it is the way out for a user with a misbehaving pad. The control is the same
/// child with the switch set to 0.
#[test]
fn the_host_poll_runs_unless_switched_off() {
    const ANNOUNCE: &str = "announcing a synthetic pad";

    let on = poll_in_child(&[("CORDIAL_GAMEPAD_PROBE", "1")]);
    assert!(
        on.contains(ANNOUNCE),
        "the probe did not run with CORDIAL_GAMEPAD unset; on-by-default is not \
         holding.\nstderr: {on}"
    );

    let off = poll_in_child(&[("CORDIAL_GAMEPAD", "0"), ("CORDIAL_GAMEPAD_PROBE", "1")]);
    assert!(
        !off.contains(ANNOUNCE),
        "the probe still announced with CORDIAL_GAMEPAD=0, so the off switch does \
         not work and the arm above proves nothing.\nstderr: {off}"
    );

    for v in ["0", ""] {
        let unasked = poll_in_child(&[("CORDIAL_GAMEPAD_PROBE", v)]);
        assert!(!unasked.contains(ANNOUNCE), "CORDIAL_GAMEPAD_PROBE={v:?} turned the probe on.\nstderr: {unasked}");
    }
}

/// `CORDIAL_GAMEPAD_TYPE` must reach the announce. Only PlayStation's
/// `gamepadType` is established, and sweeping this is how to find the others; if
/// it stops being read the sweep measures one value N times.
#[test]
fn the_type_argument_reaches_the_announce() {
    let out = poll_in_child(&[("CORDIAL_GAMEPAD", "1"), ("CORDIAL_GAMEPAD_PROBE", "1"), ("CORDIAL_GAMEPAD_TYPE", "7")]);
    assert!(
        out.contains("gamepadType=7"),
        "CORDIAL_GAMEPAD_TYPE=7 did not reach the announce, so the ordinal sweep \
         would compare a value against itself.\nstderr: {out}"
    );
}

/// The child half of [`poll_in_child`], a no-op in an ordinary run. Not
/// `#[ignore]`d, since `--exact` still skips ignored tests.
#[test]
fn poll_child_hook() {
    if std::env::var_os("CORDIAL_GAMEPAD_POLL_CHILD").is_none() {
        return;
    }
    // What `cordial-run` does first; without it every line below is dropped.
    cordial_log::init(false);
    // `poll()` returns before the probe unless the gate is armed, so arm it.
    //
    // The pointers are fake. That is safe only because each C++ shim asks
    // `cordial::process_env()` for a JavaVM and returns -1 without one *before*
    // it calls the pointer. Reorder that and this becomes a call to address 1.
    cordial_runtime::android::input::set_gamepad_natives(fake(1), fake(2), fake(3), fake(4), fake(5), fake(6));
    cordial_runtime::android::gamepad::poll();
}
