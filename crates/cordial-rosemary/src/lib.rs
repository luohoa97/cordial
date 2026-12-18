//! Cordial (rosemary): the runtime that plays Roblox's macOS client through
//! [Rosemary](https://github.com/microlift/rosemary) (ADR-066).
//!
//! Rosemary is somebody else's program, GPL-3.0-only, and it is launched here,
//! never linked or copied: this crate builds a command line and supervises the
//! process, which is the arrangement ADR-050 allowed for "another runtime the
//! user already has". Everything that talks to the launcher is
//! `cordial-runtime-core`, the same server the Android runtime uses.
//!
//! **What it does not do yet, and says so.** It does not download Roblox's
//! macOS client, build a Rosemary prefix, or verify the client's code
//! signature, so it is given an `.app` that is already there and refuses to
//! start without one. Every setting is declared `unsupported`. Join and leave
//! events come from the client's output (`events`, INFERRED, unmeasured), and
//! no other event is
//! published. A runtime that claimed
//! otherwise would be the stub that lies (AGENTS.md).

pub mod events;

use cordial_protocol::msg::{ClientIdent, RuntimeIdent};
use cordial_protocol::settings::{Applies, Update};
use serde_json::Value;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

/// The manifest's `id`. The launcher trusts this one, never the handshake's.
pub const RUNTIME_ID: &str = "io.github.luohoa97.cordial.rosemary";

/// Overrides where the Rosemary executable is looked for.
pub const ROSEMARY_ENV: &str = "CORDIAL_ROSEMARY";

/// What the launcher asks of this process, and the one thing it can do about
/// it: set a flag the supervising loop reads.
#[derive(Default)]
pub struct Rosemary {
    stop: AtomicBool,
}

impl Rosemary {
    pub fn stop_requested(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }
}

impl cordial_runtime_core::Backend for Rosemary {
    fn apply(&self, update: &Update) -> Option<String> {
        // Not in `declared`, so a well-behaved launcher never sends one; if one
        // arrives it is reported as not applied rather than quietly accepted.
        Some(format!("{} is not supported by this runtime", update.key()))
    }

    fn current(&self) -> BTreeMap<String, Value> {
        BTreeMap::new()
    }

    fn declared(&self) -> BTreeMap<String, Applies> {
        cordial_protocol::settings::KEYS.iter().map(|k| (k.to_string(), Applies::Unsupported)).collect()
    }

    fn stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    fn client(&self) -> ClientIdent {
        ClientIdent { name: "Roblox".into(), version: "unknown".into(), build: format!("macos-{}", std::env::consts::ARCH) }
    }

    fn runtime(&self) -> RuntimeIdent {
        RuntimeIdent { id: RUNTIME_ID.into(), version: env!("CARGO_PKG_VERSION").into() }
    }
}

/// Where the Rosemary executable is: `CORDIAL_ROSEMARY`, then `rosemary` on
/// `PATH`. `path` is the value of `PATH`, passed in so the lookup can be tested.
pub fn find_rosemary(explicit: Option<&Path>, path: Option<&OsString>) -> Option<PathBuf> {
    if let Some(p) = explicit.filter(|p| !p.as_os_str().is_empty()) {
        return p.is_file().then(|| p.to_path_buf());
    }
    std::env::split_paths(path?).map(|d| d.join("rosemary")).find(|c| c.is_file())
}

/// The arguments for one run: `rosemary run <bundle> [<link>]`.
///
/// The link is appended after the bundle the way Roblox's own installer hands
/// it to the Player, as its first argument. **INFERRED**: Rosemary's source was
/// not readable from the machine this was written on, so that it forwards
/// arguments past the bundle to the client is not confirmed, and neither is that
/// the Player acts on one. `None` unless the launcher had a link to deliver.
pub fn run_arguments(app: &Path, join_url: Option<&str>) -> Vec<OsString> {
    let mut args: Vec<OsString> = vec!["run".into(), app.into()];
    args.extend(join_url.map(OsString::from));
    args
}

/// Whether `url` is something this runtime will hand to the client. The shell
/// has already validated the link; this is the second wall, because the string
/// lands in an argv and a value starting with `-` would be read as an option by
/// whatever parses it. Only the two schemes Roblox registers are accepted, and
/// no whitespace or control characters.
pub fn acceptable_join_url(url: &str) -> bool {
    (url.starts_with("roblox-player:") || url.starts_with("roblox://"))
        && !url.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// The environment Rosemary is given: the prefix, and the instruction to fetch
/// a missing Darwin base itself.
///
/// Left at its default, a prefix without a base opens Rosemary's own "Download
/// the Darwin base system?" dialog on first Play, which looks like a fault in a
/// launcher that already asked to play. `download` makes it fetch silently, once;
/// the base is cached and shared. A user's own `ROSEMARY_PREFIX_SETUP` still wins
/// (`fail` is the offline setting). Cordial showing its own progress and checking
/// the hash is not built yet. Stud sets a dozen more variables for its own window
/// and settings; none is assumed.
pub fn run_environment(prefix: &Path) -> Vec<(&'static str, OsString)> {
    let mut env = vec![("ROSEMARY_PREFIX", OsString::from(prefix))];
    if std::env::var_os("ROSEMARY_PREFIX_SETUP").is_none() {
        env.push(("ROSEMARY_PREFIX_SETUP", "download".into()));
    }
    env
}

/// Processes of this user whose environment names `prefix` as their Rosemary
/// prefix: the client, and the `rosemary server` it starts, which is not a
/// child and outlives it. Found by the variable Cordial itself set, so nothing
/// depends on a process name, and another Rosemary on another prefix is left
/// alone. This crate has no unsafe code (ADR-036), so a subreaper is not an
/// option; `/proc` is.
pub fn stragglers(prefix: &Path) -> Vec<u32> {
    let want = format!("ROSEMARY_PREFIX={}", prefix.display());
    let me = std::process::id();
    let Ok(dir) = std::fs::read_dir("/proc") else { return Vec::new() };
    dir.flatten()
        .filter_map(|e| e.file_name().to_string_lossy().parse::<u32>().ok())
        .filter(|pid| *pid != me)
        .filter(|pid| {
            std::fs::read(format!("/proc/{pid}/environ"))
                .map(|raw| raw.split(|b| *b == 0).any(|entry| entry == want.as_bytes()))
                .unwrap_or(false)
        })
        .collect()
}

/// End everything left on `prefix`: ask, wait a moment, then insist. Run when
/// the client has exited, because closing its window used to leave the server
/// running and holding the profile lock.
pub fn sweep(prefix: &Path) {
    let signal = |sig: &str, pids: &[u32]| {
        for pid in pids {
            let _ = std::process::Command::new("kill").arg(sig).arg(pid.to_string()).status();
        }
    };
    let found = stragglers(prefix);
    if found.is_empty() {
        return;
    }
    signal("-TERM", &found);
    for _ in 0..20 {
        std::thread::sleep(std::time::Duration::from_millis(100));
        if stragglers(prefix).is_empty() {
            return;
        }
    }
    signal("-KILL", &stragglers(prefix));
}

#[cfg(test)]
mod tests {
    use super::*;
    use cordial_protocol::conformance::{run_against_runtime, Link, RuntimeOpts};
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn every_setting_is_declared_unsupported_and_none_applies() {
        let r = Rosemary::default();
        use cordial_runtime_core::Backend;
        assert!(r.declared().values().all(|a| *a == Applies::Unsupported));
        assert_eq!(r.declared().len(), cordial_protocol::settings::KEYS.len());
        assert!(r.current().is_empty());
    }

    #[test]
    fn the_command_line_is_run_bundle_and_the_environment_names_the_prefix() {
        let args = run_arguments(Path::new("/x/RobloxPlayer.app"), None);
        assert_eq!(args, vec![OsString::from("run"), OsString::from("/x/RobloxPlayer.app")]);
        let env = run_environment(Path::new("/p"));
        assert_eq!(env[0], ("ROSEMARY_PREFIX", OsString::from("/p")));
        // Never the dialog: either the user chose a setup mode or it is `download`.
        assert!(std::env::var_os("ROSEMARY_PREFIX_SETUP").is_some() || env.contains(&("ROSEMARY_PREFIX_SETUP", "download".into())));
    }

    #[test]
    fn a_join_link_follows_the_bundle_and_only_a_roblox_link_is_accepted() {
        let url = "roblox-player:1+launchmode:play+placeId:1818";
        let args = run_arguments(Path::new("/x/RobloxPlayer.app"), Some(url));
        assert_eq!(args.len(), 3);
        assert_eq!(args[2], OsString::from(url));
        assert!(acceptable_join_url(url));
        assert!(acceptable_join_url("roblox://experiences/start?placeId=1"));
        for bad in ["--flag", "https://example.com", "roblox-player:1 --x", "roblox-player:1\n", ""] {
            assert!(!acceptable_join_url(bad), "{bad:?}");
        }
    }

    #[test]
    fn rosemary_is_found_on_path_or_by_override_and_not_otherwise() {
        let dir = std::env::temp_dir().join(format!("cordial-rose-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("rosemary");
        std::fs::write(&exe, b"").unwrap();
        assert_eq!(find_rosemary(None, Some(&dir.clone().into_os_string())), Some(exe.clone()));
        assert_eq!(find_rosemary(Some(&exe), None), Some(exe.clone()));
        assert_eq!(find_rosemary(Some(&dir.join("missing")), Some(&dir.clone().into_os_string())), None);
        assert_eq!(find_rosemary(None, None), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_shipped_manifest_parses_and_names_this_runtime() {
        let m = cordial_protocol::manifest::Manifest::parse(include_str!("../../../packaging/runtimes/rosemary/runtime.json"))
            .expect("the manifest parses");
        assert_eq!(m.id, RUNTIME_ID);
        assert!(m.speaks());
        assert_eq!(m.version, env!("CARGO_PKG_VERSION"), "bump the manifest with the workspace version");
    }

    #[test]
    fn it_passes_the_conformance_harness_and_stop_reaches_the_flag() {
        let root = std::env::temp_dir().join(format!("cordial-rose-c-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let dir = root.join("runtime").join(cordial_protocol::socket::session_id());
        let backend = Arc::new(Rosemary::default());
        let _server = cordial_runtime_core::serve_in(&dir, backend.clone()).unwrap();
        let mut connect =
            || -> std::io::Result<Link> { Link::unix(cordial_protocol::socket::connect(&dir)?, Duration::from_secs(5)) };
        let opts = RuntimeOpts { manifest_id: Some(RUNTIME_ID.into()), test_stop: true, ..RuntimeOpts::default() };
        let report = run_against_runtime(&mut connect, &opts);
        assert!(report.ok(), "{report}");
        assert!(backend.stop_requested());
        let _ = std::fs::remove_dir_all(&root);
    }
}
