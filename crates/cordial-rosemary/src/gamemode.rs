//! Feral GameMode for Cordial (rosemary): the same D-Bus request the Android
//! runtime makes, sent through `gdbus` because this crate links no D-Bus and has
//! no unsafe code (ADR-036).
//!
//! It is a request, not a wrapper: a machine without gamemoded gets a refusal,
//! which is reported and not fatal. Registered is the `rosemary run` process;
//! whether gamemoded applies its tuning to that process's children is
//! **INFERRED**, unmeasured.

use std::process::Command;

/// Off only for the exact string `0`, which is how the launcher spells a refusal.
pub fn enabled(env: Option<&str>) -> bool {
    env != Some("0")
}

/// The `gdbus` arguments for `RegisterGame` or `UnregisterGame` of `pid`.
///
/// Inside a Flatpak the pid is the sandbox's, which gamemoded on the host
/// refuses (`-1`, seen on a laptop bundle), so the request goes through the
/// desktop portal, which translates the pid. Outside one it asks gamemoded.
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

/// How a request reached gamemoded, so the unregister goes the same way and the
/// log says which one worked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    Portal,
    Direct,
}

impl Route {
    pub fn label(self) -> &'static str {
        match self {
            Route::Portal => "the desktop portal",
            Route::Direct => "gamemoded directly",
        }
    }
}

/// The routes to try for a register, in order. A sandbox tries the portal first
/// and falls back to a direct call: the portal can fail on its own terms (a
/// laptop run reported `PIDFD_GET_PID_NAMESPACE ioctl failed`), and the direct
/// call still works whenever the pid is the same one the host sees. A sandbox
/// cannot read the host's pid for itself, so no translation is attempted.
pub fn routes(sandboxed: bool) -> Vec<Route> {
    if sandboxed {
        vec![Route::Portal, Route::Direct]
    } else {
        vec![Route::Direct]
    }
}

fn call(route: Route, register: bool, pid: u32) -> Result<(), String> {
    let out = Command::new("gdbus")
        .args(arguments(register, pid, route == Route::Portal))
        .output()
        .map_err(|e| format!("gdbus did not run: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    accepted(&text).then_some(()).ok_or_else(|| format!("gamemoded answered {}", text.trim()))
}

/// Register `pid`, trying each route. `Ok` names the one that worked; `Err`
/// lists what each said.
pub fn register(pid: u32) -> Result<Route, String> {
    let mut why = Vec::new();
    for route in routes(std::path::Path::new("/.flatpak-info").exists()) {
        match call(route, true, pid) {
            Ok(()) => return Ok(route),
            Err(e) => why.push(format!("{}: {e}", route.label())),
        }
    }
    Err(why.join("; "))
}

/// Give the registration back through the route that took it.
pub fn unregister(route: Route, pid: u32) {
    let _ = call(route, false, pid);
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
    fn a_sandbox_tries_the_portal_then_gamemoded_and_a_host_only_gamemoded() {
        assert_eq!(routes(true), vec![Route::Portal, Route::Direct]);
        assert_eq!(routes(false), vec![Route::Direct]);
    }

    #[test]
    fn a_sandbox_goes_through_the_portal_which_maps_the_pid() {
        let a = arguments(true, 7, true);
        assert!(a.contains(&"--dest=org.freedesktop.portal.Desktop".to_string()));
        assert!(a.contains(&"org.freedesktop.portal.GameMode.RegisterGame".to_string()));
    }

    #[test]
    fn zero_is_acceptance_and_minus_one_is_not() {
        assert!(accepted("(0,)\n"));
        assert!(!accepted("(-1,)\n") && !accepted(""));
    }
}
