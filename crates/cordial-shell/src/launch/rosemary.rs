//! Starting Cordial (rosemary), the runtime that plays Roblox's macOS client.

use super::layers::apply_layers;
use super::{
    apply_detailed_log, apply_plugin_development, apply_session_settings, capture_output, in_own_group, next_game,
    pump, remember_client, session_dir, Instance,
};
use crate::shell_config;
use cordial_shell::profile::Claim;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// The manifest `id` the session must see in the runtime's handshake.
pub const ROSEMARY_RUNTIME_ID: &str = "io.github.luohoa97.cordial.rosemary";

/// What Play and the picker treat the stored runtime as: a Cordial (rosemary)
/// choice made where it cannot run (a config copied from an x86_64 machine)
/// means Cordial (android), without rewriting the saved choice.
pub fn effective_runtime(stored: Option<&str>) -> Option<&str> {
    match stored {
        Some("rosemary") if rosemary_unavailable_reason().is_some() => None,
        other => other,
    }
}

/// The runtime for Roblox's macOS client, a sibling of the shell like
/// [`super::loader_path`] and for the same reason.
pub fn rosemary_runtime_path() -> Result<PathBuf, String> {
    const NAME: &str = "cordial-rosemary";
    if let Ok(exe) = std::env::current_exe()
        && let Some(sibling) = exe.parent().map(|d| d.join(NAME))
        && sibling.is_file()
    {
        return Ok(sibling);
    }
    std::env::var_os("PATH")
        .and_then(|path| std::env::split_paths(&path).map(|d| d.join(NAME)).find(|c| c.is_file()))
        .ok_or_else(|| format!("{NAME} was not found next to the shell or on PATH"))
}

/// `cordial-session`, next to the shell or on `PATH`, the way
/// [`rosemary_runtime_path`] finds the runtime.
fn session_binary_path() -> Option<PathBuf> {
    const NAME: &str = "cordial-session";
    if let Some(sibling) = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.join(NAME)))
        && sibling.is_file()
    {
        return Some(sibling);
    }
    std::env::var_os("PATH").and_then(|path| std::env::split_paths(&path).map(|d| d.join(NAME)).find(|c| c.is_file()))
}

/// Why Cordial (rosemary) is greyed out: its runtime is here, but no release
/// has a Rosemary for this CPU and the user has none. Driven by the published
/// architectures, so it disappears once an aarch64 build ships.
pub fn rosemary_unavailable_reason() -> Option<String> {
    let arch = cordial_update::rosemary::unpublished_host()?;
    if rosemary_runtime_path().is_err() || cordial_update::rosemary::present_now().is_some() {
        return None;
    }
    let family = match arch {
        cordial_update::rosemary::Arch::Aarch64 => "ARM",
        cordial_update::rosemary::Arch::X86_64 => "x86-64",
    };
    Some(format!("Not available on {family} yet: there are no {} Rosemary builds.", arch.name()))
}

/// The `.app` to run for this profile: a hard-linked copy of the build with the
/// profile's FastFlags and asset overlay laid over it, or the build itself when
/// there is nothing to lay (ADR-071). If staging fails the unstaged build plays
/// without the flags.
fn stage_client_files(app: &Path, profile_dir: &Path) -> PathBuf {
    use cordial_plugins::{mac_stage, manifest};
    if std::env::var_os("CORDIAL_ROSEMARY_STAGE").is_some_and(|v| v == "0") {
        tracing::info!(target: "launch", "CORDIAL_ROSEMARY_STAGE=0, so FastFlags and asset overlays are not applied");
        return app.to_path_buf();
    }
    let flags = mac_stage::resolve_flags(profile_dir, &[manifest::system_plugin_root(), manifest::plugin_root()]);
    let stage_root = profile_dir.join("rosemary").join("stage");
    match mac_stage::stage(app, profile_dir, &stage_root, &flags, &mac_stage::overlay_root()) {
        Ok(s) => {
            if s.flags > 0 || s.overlaid > 0 {
                tracing::debug!(target: "launch", "staged {} FastFlag(s) and {} overlay file(s) for the macOS client", s.flags, s.overlaid);
            }
            if s.overlay_skipped > 0 {
                tracing::warn!(target: "launch", "{} overlay file(s) not under content/ were not applied", s.overlay_skipped);
            }
            s.app
        }
        Err(e) => {
            tracing::warn!(target: "launch", "could not stage FastFlags and overlays for the macOS client ({e}); playing the installed build without them");
            app.to_path_buf()
        }
    }
}

/// Whether Cordial (rosemary) can be started here: its runtime is installed and
/// there is a Rosemary to run, or Cordial can download one (ADR-068). A Rosemary
/// is the managed copy, one on `PATH`, or the file `CORDIAL_ROSEMARY` names.
pub fn rosemary_launchable() -> bool {
    rosemary_runtime_path().is_ok()
        && (cordial_update::rosemary::present_now().is_some() || cordial_update::rosemary::fetchable())
}

/// Leave `file` open in the process `command` starts, so that a lock on it lasts
/// as long as the game and not as long as the launcher. What
/// [`Claim::hand_to`] does for the profile's.
pub(super) fn hand_over(command: &mut Command, file: &std::fs::File) {
    use std::os::fd::AsRawFd;
    let fd = file.as_raw_fd();
    // SAFETY: `fcntl` is async-signal-safe, and `fd` is open in the child
    // because the caller keeps `file` until after `spawn`.
    unsafe {
        std::os::unix::process::CommandExt::pre_exec(command, move || {
            if libc::fcntl(fd, libc::F_SETFD, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
}

/// Start the macOS client at `app` through `cordial-rosemary` (ADR-066), holding
/// `claim`'s profile. As [`super::spawn`], but with no Android arguments and no live
/// settings, which the runtime declares unsupported.
///
/// `ROSEMARY_MENU=none` unless the user set it, or Rosemary draws the Mac menu bar in
/// the window. `ROSEMARY_DECORATIONS` is left alone: `server` makes Rosemary's libdecor
/// load GTK 3 beside WebKit's GTK 4, and the client dies in `libgtk-4` on opening a
/// web view.
pub fn spawn_rosemary(app: &Path, claim: Claim, join_url: Option<&str>) -> Result<Instance, String> {
    if let Err(refusal) = cordial_shell::network::ensure_launchable(claim.profile_dir()) {
        return Err(refusal.to_string());
    }
    let runtime = rosemary_runtime_path()?;
    let config = shell_config::load(&shell_config::path());
    let extras = crate::launch_wrapper::resolve(&config)?;
    let profile_dir = claim.profile_dir().to_path_buf();
    // Before staging, which reads the build too.
    let in_use = cordial_update::mac::install::hold_in_use(app)
        .map_err(|e| format!("Could not use the macOS build at {}: {e}", app.display()))?;
    if let Err(e) = cordial_update::mac::install::remove_updater(app) {
        tracing::warn!(target: "launch", "Roblox's own updater stays in {}: {e}", app.display());
    }
    let staged = stage_client_files(app, &profile_dir);
    let app = staged.as_path();

    let session = session_dir(&profile_dir);

    // Hand over the profile's saved sign-in only when the Rosemary prefix is
    // first made; once it exists, Rosemary keeps its own login (ADR-066). Only
    // the outcome is printed, never the value.
    match cordial_shell::rosemary_login::seed(&profile_dir, &cordial_shell::rosemary_login::prefix_for(&profile_dir)) {
        cordial_shell::rosemary_login::Seeded::Written => {
            tracing::debug!(target: "launch", "handed the profile's saved sign-in to the macOS client")
        }
        cordial_shell::rosemary_login::Seeded::Skipped(why) => {
            tracing::info!(target: "launch", "saved sign-in not handed to the macOS client: {why}")
        }
        // Said because it is not tried again once Rosemary has made the prefix.
        cordial_shell::rosemary_login::Seeded::NoSession => {
            tracing::info!(target: "launch", "no saved sign-in could be read for the macOS client's first start, so sign in inside it")
        }
        cordial_shell::rosemary_login::Seeded::ExistingPrefix => {}
    }

    let mut command = rosemary_command(&extras, &runtime, app, &profile_dir, session.as_ref(), join_url);
    if let Some(name) = profile_dir.file_name().and_then(|n| n.to_str()) {
        apply_layers(&mut command, &config, name);
    }
    apply_plugin_development(&mut command, &config);
    apply_session_settings(&mut command, &config);
    if std::env::var_os("ROSEMARY_MENU").is_none() {
        command.env("ROSEMARY_MENU", "none");
    }
    // The client's NSStatusItem ("RobloxMenuBar") would otherwise show up as a
    // tray icon, which the Android client has no equivalent of.
    if std::env::var_os("ROSEMARY_TRAY").is_none() {
        command.env("ROSEMARY_TRAY", "none");
    }
    let detached_log = rosemary_output(&mut command, session.as_ref());
    // Last, so a user's `ROSEMARY_MENU=...` beats the defaults above.
    apply_detailed_log(&mut command);
    cordial_shell::gtk_renderer::keep_from_game(&mut command);
    extras.apply_env(&mut command);
    claim.hand_to(&mut command);
    hand_over(&mut command, &in_use);
    if detached_log.is_none() {
        in_own_group(&mut command);
    }

    let join = join_url.map(crate::deep_link::quotable).unwrap_or_default();
    let command_line = format!(
        "{}{} --app {} --profile-dir {}{join}",
        extras.prefix(),
        runtime.display(),
        app.display(),
        profile_dir.display()
    );
    let mut child =
        command.spawn().map_err(|e| format!("Could not start {}: {e}\n\n{command_line}", runtime.display()))?;
    remember_client(&child, detached_log.is_none());

    let game = next_game();
    let tail = capture_output(&mut child, game, &command_line);
    if let Some(path) = &detached_log
        && let Ok(file) = std::fs::File::open(path)
    {
        pump(FollowFile { file, pid: child.id() }, tail.clone(), game, false);
    }
    drop(claim);

    Ok(Instance { child, command_line, tail, session, launched_with: Vec::new() })
}

/// The command that starts the macOS client, through the session when there is one.
fn rosemary_command(
    extras: &crate::launch_wrapper::Extras,
    runtime: &Path,
    app: &Path,
    profile_dir: &Path,
    session: Option<&cordial_shell::runtime_session::SessionDir>,
    join_url: Option<&str>,
) -> Command {
    // Through `cordial-session` when installed (ADR-070): it owns this game's
    // plugins and serves the launcher, and gives the runtime its own directory.
    // Without it plugins do not run.
    match session_binary_path() {
        Some(bin) => {
            let mut c = Command::new(bin);
            c.arg("--profile-dir").arg(profile_dir).arg("--runtime-id").arg(ROSEMARY_RUNTIME_ID);
            if let Some(s) = session {
                c.arg("--session-dir").arg(&s.dir);
            }
            // The wrapper goes around the runtime, not `cordial-session`: a
            // preloaded capture library has no business in the process hosting
            // the plugins. The wrapper must `exec` the runtime so that the
            // session's stop and the profile lock reach it.
            c.arg("--").args(&extras.wrapper).arg(runtime).arg("--app").arg(app).arg("--profile-dir").arg(profile_dir);
            if let Some(url) = join_url {
                c.arg("--join-url").arg(url);
            }
            c
        }
        None => {
            tracing::warn!(target: "plugins", "cordial-session was not found, so plugins will not run in this game");
            let mut c = extras.command(runtime);
            c.arg("--app").arg(app).arg("--profile-dir").arg(profile_dir);
            if let Some(url) = join_url {
                c.arg("--join-url").arg(url);
            }
            if let Some(s) = session {
                c.arg("--session-dir").arg(&s.dir);
            }
            c
        }
    }
}

/// Point the macOS client's output where the launcher will read it. `Some` is
/// the log file of a detached game, `None` means piped.
fn rosemary_output(
    command: &mut Command,
    session: Option<&cordial_shell::runtime_session::SessionDir>,
) -> Option<PathBuf> {
    // Through the session the game is detached (ADR-070) and its output goes to
    // a file the launcher follows: with a pipe, quitting the launcher made the
    // game's next write fatal.
    let output_log = match (session_binary_path(), session) {
        (Some(_), Some(s)) => Some(s.dir.join("output.log")),
        _ => None,
    };
    let detached_log = output_log.as_ref().and_then(|path| std::fs::File::create(path).ok());
    if let Some(file) = &detached_log
        && let (Ok(out), Ok(err)) = (file.try_clone(), file.try_clone())
    {
        command.stdin(Stdio::null()).stdout(out).stderr(err);
        // SAFETY: `setsid` is async-signal-safe and runs between fork
        // and exec; a failure (already a leader) is harmless.
        unsafe {
            std::os::unix::process::CommandExt::pre_exec(command, || {
                libc::setsid();
                Ok(())
            });
        }
        return output_log;
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    None
}

/// A file read as a stream: at EOF it waits for more until the writing process
/// is gone, then drains and ends. Lets [`pump`] read a detached game's log like
/// a pipe.
struct FollowFile {
    file: std::fs::File,
    pid: u32,
}

impl std::io::Read for FollowFile {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let n = std::io::Read::read(&mut self.file, buf)?;
            if n > 0 {
                return Ok(n);
            }
            if !Path::new(&format!("/proc/{}", self.pid)).exists() {
                return std::io::Read::read(&mut self.file, buf);
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}
