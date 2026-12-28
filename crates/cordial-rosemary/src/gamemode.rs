//! Feral GameMode for Cordial (rosemary), requested through `gdbus` because this
//! crate links no D-Bus and has no unsafe code (ADR-036). A refusal is reported,
//! not fatal. The `rosemary run` process is registered, which is the game itself;
//! what it starts later inherits the CPU limit.

use std::process::Command;

/// Off only for the exact string `0`, which is how the launcher spells a refusal.
pub fn enabled(env: Option<&str>) -> bool {
    env != Some("0")
}

/// The `gdbus` arguments for `RegisterGame` or `UnregisterGame` of `pid`. In a
/// Flatpak the pid is the sandbox's, which to gamemoded names some other process
/// on the host, so the request goes through the portal, which translates it.
pub fn arguments(register: bool, pid: u32, sandboxed: bool) -> Vec<String> {
    let method = if register { "RegisterGame" } else { "UnregisterGame" };
    let (dest, object, interface) = if sandboxed {
        ("org.freedesktop.portal.Desktop", "/org/freedesktop/portal/desktop", "org.freedesktop.portal.GameMode")
    } else {
        ("com.feralinteractive.GameMode", "/com/feralinteractive/GameMode", "com.feralinteractive.GameMode")
    };
    vec![
        "call".into(),
        "--session".into(),
        format!("--dest={dest}"),
        format!("--object-path={object}"),
        "--method".into(),
        format!("{interface}.{method}"),
        pid.to_string(),
    ]
}

/// gdbus prints `(0,)` when gamemoded accepted. `-1` is a pid it will not take.
pub fn accepted(stdout: &str) -> bool {
    stdout.trim() == "(0,)"
}

/// How this process reaches gamemoded, for the log.
fn route(sandboxed: bool) -> &'static str {
    if sandboxed {
        "the desktop portal"
    } else {
        "gamemoded directly"
    }
}

fn sandboxed() -> bool {
    std::path::Path::new("/.flatpak-info").exists()
}

fn call(register: bool, pid: u32) -> Result<(), String> {
    let out = Command::new("gdbus")
        .args(arguments(register, pid, sandboxed()))
        .output()
        .map_err(|e| format!("gdbus did not run: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    accepted(&text).then_some(()).ok_or_else(|| format!("gamemoded answered {}", text.trim()))
}

/// Register `pid`. `Ok` and `Err` both name the route. A refused portal is not
/// retried directly: gamemoded accepts the sandbox's pid and tunes whatever
/// process has that number on the host (ADR-071).
pub fn register(pid: u32) -> Result<&'static str, String> {
    let route = route(sandboxed());
    call(true, pid).map(|()| route).map_err(|e| format!("{route}: {e}"))
}

/// Give the registration back.
pub fn unregister(pid: u32) {
    let _ = call(false, pid);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_exact_zero_turns_it_off() {
        assert!(enabled(None) && enabled(Some("1")) && enabled(Some("")));
        assert!(!enabled(Some("0")));
    }

    #[test]
    fn the_call_names_the_service_method_and_pid() {
        let a = arguments(true, 42, false);
        assert!(a.contains(&"--dest=com.feralinteractive.GameMode".to_string()));
        assert!(a.contains(&"com.feralinteractive.GameMode.RegisterGame".to_string()));
        assert_eq!(a.last().unwrap(), "42");
        assert!(arguments(false, 1, false).contains(&"com.feralinteractive.GameMode.UnregisterGame".to_string()));
    }

    #[test]
    fn a_sandbox_only_ever_asks_the_portal_which_maps_the_pid() {
        let a = arguments(true, 7, true);
        assert!(!a.iter().any(|x| x.contains("feralinteractive")));
        assert!(a.contains(&"--dest=org.freedesktop.portal.Desktop".to_string()));
        assert!(a.contains(&"org.freedesktop.portal.GameMode.RegisterGame".to_string()));
    }

    #[test]
    fn zero_is_acceptance_and_minus_one_is_not() {
        assert!(accepted("(0,)\n"));
        assert!(!accepted("(-1,)\n") && !accepted(""));
    }
}
