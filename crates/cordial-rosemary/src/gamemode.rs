//! Feral GameMode for Cordial (rosemary): the same D-Bus request the Android
//! runtime makes, sent through `gdbus` because this crate links no D-Bus and has
//! no unsafe code (ADR-036).
//!
//! It is a request, not a wrapper: a machine without gamemoded gets a refusal,
//! which is reported and not fatal. Registered is the `rosemary run` process;
//! whether gamemoded applies its tuning to that process's children is
//! **INFERRED**, unmeasured.

use std::process::Command;

const ARGS: [&str; 6] =
    ["call", "--session", "--dest=com.feralinteractive.GameMode", "--object-path=/com/feralinteractive/GameMode", "--method", ""];

/// Off only for the exact string `0`, which is how the launcher spells a refusal.
pub fn enabled(env: Option<&str>) -> bool {
    env != Some("0")
}

/// The `gdbus` arguments for `RegisterGame` or `UnregisterGame` of `pid`.
pub fn arguments(register: bool, pid: u32) -> Vec<String> {
    let method = if register { "RegisterGame" } else { "UnregisterGame" };
    let mut args: Vec<String> = ARGS.iter().map(|s| s.to_string()).collect();
    args[5] = format!("com.feralinteractive.GameMode.{method}");
    args.push(pid.to_string());
    args
}

/// gdbus prints `(0,)` when gamemoded accepted. `-1` is a pid it will not take.
pub fn accepted(stdout: &str) -> bool {
    stdout.trim() == "(0,)"
}

/// Ask gamemoded about `pid`. `Err` says why not, for the log line.
pub fn request(register: bool, pid: u32) -> Result<(), String> {
    let out = Command::new("gdbus").args(arguments(register, pid)).output().map_err(|e| format!("gdbus did not run: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    accepted(&text).then_some(()).ok_or_else(|| format!("gamemoded answered {}", text.trim()))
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
        let a = arguments(true, 42);
        assert!(a.contains(&"--dest=com.feralinteractive.GameMode".to_string()));
        assert!(a.contains(&"com.feralinteractive.GameMode.RegisterGame".to_string()));
        assert_eq!(a.last().unwrap(), "42");
        assert!(arguments(false, 1).contains(&"com.feralinteractive.GameMode.UnregisterGame".to_string()));
    }

    #[test]
    fn zero_is_acceptance_and_minus_one_is_not() {
        assert!(accepted("(0,)\n"));
        assert!(!accepted("(-1,)\n") && !accepted(""));
    }
}
