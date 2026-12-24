//! Per-profile network egress: whether an instance may start at all without a
//! VPN already up underneath it.
//!
//! A profile marked [`Mode::VpnRequired`] refuses to start unless the check
//! command in its own `network.json` exits zero, from both entry points (the
//! launcher and `cordial-run` by hand). Cordial names no tool and ships no
//! default. It does not bring a tunnel up, and does not isolate a running
//! profile's traffic from another profile's.
//!
//! It is deliberately not an `http_proxy` setting: the engine's real-time game
//! transport (`RtcIoRna`) is not HTTP and would still leave by the ordinary
//! route, so the setting would be believed and not work. A network namespace
//! would be airtight but needs `CAP_NET_ADMIN` and cannot hold a
//! NetworkManager tunnel. Both are argued in
//! [ADR-016](../../../docs/adr/ADR-016-per-profile-network-egress.md).
//!
//! `network.json` lives in the profile because egress is identity-scoped
//! (ADR-013). A profile without one is [`Mode::Default`].

use serde::{Deserialize, Serialize};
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
#[serde(default)]
pub struct NetworkConfig {
    pub mode: Mode,
    /// The command that decides whether this profile's egress is what it
    /// requires. Argv, not a shell line: no quoting rules to get wrong and no
    /// shell to inject into. Cordial only runs it and reads the exit status
    /// (ADR-016).
    ///
    /// Exit zero means the requirement is met. Anything else, including the
    /// command not existing, means it is not, and the profile refuses to launch:
    /// a check that cannot run has not established anything.
    pub check: Vec<String>,
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self { mode: Mode::Default, check: Vec::new() }
    }
}

/// This profile's network requirement file.
///
/// `CORDIAL_NETWORK` overrides it outright, the same override shape as
/// `CORDIAL_FLAGS` and `CORDIAL_PLUGIN_GRANTS` — a development switch for
/// tests and side-by-side runs, not a supported per-profile arrangement,
/// because it makes one file serve every profile, which is the thing ADR-013
/// keeps ending.
pub fn path_in(profile_dir: &Path) -> PathBuf {
    std::env::var_os("CORDIAL_NETWORK").map(PathBuf::from).unwrap_or_else(|| profile_dir.join("network.json"))
}

/// Read a profile's requirement, or the default if there is none to read.
///
/// Same default-on-anything-wrong shape as `shell_config::load` and
/// `cordial_plugins::grants`: a missing file is the ordinary case (nobody has
/// asked for this yet), and a malformed one is far more likely to be an
/// interrupted write than an attack, so both fall back to
/// [`Mode::Default`] rather than refusing to start. An unrecognised `mode`
/// string — most likely a config from a version of this file with a mode
/// this build does not know — does the same, and says why, rather than
/// silently taking whichever variant `serde` happened to default to.
pub fn load(profile_dir: &Path) -> NetworkConfig {
    let path = path_in(profile_dir);
    let Ok(text) = std::fs::read_to_string(&path) else {
        return NetworkConfig::default();
    };
    match serde_json::from_str(&text) {
        Ok(config) => config,
        Err(e) => {
            tracing::warn!(target: "settings", "{} is not usable ({e}); treating as no requirement", path.display());
            NetworkConfig::default()
        }
    }
}

pub fn save(profile_dir: &Path, config: &NetworkConfig) -> std::io::Result<()> {
    std::fs::create_dir_all(profile_dir)?;
    let text = serde_json::to_string_pretty(config).expect("NetworkConfig always serialises");
    std::fs::write(path_in(profile_dir), text)
}

/// Why an instance was refused. Two variants because the caller has to give a
/// different answer to each: one names something to install, the other names
/// something to do first, and matching on rendered text is how that
/// distinction rots later.
#[derive(Debug)]
pub enum Refusal {
    /// `vpn-required` with no `check` configured. Refusing is the only honest
    /// answer: the profile asked for a guarantee and nothing was given that
    /// could establish it.
    NoCheck,
    /// The check could not be run at all -- not installed, not executable.
    CheckUnavailable { command: String, why: String },
    /// It ran and said no.
    CheckFailed { command: String, code: String, detail: String },
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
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

/// The gate. Called from both of Cordial's entry points — see `launch.rs` in
/// `cordial-shell` and `cordial-run`'s own `main` — so that neither can start an
/// instance a `vpn-required` profile asked not to run unprotected.
///
/// [`Mode::Default`] runs nothing at all: a profile that asked for no
/// guarantee pays no cost and spawns no process, which matters because most
/// profiles, and every profile that predates this feature, are in that state.
pub fn ensure_launchable(profile_dir: &Path) -> Result<(), Refusal> {
    let config = load(profile_dir);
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
    let child = command.spawn().map_err(|e| unavailable(e.to_string()))?;
    let group = -(child.id() as libc::pid_t);
    let (done, answer) = std::sync::mpsc::channel();
    std::thread::spawn(move || done.send(child.wait_with_output()));
    let output = match answer.recv_timeout(limit) {
        Ok(output) => output.map_err(|e| unavailable(e.to_string()))?,
        Err(_) => {
            // SAFETY: only a signal is sent. No answer means the child or
            // something in its group still holds the number.
            unsafe { libc::kill(group, libc::SIGKILL) };
            return Err(unavailable(format!("it gave no answer within {} seconds", limit.as_secs())));
        }
    };
    if output.status.success() {
        return Ok(());
    }
    // Both streams, trimmed: a check that explains itself is worth quoting, and
    // one that says nothing should not produce a blank line pretending to be
    // output. Bounded, because this ends up in a dialog.
    let mut detail = String::new();
    for stream in [&output.stdout, &output.stderr] {
        let text = String::from_utf8_lossy(stream);
        let text = text.trim();
        if !text.is_empty() {
            detail.push('\n');
            detail.push_str(&text.chars().take(600).collect::<String>());
        }
    }
    Err(Refusal::CheckFailed {
        command: shown,
        code: match output.status.code() {
            Some(c) => c.to_string(),
            None => "on a signal".to_string(),
        },
        detail,
    })
}

/// Whether the check passes within `limit`, for a caller that has somebody waiting.
/// One that takes longer has not passed, and is killed with whatever it started.
///
/// A launch is given longer, and the check's own words: see [`ensure_launchable`].
pub fn passes_within(profile_dir: &Path, limit: Duration) -> bool {
    let config = load(profile_dir);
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
        assert_eq!(load(&dir).mode, Mode::Default);
        assert!(ensure_launchable(&dir).is_ok(), "no requirement means no gate at all");
    }

    #[test]
    fn a_malformed_file_falls_back_to_default_rather_than_refusing_to_start() {
        let dir = scratch("malformed");
        std::fs::write(path_in(&dir), "{not json").unwrap();
        assert_eq!(load(&dir).mode, Mode::Default);
    }

    #[test]
    fn a_saved_requirement_round_trips() {
        let dir = scratch("roundtrip");
        save(&dir, &NetworkConfig { mode: Mode::VpnRequired, check: Vec::new() }).unwrap();
        assert_eq!(load(&dir).mode, Mode::VpnRequired);
    }

    #[test]
    fn an_unknown_mode_string_falls_back_to_default_and_says_why() {
        // A config written by a future version of this file with a mode this
        // build has never heard of must not be read as some arbitrary
        // variant — falling back to Default and refusing nothing is the safe
        // direction to guess wrong in, unlike falling back to VpnRequired's
        // opposite would be.
        let dir = scratch("unknown-mode");
        std::fs::write(path_in(&dir), r#"{"mode":"some-future-mode"}"#).unwrap();
        assert_eq!(load(&dir).mode, Mode::Default);
    }

    #[test]
    fn one_profiles_requirement_is_not_anothers() {
        let root = scratch("isolation");
        let a = root.join("alt");
        let b = root.join("main");
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        save(&a, &NetworkConfig { mode: Mode::VpnRequired, check: Vec::new() }).unwrap();
        assert_eq!(load(&a).mode, Mode::VpnRequired);
        assert_eq!(load(&b).mode, Mode::Default, "a neighbouring profile must not inherit this");
    }

    /// A profile that asked for a guarantee and gave nothing that could
    /// establish it must refuse, not shrug. This is the case that replaced the
    /// hard-coded tool: previously "no VPN client installed" was the failure,
    /// and now "you did not say how to check" is.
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
                check: vec!["sh".into(), "-c".into(), "echo tunnel is down; exit 3".into()],
            },
        )
        .unwrap();
        let err = ensure_launchable(&dir).expect_err("a failing check must refuse");
        assert!(err.to_string().contains("tunnel is down"), "{err}");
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
