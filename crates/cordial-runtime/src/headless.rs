//! `--headless`: run the client inside a nested compositor, so a test run never
//! appears on the developer's screen.
//!
//! **The compositor has to be the parent process, so this re-execs** under `cage
//! --backend headless` before GTK connects to anything. That relies on Cordial
//! checking seat capabilities first, since the headless seat has no pointer.
//! **Do not add an Xvfb fallback**: Vulkan presents nothing there, and `mutter
//! --headless` dies when the engine presents.

use std::ffi::OsString;

/// Set on the child so the re-exec happens once.
pub const MARKER: &str = "CORDIAL_HEADLESS_CHILD";

/// The compositor, the one measured working.
pub const COMPOSITOR: &str = "cage";

/// The argv for the nested run, or `None` without `--headless`. Pure, for tests.
pub fn nested_argv(argv: &[OsString]) -> Option<Vec<OsString>> {
    let wanted = argv.iter().skip(1).any(|a| a == "--headless");
    if !wanted {
        return None;
    }
    let exe = std::env::current_exe().ok().map(OsString::from).unwrap_or_else(|| argv[0].clone());

    let mut out: Vec<OsString> = vec![COMPOSITOR.into(), "--".into(), exe];
    // Every argument except the flag itself. `--headless` takes no value, so
    // there is nothing after it to drop with it.
    out.extend(argv.iter().skip(1).filter(|a| *a != "--headless").cloned());
    Some(out)
}

/// The environment the nested compositor needs. `WAYLAND_DISPLAY` and `DISPLAY`
/// are cleared, or cage nests into the running session and shows up on screen.
pub fn nested_env() -> Vec<(&'static str, Option<&'static str>)> {
    vec![
        ("WLR_BACKENDS", Some("headless")),
        // No libinput behind a headless backend, and asking for devices that
        // cannot exist logs an error on every run.
        ("WLR_LIBINPUT_NO_DEVICES", Some("1")),
        ("WAYLAND_DISPLAY", None),
        ("DISPLAY", None),
        (MARKER, Some("1")),
    ]
}

/// Whether this process is already the nested child.
pub fn is_child() -> bool {
    std::env::var_os(MARKER).is_some()
}

/// Re-exec under a nested compositor; returns only on failure. **No fallback to a
/// visible window**: that would report success at what was not done.
pub fn exec_nested() -> Result<std::convert::Infallible, String> {
    use std::os::unix::process::CommandExt;

    let argv: Vec<OsString> = std::env::args_os().collect();
    let nested = nested_argv(&argv).ok_or_else(|| "--headless was not requested".to_string())?;

    if which(COMPOSITOR).is_none() {
        return Err(format!(
            "--headless needs `{COMPOSITOR}`, which is not on PATH.\n\
             It is a nested Wayland compositor; install it with your package manager, or in \
             the toolbox this project builds in. Xvfb is not a substitute -- Mesa reports no \
             DRI3 support and nothing is ever presented -- and neither is `mutter --headless`, \
             which dies as soon as the engine starts presenting."
        ));
    }

    let mut cmd = std::process::Command::new(&nested[0]);
    cmd.args(&nested[1..]);
    for (k, v) in nested_env() {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
    // Said before the handover, because after it this process is gone and any
    // explanation with it.
    tracing::info!(
        target: "display",
        "running under `{COMPOSITOR}` with WLR_BACKENDS=headless; no window will \
         appear on this session."
    );
    if std::env::var_os("CORDIAL_DEV_CONTROL").is_none() {
        // Not turned on automatically. A socket appearing because of a flag
        // about windows would be a surprise, and this project would rather say
        // the thing than do it quietly.
        tracing::warn!(
            target: "display",
            "note: CORDIAL_DEV_CONTROL is not set, so there is no devctl socket and \
             nothing can see or drive this client -- headless, it has no window either. Set \
             CORDIAL_DEV_CONTROL=1 to attach the MCP."
        );
    }
    Err(format!("could not exec `{COMPOSITOR}`: {}", cmd.exec()))
}

/// First match for `name` on `PATH`.
fn which(name: &str) -> Option<std::path::PathBuf> {
    std::env::var_os("PATH").and_then(|paths| {
        std::env::split_paths(&paths)
            .map(|d| d.join(name))
            .find(|p| std::fs::metadata(p).map(|m| m.is_file()).unwrap_or(false))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn argv(parts: &[&str]) -> Vec<OsString> {
        parts.iter().map(OsString::from).collect()
    }

    #[test]
    fn without_the_flag_nothing_is_rewritten() {
        assert!(nested_argv(&argv(&["cordial-run", "--run", "30"])).is_none());
    }

    #[test]
    fn the_flag_is_removed_and_every_other_argument_survives_in_order() {
        // Order matters more than it looks: `--profile` latches the active
        // profile directory on first use, and an argument list quietly
        // reordered here would be a session written to the wrong place.
        let out =
            nested_argv(&argv(&["cordial-run", "--headless", "--profile", "agent", "--run", "30", "--game-activity"]))
                .expect("the flag was present");
        let tail: Vec<_> = out.iter().skip(3).map(|s| s.to_string_lossy().into_owned()).collect();
        assert_eq!(tail, ["--profile", "agent", "--run", "30", "--game-activity"]);
        assert_eq!(out[0], OsString::from(COMPOSITOR));
        assert_eq!(out[1], OsString::from("--"));
    }

    #[test]
    fn the_flag_is_not_matched_inside_a_value() {
        // `--profile --headless` is a daft profile name and also a legal one,
        // and a filter written with `contains` would eat it.
        let out = nested_argv(&argv(&["cordial-run", "--headless", "--profile", "not--headless"]))
            .expect("the flag was present");
        let tail: Vec<_> = out.iter().skip(3).map(|s| s.to_string_lossy().into_owned()).collect();
        assert_eq!(tail, ["--profile", "not--headless"]);
    }

    #[test]
    fn the_real_display_is_cleared_rather_than_inherited() {
        // The one that decides whether this is a nested compositor or a second
        // window on somebody's desk.
        let env = nested_env();
        assert_eq!(env.iter().find(|(k, _)| *k == "WAYLAND_DISPLAY").unwrap().1, None);
        assert_eq!(env.iter().find(|(k, _)| *k == "DISPLAY").unwrap().1, None);
        assert_eq!(env.iter().find(|(k, _)| *k == "WLR_BACKENDS").unwrap().1, Some("headless"));
    }

    #[test]
    fn the_child_is_marked_so_the_re_exec_happens_once() {
        assert_eq!(nested_env().iter().find(|(k, _)| *k == MARKER).unwrap().1, Some("1"));
    }
}
