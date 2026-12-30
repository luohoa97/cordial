//! Starting the client, as a separate process: an instance is a window and a
//! window a process (ADR-012), so the engine bringing itself down does not take
//! the launcher with it. ADR-011 rules out something else, the engine's surface
//! sharing its parent window's connection.

use std::collections::VecDeque;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use cordial_shell::profile::Claim;
use cordial_shell::secrets::Store;
use cordial_shell::settings_table::setting;

use cordial_shell::logging::DETAILED_FILTER;

use crate::install::Build;
use crate::shell_config;

mod layers;
mod rosemary;
use layers::apply_layers;
use rosemary::rosemary_unavailable_reason;

/// The binary this shell starts. It sits beside `cordial-shell` in a checkout's
/// `target/release` and in the Flatpak's `/app/bin` alike.
const LOADER: &str = "cordial-run";

/// How long the client is allowed to run. Zero means no timer: a default one
/// interrupts somebody playing or leaves a windowless client holding its
/// profile. The client ends on its window closing, `SIGTERM`, `SIGINT`, or an
/// explicit `--run`.
const DEFAULT_RUN_SECONDS: u64 = 0;

/// Where `cordial-run` is: the sibling of `current_exe`, so that one lookup
/// works in a checkout and in the Flatpak. `PATH` is the fallback for a
/// deliberate install elsewhere.
pub fn loader_path() -> Result<PathBuf, String> {
    if let Ok(exe) = std::env::current_exe()
        && let Some(sibling) = exe.parent().map(|d| d.join(LOADER))
        && sibling.is_file()
    {
        return Ok(sibling);
    }
    if let Some(paths) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&paths) {
            let candidate = dir.join(LOADER);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    Err(format!(
        "Cordial could not find {LOADER}, which should be installed beside the launcher. \
         This is a broken installation rather than a setting."
    ))
}

/// How many of the client's last output lines are kept for the crash page.
/// Bounded, so an afternoon's session is not a slow leak in the launcher.
const KEPT_LINES: usize = 200;

/// The client's own output, most recent last, for the crash page. A `Mutex`
/// because two reader threads write it and the GTK main loop reads it.
type Tail = Arc<Mutex<VecDeque<String>>>;

/// Lines that are never kept, replaced by a marker since a gap would misstate
/// what the client printed. They carry the signed-in user and session paths.
/// Redacted at capture so that what the crash page shows and copies is the
/// same; the pass-through to the shell's own streams stays verbatim.
fn redact(line: &str) -> Option<&'static str> {
    cordial_shell::log_export::is_session_line(line).then_some("    (a line about your saved session was left out)")
}

/// The report screen's "Record a detailed log". Not saved: it is for making one
/// problem happen again, and a switch left on for months only makes every log
/// longer.
static DETAILED_LOG: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn detailed_log() -> bool {
    DETAILED_LOG.load(std::sync::atomic::Ordering::Relaxed)
}

/// Turn it on or off, for the launcher now and for clients from the next start.
pub fn set_detailed_log(on: bool) {
    DETAILED_LOG.store(on, std::sync::atomic::Ordering::Relaxed);
    let usual = std::env::var("CORDIAL_LOG").unwrap_or_default();
    if let Err(e) = cordial_shell::logging::set_filter(if on { DETAILED_FILTER } else { &usual }) {
        tracing::warn!(target: "cordial", "could not change the log filter: {e}");
    }
}

fn apply_detailed_log(command: &mut Command) {
    if detailed_log() {
        command.env("CORDIAL_LOG", DETAILED_FILTER);
    }
}

/// Which client of this launcher a line in the session file came from: two
/// games can run at once and share the file.
fn next_game() -> u32 {
    static GAMES: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    GAMES.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// `line` as the launcher repeats it: the stamp, `[game 1]`, the rest.
fn labelled(line: &str, game: u32) -> String {
    let (when, what) = line.split_once(' ').unwrap_or((line, ""));
    format!("{when} [game {game}] {what}")
}

/// Every client this process has spawned, so that a terminating signal can end
/// them (see [`stop_clients`]). Filled by the two `spawn`s below, which every
/// launch goes through. The flag says the pid leads its own process group.
static STARTED: Mutex<Vec<(u32, bool)>> = Mutex::new(Vec::new());

fn remember_client(child: &Child, own_group: bool) {
    STARTED.lock().unwrap_or_else(|e| e.into_inner()).push((child.id(), own_group));
}

/// Start the client as the leader of its own process group, so that
/// [`stop_clients`] can signal the whole group. A launch wrapper that does not
/// `exec` the game (a script without `exec`, `strace -f`) would otherwise take
/// the `SIGTERM` alone while the game held the profile lock (#270). Stdin is
/// closed because a background group reading the terminal is stopped by
/// `SIGTTIN`.
fn in_own_group(command: &mut Command) {
    std::os::unix::process::CommandExt::process_group(command, 0);
    command.stdin(Stdio::null());
}

/// Ask every client this shell started and that still runs to stop, with
/// `SIGTERM`. Returns how many were signalled.
///
/// For when the shell itself gets `SIGTERM`, `SIGINT` or `SIGHUP`. Closing the
/// window leaves the game running on purpose (ADR-031, ADR-070), but a
/// signalled shell has no window to come back to and nothing could stop the
/// game (#270).
///
/// A pid is signalled only while it is still our child, because the list is
/// never pruned and pids are reused. A client in its own group is signalled as
/// a group. The detached session (ADR-070) is not, because it stops its runtime
/// over the control protocol and a `SIGTERM` to the runtime would race that.
pub fn stop_clients() -> usize {
    let me = std::process::id();
    let pids = STARTED.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut signalled = 0;
    for (pid, own_group) in pids {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else { continue };
        if live_child_of(&stat, me) {
            let target = if own_group { -(pid as libc::pid_t) } else { pid as libc::pid_t };
            // SAFETY: `kill` takes two integers and touches no memory of ours.
            if unsafe { libc::kill(target, libc::SIGTERM) } == 0 {
                signalled += 1;
            }
        }
    }
    signalled
}

/// Whether a `/proc/<pid>/stat` line is a process whose parent is `parent` and
/// that has not already exited. The name field can hold spaces and brackets, so
/// the fields are counted from the last `)`.
fn live_child_of(stat: &str, parent: u32) -> bool {
    let Some(rest) = stat.rsplit_once(')').map(|(_, r)| r) else { return false };
    let mut fields = rest.split_whitespace();
    let state = fields.next();
    let ppid = fields.next().and_then(|p| p.parse::<u32>().ok());
    state != Some("Z") && ppid == Some(parent)
}

/// A client this launcher started.
pub struct Instance {
    child: Child,
    /// Kept so the command can be quoted back at the user if the process dies
    /// immediately — an exit code on its own says nothing about what was run.
    pub command_line: String,
    tail: Tail,
    /// The directory this client's `ctl.sock` is in (`cordial.runtime/1`,
    /// ADR-055), made by the launcher before the spawn. `None` when it could not
    /// be made, and the client then has no channel to this launcher.
    pub session: Option<cordial_shell::runtime_session::SessionDir>,
    /// What the client was started with, so `live` can tell what a newly
    /// connected one still needs (ADR-044).
    pub launched_with: Vec<cordial_protocol::Update>,
}

/// Per-launch values that may be absent for an ordinary button launch.
pub struct LaunchRequest<'a> {
    pub run_seconds: Option<u64>,
    pub join_url: Option<&'a str>,
    pub secret_store: Option<Store>,
    /// Present for "Play in VR": the Quest build, under the translator, in an
    /// OpenXR session (ADR-053). `None` is the phone build, as it always was.
    pub vr: Option<VrLaunch>,
}

/// What a VR launch adds to an ordinary one.
#[derive(Clone)]
pub struct VrLaunch {
    /// The OpenXR runtime manifest for `XR_RUNTIME_JSON`, this launch only;
    /// `None` leaves it to the system's active runtime. Cordial never writes
    /// `active_runtime.json`, which would switch every other OpenXR application
    /// too.
    pub openxr_runtime: Option<PathBuf>,
}

impl Instance {
    /// The client's process id, for the launcher's `SIGCHLD` watch.
    ///
    /// Deliberately no `try_wait` here: `glib::child_watch_add_local` reaps the
    /// child, and with a second reaper whichever `waitpid` loses gets `ECHILD`
    /// and the exit status the crash page reports is gone. Dropping the `Child`
    /// does not reap, so GLib stays the only waiter.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The captured output, shared, for a poll that watches it for a line.
    pub fn tail_handle(&self) -> Tail {
        self.tail.clone()
    }

    /// The last lines the client printed, oldest first, redacted.
    pub fn recent_output(&self) -> String {
        let tail = self.tail.lock().unwrap_or_else(|e| e.into_inner());
        tail.iter().cloned().collect::<Vec<_>>().join("\n")
    }
}

/// Read one of the child's pipes to EOF: pass every line through to the
/// launcher's matching stream, [`labelled`] with its game, and keep a redacted
/// copy of the last [`KEPT_LINES`]. It must echo, because this project debugs
/// from the client's output on a terminal.
fn pump(reader: impl std::io::Read + Send + 'static, tail: Tail, game: u32, to_stderr: bool) {
    std::thread::spawn(move || {
        // Not `lines`, which fails on one that is not UTF-8. Stopping there would
        // close the pipe, and the game's next write to it would be fatal.
        for line in BufReader::new(reader).split(b'\n') {
            let Ok(line) = line else { break };
            let line = String::from_utf8_lossy(&line);
            let line = line.strip_suffix('\r').unwrap_or(&line);
            // Clock every unstamped line (GTK, Mesa, crash reports, the guest
            // path; Cordial's own are stamped, ADR-075), or a startup
            // regression cannot be read from a log.
            use cordial_shell::session_log::{already_stamped, stamp};
            let line = if already_stamped(line) { line.to_string() } else { format!("{} {line}", stamp()) };
            if to_stderr {
                let mut out = std::io::stderr().lock();
                let _ = writeln!(out, "{}", labelled(&line, game));
            } else {
                println!("{}", labelled(&line, game));
            }
            let kept = redact(&line).map(str::to_string).unwrap_or(line);
            // The log export keeps the last few of these; they scroll out of
            // the 200-line tail in any game longer than a few minutes.
            cordial_shell::session_log::health_line(&kept);
            let mut tail = tail.lock().unwrap_or_else(|e| e.into_inner());
            if tail.len() == KEPT_LINES {
                tail.pop_front();
            }
            tail.push_back(kept);
        }
    });
}

/// Start the client on `build`, holding `claim`'s profile. `claim` is consumed
/// and handed to the child, since ADR-012's lock belongs to the instance
/// ([`Claim::hand_to`]). `join_url` is already checked by
/// [`crate::deep_link::accept`].
pub fn spawn(build: &Build, claim: Claim, request: LaunchRequest<'_>) -> Result<Instance, String> {
    // Gate before anything is spawned, so a `vpn-required` profile with no VPN
    // never starts the 1.5 GB engine just to have it exit. `cordial-run` gates
    // too (`network::ensure_launchable`).
    if let Err(refusal) = cordial_shell::network::ensure_launchable(claim.profile_dir()) {
        return Err(refusal.to_string());
    }

    let loader = loader_path()?;
    let run = request.run_seconds.unwrap_or(DEFAULT_RUN_SECONDS).to_string();

    // Read before anything is started, so a wrapper that is not installed stops
    // the launch here with its name (issue #259).
    let config = shell_config::load(&shell_config::path());
    let extras = crate::launch_wrapper::resolve(&config)?;

    let profile_dir = claim.profile_dir().to_path_buf();
    let profile_name = claim
        .profile_dir()
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| "the profile directory has no usable name".to_string())?;
    let mut command = client_command(&extras, &loader, build, &run, profile_name, &request);

    // No backend variable is set here: `android::backend()` already prefers
    // Wayland whenever `WAYLAND_DISPLAY` is set (ADR-011).

    // `config` is read from disk again although `window.rs` holds a live copy.
    // That is correct only because the settings window persists every toggle at
    // once.

    apply_client_settings(&mut command, &config, request.vr.is_some());
    apply_layers(&mut command, &config, profile_name);
    apply_detailed_log(&mut command);
    cordial_shell::gtk_renderer::keep_from_game(&mut command);
    extras.apply_env(&mut command);

    // Piped and echoed back by `pump`, so a terminal still shows the load. Both
    // streams: `cordial-run` says most things with `println!`, so stderr alone
    // would give a crash page the panic without what led to it.
    command.stdout(Stdio::piped()).stderr(Stdio::piped());

    // The channel to the runtime, `<profile>/runtime/<session>/`, mode 0700.
    // The launcher makes it because it can be restarted and must find it again
    // by scanning; the held profile lock is what lets it clear a killed
    // client's directories. In the environment for the built-in runtime (spec
    // section 6), `{session_dir}` for a third-party one. A failure is not
    // fatal: live settings then wait for the next launch.
    let session = session_dir(&profile_dir);
    if let Some(s) = &session {
        command.env("CORDIAL_SESSION_DIR", &s.dir);
    }

    claim.hand_to(&mut command);
    in_own_group(&mut command);

    let command_line =
        extras.prefix() + &describe(&loader, build, &run, profile_name, request.join_url, request.vr.is_some());
    let mut child =
        command.spawn().map_err(|e| format!("Could not start {}: {e}\n\n{command_line}", loader.display()))?;
    remember_client(&child, true);

    let game = next_game();
    let tail = capture_output(&mut child, game, &command_line);

    // The child holds the flock through its inherited descriptor, so the
    // launcher must let go here, or quitting the shell would release it.
    drop(claim);

    Ok(Instance { child, command_line, tail, session, launched_with: crate::live::live_updates(&config) })
}

/// The loader with this launch's own arguments: the build, the profile and what
/// was asked of this press of Play.
fn client_command(
    extras: &crate::launch_wrapper::Extras,
    loader: &Path,
    build: &Build,
    run: &str,
    profile_name: &str,
    request: &LaunchRequest<'_>,
) -> Command {
    let mut command = extras.command(loader);
    command
        .arg("--lib-dir")
        .arg(&build.lib_dir)
        .arg("--apk")
        .arg(&build.apk)
        // Both are what README's example and every recorded working run pass.
        // `--host-libc` is marked diagnostic in cordial-run's usage; dropping
        // it is a separate experiment.
        .arg("--host-libc");
    match &request.vr {
        // The Quest build has no GameActivity: it starts through the app
        // bridge, its arm64 engine under the translator. `--guest-arm64` also
        // selects the profile's `quest/` storage and the meta-quest identity
        // (ADR-053).
        Some(vr) => {
            command.arg("--guest-arm64").arg("--app-bridge");
            if let Some(manifest) = &vr.openxr_runtime {
                command.env("XR_RUNTIME_JSON", manifest);
            }
        }
        None => {
            command.arg("--game-activity");
        }
    }
    command.arg("--run").arg(run);

    // `--profile` carries the whole profile. `CORDIAL_FILES_DIR` alone would
    // not do: cookies and identity resolve through `profile::active()`, so
    // every profile would share one login. Settings inside it are not
    // arguments, which could not change while the client runs (ADR-013).
    command.arg("--profile").arg(profile_name);

    // The deep link; its meaning is `cordial-runtime`'s business. It came from
    // a browser and is safe here because `Command::arg` puts it straight into
    // argv: no shell, no interpolation, no path. `deep_link` checked scheme and
    // length, and the payload is carried untouched.
    if let Some(url) = request.join_url {
        command.arg("--join-url").arg(url);
    }
    pin_secret_store(&mut command, request.secret_store);
    command
}

/// What the Settings rows say, as the environment the client reads them from.
fn apply_client_settings(command: &mut Command, config: &shell_config::ShellConfig, vr: bool) {
    // Absent means the platform default, so a client that predates this
    // variable behaves exactly as it always has.
    pass(command, "title_bar", config.title_bar.env_value());

    // Sent only when not Automatic: an absent variable is the one state in
    // which a plugin's request counts. A variable, not a file, because the
    // backend is settled before the engine's first `dlopen` of libvulkan
    // (`cordial_runtime::graphics`).
    pass(command, "graphics", (config.graphics != "automatic").then_some(&config.graphics));

    // As the Renderer row above: absent, which is Automatic and the default, is
    // the one state in which a plugin's `CordialPresentMode` counts (ADR-007,
    // ADR-020).
    pass(command, "present_mode", config.present_mode.as_env());

    // Sent only when off: on the client, absent means on and only "0" disables,
    // so sending `1` would be a second spelling of the same thing.
    pass(command, "gamepad", (!config.gamepad).then_some("0"));

    // The touchscreen switch, and only when it is not Automatic: absent is how
    // the client spells that.
    pass(command, "touchscreen", config.touchscreen.as_env());

    // Not on Normal, which is what the client does without it, so that a
    // `CORDIAL_AUDIO_LATENCY` Cordial itself was started with still counts.
    pass(command, "sound_delay", config.sound_delay.as_env());

    // Not at 100%, which is what the client does without it, so that a
    // `CORDIAL_RENDER_SCALE` Cordial itself was started with still counts.
    pass(command, "render_scale", (config.render_scale != 100).then(|| format!("{}%", config.render_scale)));

    // Absent on Automatic. Not for VR, where the headset's runtime picks the
    // card. A `CORDIAL_GPU` Cordial itself was started with wins; whether the
    // drivers' own variables do is the client's to judge (`gpu_choice`), which
    // sees what a launch wrapper added.
    let theirs = std::env::var_os("CORDIAL_GPU").is_some();
    pass(command, "gpu", config.gpu.as_deref().filter(|_| !vr && !theirs));

    apply_session_settings(command, config);

    apply_plugin_development(command, config);

    // Sent only when a device is chosen: an unset `CORDIAL_DEVICE_PROFILE` is
    // the one state in which a plugin's `CordialDeviceProfile` counts. Not for
    // VR: `cordial-run --guest-arm64` picks `meta-quest` itself, and a phone
    // profile would make games read `VREnabled` false (flags.rs).
    if !vr && let Some(profile) = config.graphics_optimization_mode.device_profile_env() {
        command.env("CORDIAL_DEVICE_PROFILE", profile);
    }
}

/// This launch's `cordial.runtime/1` directory, or `None` with the reason
/// narrated.
fn session_dir(profile_dir: &Path) -> Option<cordial_shell::runtime_session::SessionDir> {
    match cordial_shell::runtime_session::SessionDir::create(profile_dir) {
        Ok(s) => Some(s),
        Err(e) => {
            tracing::warn!(target: "launch", "could not make a session directory under {} ({e}); this client will not take live settings", profile_dir.display());
            None
        }
    }
}

/// Echo `child`'s piped output and keep its tail, for the crash page.
fn capture_output(child: &mut Child, game: u32, command_line: &str) -> Tail {
    let tail: Tail = Arc::new(Mutex::new(VecDeque::with_capacity(KEPT_LINES)));
    // The same buffer the crash page reads, so the log export's "last client
    // run" is exactly what that page would have shown.
    cordial_shell::session_log::set_last_client(tail.clone(), command_line);
    // Taken out of the `Child` so the pipes are drained: an undrained full pipe
    // blocks the child, which here would be a hang.
    if let Some(out) = child.stdout.take() {
        pump(out, tail.clone(), game, false);
    }
    if let Some(err) = child.stderr.take() {
        pump(err, tail.clone(), game, true);
    }
    tail
}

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

/// Set the variable `settings_table` gives `key`, or nothing when there is no
/// value to send. The name is looked up either way, so any launch at all finds a
/// key that has none.
fn pass(command: &mut Command, key: &str, value: Option<impl AsRef<OsStr>>) {
    let variable = setting(key).and_then(|s| s.env).unwrap_or_else(|| panic!("{key} has no variable in SETTINGS"));
    if let Some(value) = value {
        command.env(variable, value);
    }
}

/// Quit when you leave a game. For Android the client reads the variable; for
/// any runtime started through `cordial-session` the session reads the same one
/// and acts on `game.left` (ADR-071). Only when on: absent and off agree.
fn apply_session_settings(command: &mut Command, config: &shell_config::ShellConfig) {
    // Passed unconditionally: there is no plugin opinion for an absent variable
    // to leave room for, and a runtime's own default has to match the shell's.
    // Every runtime's window host reads these through `cordial-window-policy`.
    pass(command, "throttle", Some(config.throttle.as_str()));
    pass(command, "pointer_acceleration", Some(config.pointer_acceleration.as_str()));
    // Read by the Android client and by `cordial-rosemary`, which registers its
    // client with gamemoded itself. Only a refusal is sent; absent means on. A
    // machine without gamemoded needs nothing here: the request fails and the
    // launch carries on.
    pass(command, "gamemode", (!config.gamemode).then_some("0"));
    pass(command, "close_on_leave", config.close_on_leave.then_some("1"));
}

/// Plugin folders being worked on, for any runtime that hosts plugins.
fn apply_plugin_development(command: &mut Command, config: &shell_config::ShellConfig) {
    let any = !config.unpacked_plugins.is_empty();
    pass(command, "unpacked_plugins", any.then(|| config.unpacked_plugins.join(":")));
    if any {
        tracing::info!(target: "plugins", "loading {} unpacked plugin(s)", config.unpacked_plugins.len());
    }
}

fn pin_secret_store(command: &mut Command, store: Option<Store>) {
    if let Some(store) = store {
        command.env("CORDIAL_SECRET_STORE", store.setting_value());
    }
}

/// The branch of `org.freedesktop.Platform.VulkanLayer.*` that the runtime
/// (org.gnome.Platform 50) loads. The hints name it because picking the
/// end-of-life `stable` installs an extension that is never loaded. A test ties
/// it to the manifest's runtime-version.
pub const VULKAN_LAYER_BRANCH: &str = "25.08";

/// The command line quoted back when the client dies at once. It includes
/// `--join-url`, to reproduce link-only failures, minus its private parts
/// ([`crate::deep_link::quotable`]).
fn describe(loader: &Path, build: &Build, run: &str, profile: &str, join_url: Option<&str>, vr: bool) -> String {
    let join = join_url.map(crate::deep_link::quotable).unwrap_or_default();
    let mode = if vr { "--guest-arm64 --app-bridge" } else { "--game-activity" };
    let path = |path: &Path| crate::launch_wrapper::quote(&path.to_string_lossy());
    format!(
        "{} --lib-dir {} --apk {} --host-libc {mode} --run {run} --profile {}{join}",
        path(loader),
        path(&build.lib_dir),
        path(&build.apk),
        crate::launch_wrapper::quote(profile)
    )
}

#[cfg(test)]
mod tests;
