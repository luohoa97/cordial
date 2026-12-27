//! Per-profile network egress: whether an instance may start without a VPN
//! already up under it.
//!
//! A profile marked [`Mode::VpnRequired`] refuses to start unless the `check`
//! command in its `network.json` exits zero, from the launcher and from
//! `cordial-run` alike. Cordial names no tool, brings no tunnel up and does not
//! isolate one running profile's traffic from another's.
//!
//! Deliberately not an `http_proxy` setting: the engine's real-time game
//! transport (`RtcIoRna`) is not HTTP and would bypass it while the setting was
//! believed ([ADR-016](../../../docs/adr/ADR-016-per-profile-network-egress.md),
//! which also says why not a network namespace).
//!
//! `network.json` lives in the profile because egress is identity-scoped
//! (ADR-013). A profile without one is [`Mode::Default`], and so is `{}`, which
//! asks for nothing. One that is there and cannot be used refuses, since it may
//! be the one that asked for a VPN.

use serde::{Deserialize, Serialize};
use std::io::Write as _;
use std::os::unix::process::CommandExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

/// Whether an instance is allowed to start without a VPN already up under it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// No requirement — today's behaviour, and what every profile without a
    /// `network.json` gets.
    #[default]
    Default,
    /// Refuse to start unless the profile's own `check` command exits zero.
    VpnRequired,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct NetworkConfig {
    pub mode: Mode,
    /// The command that decides whether this profile's egress meets its
    /// requirement, as argv rather than a shell line, so there is nothing to
    /// quote or inject into (ADR-016). Only exit zero passes: a check that
    /// cannot run has established nothing, so it refuses.
    pub check: Vec<String>,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self { mode: Mode::Default, check: Vec::new() }
    }
}

/// This profile's network requirement file. `CORDIAL_NETWORK` overrides it, for
/// tests and side-by-side runs only, since it makes one file serve every profile
/// (ADR-013).
pub fn path_in(profile_dir: &Path) -> PathBuf {
    std::env::var_os("CORDIAL_NETWORK").map(PathBuf::from).unwrap_or_else(|| profile_dir.join("network.json"))
}

/// Read a profile's requirement. Only a missing file means there is none. One
/// that cannot be read, is not JSON, or has a key or a `mode` this does not know
/// is an error, or a damaged `vpn-required` file would launch unprotected.
pub fn load(profile_dir: &Path) -> Result<NetworkConfig, Refusal> {
    let path = path_in(profile_dir);
    let unusable = |why: String| Refusal::Unusable { path: path.clone(), why };
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        // A link to a file that has gone is there, and not missing.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && !path.is_symlink() => {
            return Ok(NetworkConfig::default());
        }
        Err(e) => return Err(unusable(e.to_string())),
    };
    serde_json::from_str(&text).map_err(|e| unusable(e.to_string()))
}

pub fn save(profile_dir: &Path, config: &NetworkConfig) -> std::io::Result<()> {
    std::fs::create_dir_all(profile_dir)?;
    let text = serde_json::to_string_pretty(config).expect("NetworkConfig always serialises");
    // Renamed into place, so an interrupted write cannot leave half a file.
    let path = path_in(profile_dir);
    let tmp = path.with_extension("json.tmp");
    let mut file = std::fs::File::create(&tmp)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    std::fs::rename(&tmp, &path)
}

/// Why an instance was refused. Typed so that a caller never has to match on the
/// rendered text.
#[derive(Debug)]
pub enum Refusal {
    /// `network.json` is there and cannot be used, so what it asked for is unknown.
    Unusable { path: PathBuf, why: String },
    /// `vpn-required` with no `check` configured. Refusing is the only honest
    /// answer: the profile asked for a guarantee and nothing was given that
    /// could establish it.
    NoCheck,
    /// The check could not be run at all -- not installed, not executable.
    CheckUnavailable { command: String, why: String },
    /// It ran and said no.
    CheckFailed { command: String, code: String, detail: String },
}

/// Starts each line quoted from a check. A VPN's status often names this
/// machine's own address, so the log redactor withholds what follows it.
pub const CHECK_OUTPUT: &str = "[vpn check] ";

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Refusal::Unusable { path, why } => write!(
                f,
                "this profile was not launched because {} cannot be used, and it may have \
                 required a VPN: {why}\nCorrect the file, or delete it if this profile needs \
                 no VPN.",
                path.display()
            ),
            Refusal::NoCheck => write!(
                f,
                "this profile is set to vpn-required (network.json) but has no \"check\" \
                 command, so nothing can establish whether the requirement is met. Add one: \
                 an argv array that exits zero when this machine's egress is what the profile \
                 needs, for example [\"my-vpn\", \"status\"]."
            ),
            Refusal::CheckUnavailable { command, why } => write!(
                f,
                "this profile requires a VPN (network.json: vpn-required) and its check \
                 command could not be run: {command}\n{why}"
            ),
            Refusal::CheckFailed { command, code, detail } => write!(
                f,
                "this profile requires a VPN (network.json: vpn-required) and its check said \
                 no. Bring the connection up, then launch again.\n{command} exited {code}\
                 {detail}"
            ),
        }
    }
}

/// The gate, called by both entry points (`launch.rs` in `cordial-shell`, and
/// `cordial-run`) so that neither can start an instance a `vpn-required` profile
/// asked not to run unprotected. [`Mode::Default`] runs nothing.
pub fn ensure_launchable(profile_dir: &Path) -> Result<(), Refusal> {
    let config = load(profile_dir)?;
    match config.mode {
        Mode::Default => Ok(()),
        Mode::VpnRequired => run_check(&config.check, LAUNCH_CHECK_LIMIT),
    }
}

/// Far longer than asking a VPN for its status takes. The launcher waits for
/// this on its main thread, so a check that hung froze the window for good.
const LAUNCH_CHECK_LIMIT: Duration = Duration::from_secs(30);

/// Run the configured check and turn its exit status into a verdict.
///
/// Split out so the three outcomes are testable with `true`, `false` and a
/// path that does not exist, without a VPN or a network.
fn run_check(argv: &[String], limit: Duration) -> Result<(), Refusal> {
    let Some((program, args)) = argv.split_first() else {
        return Err(Refusal::NoCheck);
    };
    let shown = argv.join(" ");
    let unavailable = |why: String| Refusal::CheckUnavailable { command: shown.clone(), why };
    // Its own group, so that giving up also stops whatever a script started and
    // left holding the pipes.
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).process_group(0);
    let mut child = command.spawn().map_err(|e| unavailable(e.to_string()))?;
    let started = Instant::now();
    let left = || limit.saturating_sub(started.elapsed());
    let stdout = child.stdout.take().map(read_aside);
    let stderr = child.stderr.take().map(read_aside);
    let streams = [stdout, stderr].map(|pipe| pipe.and_then(|pipe| pipe.recv_timeout(left()).ok()));
    // Not waited for until its output has ended, so that until then its number, and
    // its group's, is nobody else's.
    let mut status = None;
    while !streams.contains(&None) && status.is_none() && !left().is_zero() {
        status = child.try_wait().map_err(|e| unavailable(e.to_string()))?;
        if status.is_none() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    let Some(status) = status else {
        // SAFETY: only a signal is sent, to a group whose leader has not been waited for.
        unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
        let _ = child.wait();
        return Err(unavailable(format!("it gave no answer within {} seconds", limit.as_secs())));
    };
    if status.success() {
        return Ok(());
    }
    // Both streams, trimmed: a check that explains itself is worth quoting, and
    // one that says nothing should not produce a blank line pretending to be
    // output. Bounded, because this ends up in a dialog.
    let mut detail = String::new();
    for stream in streams.iter().flatten() {
        let text = String::from_utf8_lossy(stream);
        for line in text.trim().chars().take(600).collect::<String>().lines() {
            detail.push('\n');
            detail.push_str(CHECK_OUTPUT);
            detail.push_str(line);
        }
    }
    Err(Refusal::CheckFailed {
        command: shown,
        code: match status.code() {
            Some(c) => c.to_string(),
            None => "on a signal".to_string(),
        },
        detail,
    })
}

/// Read `pipe` to its end on a thread, so that neither pipe fills up while the other
/// is read.
fn read_aside(mut pipe: impl std::io::Read + Send + 'static) -> std::sync::mpsc::Receiver<Vec<u8>> {
    let (done, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = pipe.read_to_end(&mut bytes);
        let _ = done.send(bytes);
    });
    answer
}

/// Whether the check passes within `limit`, for a caller that has somebody waiting.
/// One that takes longer has not passed, and is killed with whatever it started.
///
/// A launch is given longer, and the check's own words: see [`ensure_launchable`].
pub fn passes_within(profile_dir: &Path, limit: Duration) -> bool {
    let Ok(config) = load(profile_dir) else { return false };
    if config.mode == Mode::Default {
        return true;
    }
    let Some((program, args)) = config.check.split_first() else { return false };
    let mut command = Command::new(program);
    command.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0);
    let Ok(mut child) = command.spawn() else { return false };
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if started.elapsed() < limit => std::thread::sleep(Duration::from_millis(20)),
            Ok(None) => break,
            Err(_) => return false,
        }
    }
    // SAFETY: only a signal is sent. The child has not been waited for, so the
    // number still names the group it was started in.
    unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGKILL) };
    let _ = child.wait();
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch;

    #[test]
    fn a_launch_check_that_hangs_is_given_up_on() {
        let _spawning = crate::spawning();
        let started = Instant::now();
        let argv = ["sleep", "5"].map(String::from);
        let err = run_check(&argv, Duration::from_millis(200)).expect_err("no answer is not a pass");
        assert!(matches!(err, Refusal::CheckUnavailable { .. }), "{err}");
        assert!(started.elapsed() < Duration::from_secs(3), "waited {:?}", started.elapsed());
    }

    #[test]
    fn a_profile_with_no_file_gets_the_default_and_is_always_launchable() {
        let dir = scratch("absent");
        assert_eq!(load(&dir).unwrap().mode, Mode::Default);
        assert!(ensure_launchable(&dir).is_ok(), "no requirement means no gate at all");
    }

    /// Refused at both gates, naming the file and what to do about it.
    fn assert_refused(dir: &Path, reason: &str) {
        let err = ensure_launchable(dir).expect_err("must not launch on a file that cannot be used").to_string();
        assert!(err.contains(&path_in(dir).display().to_string()), "{err}");
        assert!(err.contains(reason), "{err}");
        assert!(err.contains("delete it"), "{err}");
        assert!(!passes_within(dir, Duration::from_secs(20)));
    }

    #[test]
    fn a_malformed_file_refuses() {
        let dir = scratch("malformed");
        std::fs::write(path_in(&dir), "{not json").unwrap();
        assert_refused(&dir, "line 1");
    }

    #[test]
    fn a_file_that_cannot_be_read_refuses() {
        let dir = scratch("unreadable");
        std::fs::create_dir_all(path_in(&dir)).unwrap();
        assert_refused(&dir, "directory");

        let dir = scratch("dangling");
        std::os::unix::fs::symlink(dir.join("gone.json"), path_in(&dir)).unwrap();
        assert_refused(&dir, "No such file");
    }

    #[test]
    fn a_save_replaces_the_file_rather_than_writing_into_it() {
        let dir = scratch("atomic-save");
        std::fs::write(path_in(&dir), "old").unwrap();
        std::fs::hard_link(path_in(&dir), dir.join("same-file")).unwrap();
        save(&dir, &NetworkConfig::default()).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("same-file")).unwrap(), "old");
        assert_eq!(load(&dir).unwrap().mode, Mode::Default);
    }

    #[test]
    fn a_saved_requirement_round_trips() {
        let dir = scratch("roundtrip");
        save(&dir, &NetworkConfig { mode: Mode::VpnRequired, check: Vec::new() }).unwrap();
        assert_eq!(load(&dir).unwrap().mode, Mode::VpnRequired);
    }

    #[test]
    fn an_unknown_mode_refuses() {
        // A typo, or a newer version's mode. Neither is "no requirement".
        let dir = scratch("unknown-mode");
        std::fs::write(path_in(&dir), r#"{"mode":"vpn_required"}"#).unwrap();
        assert_refused(&dir, "unknown variant");
    }

    #[test]
    fn an_unknown_key_refuses() {
        // `mode` misspelt is otherwise a file with no mode in it.
        let dir = scratch("unknown-key");
        std::fs::write(path_in(&dir), r#"{"mdoe":"vpn-required"}"#).unwrap();
        assert_refused(&dir, "unknown field `mdoe`");
    }

    #[test]
    fn an_empty_object_asks_for_nothing() {
        let dir = scratch("empty-object");
        std::fs::write(path_in(&dir), "{}").unwrap();
        assert_eq!(load(&dir).unwrap().mode, Mode::Default);
    }

    #[test]
    fn one_profiles_requirement_is_not_anothers() {
        let root = scratch("isolation");
        let a = root.join("alt");
        let b = root.join("main");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        save(&a, &NetworkConfig { mode: Mode::VpnRequired, check: Vec::new() }).unwrap();
        assert_eq!(load(&a).unwrap().mode, Mode::VpnRequired);
        assert_eq!(load(&b).unwrap().mode, Mode::Default, "a neighbouring profile must not inherit this");
    }

    /// A profile that asked for a guarantee and gave nothing to establish it
    /// must refuse, not shrug.
    #[test]
    fn vpn_required_with_no_check_refuses_and_says_what_to_add() {
        let dir = scratch("no-check");
        save(&dir, &NetworkConfig { mode: Mode::VpnRequired, check: Vec::new() }).unwrap();
        let err = ensure_launchable(&dir).expect_err("must refuse rather than launch unguarded");
        assert!(matches!(err, Refusal::NoCheck), "{err}");
        assert!(err.to_string().contains("vpn-required"), "{err}");
        assert!(err.to_string().contains("check"), "{err}");
    }

    /// Exit zero is the whole contract, so `true` is a passing check.
    #[test]
    fn a_check_that_exits_zero_lets_the_profile_launch() {
        let _spawning = crate::spawning();
        let dir = scratch("check-ok");
        save(&dir, &NetworkConfig { mode: Mode::VpnRequired, check: vec!["true".into()] }).unwrap();
        assert!(ensure_launchable(&dir).is_ok());
    }

    /// And anything else refuses. `false` says nothing, which is also the case
    /// where the message must not contain a stray blank line pretending to be
    /// output.
    #[test]
    fn a_check_that_fails_refuses_and_quotes_what_it_said() {
        let _spawning = crate::spawning();
        let dir = scratch("check-no");
        save(&dir, &NetworkConfig { mode: Mode::VpnRequired, check: vec!["false".into()] }).unwrap();
        let err = ensure_launchable(&dir).expect_err("a failing check must refuse");
        assert!(matches!(err, Refusal::CheckFailed { .. }), "{err}");
        assert!(err.to_string().contains("exited 1"), "{err}");

        let dir = scratch("check-talks");
        save(
            &dir,
            &NetworkConfig {
                mode: Mode::VpnRequired,
                check: vec!["sh".into(), "-c".into(), "echo tunnel is down; echo at home; exit 3".into()],
            },
        )
        .unwrap();
        let err = ensure_launchable(&dir).expect_err("a failing check must refuse");
        assert!(err.to_string().ends_with("\n[vpn check] tunnel is down\n[vpn check] at home"), "{err}");
        assert!(err.to_string().contains("exited 3"), "{err}");
    }

    /// **A check that cannot run is a refusal, not a pass.** It has
    /// established nothing, and reading "I could not tell" as "yes" would be a
    /// stub that lies about the one thing this mode exists to guarantee.
    #[test]
    fn a_check_that_cannot_be_run_refuses_rather_than_assuming_the_best() {
        let _spawning = crate::spawning();
        let dir = scratch("check-missing");
        save(
            &dir,
            &NetworkConfig {
                mode: Mode::VpnRequired,
                check: vec!["/nonexistent/definitely-not-here/vpn-check".into()],
            },
        )
        .unwrap();
        let err = ensure_launchable(&dir).expect_err("an unrunnable check must refuse");
        assert!(matches!(err, Refusal::CheckUnavailable { .. }), "{err}");
    }

    #[test]
    fn a_check_with_a_limit_passes_only_by_exiting_zero_in_time() {
        let _spawning = crate::spawning();
        let dir = scratch("limit");
        assert!(passes_within(&dir, Duration::ZERO), "no requirement means no check");
        let passes = |check: &[&str], limit| {
            let check = check.iter().map(|arg| arg.to_string()).collect();
            save(&dir, &NetworkConfig { mode: Mode::VpnRequired, check }).unwrap();
            passes_within(&dir, limit)
        };
        let long = Duration::from_secs(20);
        assert!(passes(&["true"], long));
        assert!(!passes(&["false"], long));
        assert!(!passes(&[], long));
        assert!(!passes(&["/nonexistent/definitely-not-here/vpn-check"], long));
        let started = Instant::now();
        assert!(!passes(&["sleep", "30"], Duration::from_millis(50)));
        assert!(started.elapsed() < long);
    }

    /// The default mode spawns nothing at all, even with a check configured --
    /// a profile that asked for no guarantee should pay no cost.
    #[test]
    fn the_default_mode_never_runs_the_check() {
        let dir = scratch("default-mode");
        save(
            &dir,
            &NetworkConfig { mode: Mode::Default, check: vec!["/nonexistent/definitely-not-here/vpn-check".into()] },
        )
        .unwrap();
        assert!(ensure_launchable(&dir).is_ok());
    }
}
