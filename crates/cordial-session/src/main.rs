//! `cordial-session --profile-dir <dir> [--runtime-id <id>] [--session-dir <dir>] [--exit-record <file>] -- <runtime> [args...]`
//!
//! Started detached by the launcher, one per game (ADR-070). Exits with the
//! runtime's exit code, or 128 plus the signal that ended it.

use std::path::PathBuf;
use std::time::Duration;

fn fail(code: i32, why: &str) -> ! {
    eprintln!("cordial-session: {why}");
    std::process::exit(code);
}

fn main() {
    // The plugin host and this crate log through `tracing`; without a subscriber
    // every one of their lines would be dropped.
    cordial_log::init(false);
    let mut profile: Option<PathBuf> = None;
    let mut expect_id = None;
    let mut exit_record = None;
    let mut outer_dir = None;
    let mut command = Vec::new();
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        if a == "--" {
            command.extend(args.by_ref());
            break;
        }
        let mut value = |name: &str| args.next().unwrap_or_else(|| fail(2, &format!("{name} needs a value")));
        match a.to_str() {
            Some("--profile-dir") => profile = Some(value("--profile-dir").into()),
            Some("--runtime-id") => expect_id = Some(value("--runtime-id").to_string_lossy().into_owned()),
            Some("--session-dir") => outer_dir = Some(PathBuf::from(value("--session-dir"))),
            Some("--exit-record") => exit_record = Some(PathBuf::from(value("--exit-record"))),
            _ => fail(2, &format!("unknown argument {a:?}")),
        }
    }
    let Some(profile) = profile else { fail(2, "--profile-dir is required") };
    if command.is_empty() {
        fail(2, "no runtime command: put it after `--`");
    }
    let cfg = cordial_session::Config {
        profile,
        plugin_root: cordial_plugins::manifest::plugin_root(),
        command,
        expect_id,
        exit_record,
        connect_within: Duration::from_secs(60),
        outer_dir,
    };
    match cordial_session::run(cfg) {
        // A game the launcher asked to stop ends cleanly even when it had to be
        // killed, or the launcher would show its crash page for a Quit.
        Ok(s) if s.stopped => std::process::exit(0),
        Ok(s) => std::process::exit(s.exit_code.or(s.signal.map(|signal| 128 + signal)).unwrap_or(1)),
        Err(e) => fail(5, &e.to_string()),
    }
}
