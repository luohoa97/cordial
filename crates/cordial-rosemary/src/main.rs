//! `cordial-rosemary`: serve `cordial.runtime/1` and supervise one Rosemary
//! process playing Roblox's macOS client. See the library for what is and is
//! not implemented.

use cordial_rosemary::history::History;
use cordial_rosemary::{
    acceptable_join_url, appimage_environment, find_rosemary, flatpak_library_path, forget_staged_update,
    launch_target, managed_appimage, managed_root, run_arguments, run_environment, sweep, Rosemary, FLATPAK_LD_CONF,
    ROSEMARY_ENV,
};
use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

fn fail(code: i32, why: &str) -> ! {
    // Under a target, as a log report leaves out a line without one (ADR-101).
    tracing::error!(target: "launch", "cordial-rosemary: {why}");
    std::process::exit(code);
}

/// [`fail`] for an error about a file, whose path log reports do not get (ADR-101).
fn fail_at(code: i32, what: &str, path: &std::path::Path, e: &std::io::Error) -> ! {
    tracing::error!(target: "rosemary", "{what}: {}: {e}", path.display());
    fail(code, &format!("{what} ({})", cordial_host_core::cause::of(&e.to_string())))
}

/// How far the client got, for [`how_far`]: the lines it printed, and whether it
/// joined a game.
static PRINTED: AtomicUsize = AtomicUsize::new(0);
static JOINED: AtomicBool = AtomicBool::new(false);

/// What a log report can say about how far the client got. Not one of its own
/// lines is sent (ADR-101).
fn how_far(printed: usize, joined: bool) -> String {
    match (printed, joined) {
        (0, _) => "it printed nothing".into(),
        (n, false) => format!("it printed {n} line(s) and joined no game"),
        (n, true) => format!("it printed {n} line(s) and joined a game"),
    }
}

fn main() {
    cordial_log::init(false);
    let mut app: Option<PathBuf> = None;
    let mut prefix: Option<PathBuf> = None;
    let mut session: Option<PathBuf> = None;
    let mut profile: Option<PathBuf> = None;
    let mut join_url: Option<String> = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        let mut value =
            |name: &str| args.next().map(PathBuf::from).unwrap_or_else(|| fail(2, &format!("{name} needs a value")));
        match a.to_str() {
            Some("--app") => app = Some(value("--app")),
            Some("--prefix") => prefix = Some(value("--prefix")),
            Some("--session-dir") => session = Some(value("--session-dir")),
            Some("--profile-dir") => profile = Some(value("--profile-dir")),
            Some("--join-url") => {
                let url = value("--join-url").to_string_lossy().into_owned();
                if !acceptable_join_url(&url) {
                    fail(2, "--join-url is not a roblox-player: or roblox:// link");
                }
                join_url = Some(url);
            }
            _ => fail(2, &format!("unknown argument {a:?}")),
        }
    }

    let Some(app) = app.filter(|a| a.is_dir()) else {
        fail(
            2,
            "no macOS client to run. Downloading and verifying Roblox's macOS client is not implemented yet, so pass \
             --app <path to RobloxPlayer.app> (ADR-066)",
        )
    };
    let explicit = std::env::var_os(ROSEMARY_ENV).map(PathBuf::from);
    let managed = managed_appimage(&managed_root());
    let Some(rosemary) = find_rosemary(explicit.as_deref(), managed.as_deref(), std::env::var_os("PATH").as_ref())
    else {
        fail(
            3,
            &format!("rosemary was not found: Cordial downloads it when you choose Cordial (rosemary) and press Play, or set {ROSEMARY_ENV} (ADR-068)"),
        )
    };

    // Only for a profile that was named: the fallback below is nobody's.
    let history = Arc::new(std::sync::Mutex::new(profile.clone().map(History::new)));
    let profile = profile.unwrap_or_else(std::env::temp_dir);
    // One Rosemary prefix per profile, beside the session directories, so two
    // profiles never share a macOS base system (ADR-012).
    let prefix = prefix.unwrap_or_else(|| profile.join("rosemary").join("prefix"));
    let dir = session.unwrap_or_else(|| cordial_protocol_runtime::session_dir(&profile));
    let backend = Arc::new(Rosemary::default());
    let server = match cordial_protocol_runtime::serve_in(&dir, backend.clone()) {
        Ok(s) => s,
        Err(e) => fail_at(4, "could not listen for the client", &dir, &e),
    };

    forget_staged_update(&prefix);
    let mut command = Command::new(launch_target(&rosemary, &|p| p.exists()));
    command.args(run_arguments(&app, join_url.as_deref()));
    pipe_output(&mut command);
    for (k, v) in run_environment(&prefix).into_iter().chain(appimage_environment(&rosemary, &|p| p.exists())) {
        command.env(k, v);
    }
    if let Some(path) = flatpak_library_path(FLATPAK_LD_CONF.as_ref(), std::env::var_os("LD_LIBRARY_PATH").as_deref()) {
        command.env("LD_LIBRARY_PATH", path);
    }
    // A signal takes the same way out as `lifecycle.stop`. Left to the default
    // it killed this process before the sweep, and the client it left behind
    // kept the profile lock. Registered before the spawn so there is no gap.
    let signalled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT, signal_hook::consts::SIGHUP] {
        if let Err(e) = signal_hook::flag::register(sig, signalled.clone()) {
            tracing::warn!(target: "ctl", "signal {sig} will not stop the client cleanly: {e}");
        }
    }
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => {
            server.shut_down();
            fail_at(5, "could not start the client", &rosemary, &e)
        }
    };

    // Feral GameMode, as the Android runtime asks for it. Reported either way,
    // because a request that fails quietly looks the same as one never made.
    let gamemode = if cordial_rosemary::gamemode::enabled(std::env::var("CORDIAL_GAMEMODE").ok().as_deref()) {
        match cordial_rosemary::gamemode::register(child.id()) {
            Ok(route) => {
                tracing::info!(target: "gamemode", "registered pid {} through {}", child.id(), route);
                true
            }
            Err(why) => {
                tracing::info!(target: "gamemode", "not registered: {why}");
                false
            }
        }
    } else {
        false
    };

    let server = Arc::new(server);
    let parser = Arc::new(std::sync::Mutex::new(cordial_rosemary::events::LineParser::default()));
    let mut pumps = Vec::new();
    if let Some(out) = child.stdout.take() {
        pumps.push(tee(out, false, server.clone(), parser.clone(), history.clone()));
    }
    if let Some(err) = child.stderr.take() {
        pumps.push(tee(err, true, server.clone(), parser.clone(), history.clone()));
    }

    // The development control socket (ADR-019) under `CORDIAL_DEV_CONTROL=1`. It
    // answers `info`, so the MCP can find the process to debug, and refuses every
    // other verb, as there is no Cordial swapchain or input path here.
    let devctl_path = dev_control_enabled().then(|| dir.join("devctl.sock"));
    if let Some(path) = &devctl_path {
        serve_devctl(path, child.id());
    }

    let mut asked_at = None;
    let began = std::time::Instant::now();
    let mut ended = None;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                ended = Some((status, began.elapsed().as_secs()));
                break status.code().unwrap_or(1);
            }
            Ok(None) => {}
            // Ended like any other run, or the server would keep the profile lock.
            Err(e) => {
                eprintln!("cordial-rosemary: lost track of rosemary: {e}");
                let _ = child.kill();
                break 6;
            }
        }
        if backend.stop_requested() || signalled.load(std::sync::atomic::Ordering::SeqCst) {
            // SIGTERM first through the system `kill`, because this crate has
            // no unsafe code (ADR-036); the launcher's grace is its own, and
            // after five seconds the child is killed outright.
            let started = *asked_at.get_or_insert_with(|| {
                let _ = Command::new("kill").arg("-TERM").arg(child.id().to_string()).status();
                std::time::Instant::now()
            });
            if started.elapsed() > Duration::from_secs(5) {
                let _ = child.kill();
            }
        }
        with(&history, History::tick);
        std::thread::sleep(Duration::from_millis(100));
    };
    // The client's window closing ends `rosemary run`, but its server keeps
    // running and holds the profile lock; end it too.
    if gamemode {
        cordial_rosemary::gamemode::unregister(child.id());
    }
    sweep(&prefix);
    // Swept first, since the server holds the same pipes and the pumps would wait
    // on it. Waiting keeps the client's last lines, the crash page's evidence, but
    // only briefly: a program the game opened may hold the pipes too.
    let deadline = std::time::Instant::now() + Duration::from_secs(1);
    while pumps.iter().any(|pump| !pump.is_finished()) && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    with(&history, History::end);
    server.shut_down();
    if let Some(path) = &devctl_path {
        let _ = std::fs::remove_file(path);
    }
    // Asked to stop is not a crash, however the client went.
    let asked = backend.stop_requested() || signalled.load(std::sync::atomic::Ordering::SeqCst);
    // With the signal, which the exit status below cannot give.
    if let Some((status, secs)) = ended.filter(|(status, _)| !asked && !status.success()) {
        let how_far = how_far(PRINTED.load(Ordering::Relaxed), JOINED.load(Ordering::Relaxed));
        tracing::warn!(target: "launch", "Rosemary ended after {secs}s with {status}: {how_far}");
    }
    std::process::exit(if asked { 0 } else { status });
}

fn with(history: &std::sync::Mutex<Option<History>>, act: impl FnOnce(&mut History)) {
    if let Some(history) = history.lock().unwrap_or_else(|e| e.into_inner()).as_mut() {
        act(history);
    }
}

/// Copy `source` line by line to this process's stdout or stderr, and publish
/// what the lines amount to. A line that is not valid UTF-8 is copied lossily
/// and not parsed.
fn tee(
    source: impl std::io::Read + Send + 'static,
    to_stderr: bool,
    server: Arc<cordial_protocol_runtime::Server>,
    parser: Arc<std::sync::Mutex<cordial_rosemary::events::LineParser>>,
    history: Arc<std::sync::Mutex<Option<History>>>,
) -> std::thread::JoinHandle<()> {
    use cordial_rosemary::events::Observed;
    std::thread::spawn(move || {
        let mut reader = BufReader::new(source);
        let mut raw = Vec::new();
        while matches!(reader.read_until(b'\n', &mut raw), Ok(n) if n > 0) {
            PRINTED.fetch_add(1, Ordering::Relaxed);
            let line = String::from_utf8_lossy(&raw).into_owned();
            if to_stderr {
                let _ = std::io::stderr().write_all(line.as_bytes());
            } else {
                let _ = std::io::stdout().write_all(line.as_bytes());
            }
            let now =
                std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
            let seen = parser.lock().ok().and_then(|mut p| p.feed(line.trim_end(), now));
            match seen {
                Some(Observed::Joined(joined, session)) => {
                    JOINED.store(true, Ordering::Relaxed);
                    if let Some(universe) = joined.universe_id {
                        with(&history, |history| history.joined(universe, joined.place_id));
                    }
                    server.publish_game_joined(joined);
                    server.publish_session_state(session);
                }
                Some(Observed::Left(left)) => {
                    with(&history, History::end);
                    server.publish_game_left(left);
                }
                // The shared autostart plumbing starts Cordial, not Rosemary,
                // so the user's settings and plugins apply at the next login.
                Some(Observed::LoginItem(enabled)) => match cordial_autostart::set(enabled) {
                    Ok(done) => {
                        eprintln!("cordial-rosemary: launch on login {}: {done}", if enabled { "on" } else { "off" })
                    }
                    Err(why) => eprintln!(
                        "cordial-rosemary: launch on login could not be turned {}: {why}",
                        if enabled { "on" } else { "off" }
                    ),
                },
                None => {}
            }
            raw.clear();
        }
    })
}

/// Pipe Rosemary's output, so that `tee` can copy it on and read the join, leave
/// and login item lines. Inherited, those lines are never seen.
fn pipe_output(command: &mut Command) {
    command.stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped());
}

fn dev_control_enabled() -> bool {
    matches!(std::env::var("CORDIAL_DEV_CONTROL").as_deref(), Ok(v) if v != "0" && !v.is_empty())
}

/// One line in, one line out on a Unix socket: `info` is answered, anything else
/// is refused. Owner-only, like the Android runtime's.
fn serve_devctl(path: &std::path::Path, pid: u32) {
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;
    let _ = std::fs::remove_file(path);
    // Through a directory descriptor when the real path is too long for a
    // socket, as the protocol socket is: a Flatpak profile path overran it and
    // the bind failed.
    let bound = if cordial_protocol::socket::fits(path) {
        UnixListener::bind(path)
    } else {
        path.parent()
            .and_then(|dir| std::fs::File::open(dir).ok())
            .ok_or_else(|| std::io::Error::other("no directory"))
            .and_then(|dir| {
                use std::os::fd::AsRawFd;
                let name = path.file_name().unwrap_or_default();
                let listener =
                    UnixListener::bind(PathBuf::from(format!("/proc/self/fd/{}", dir.as_raw_fd())).join(name));
                drop(dir);
                listener
            })
    };
    let Ok(listener) = bound else {
        tracing::warn!(target: "ctl", "could not bind {}", path.display());
        return;
    };
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            // One at a time, so a client that never asks must not keep the others out.
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut line = String::new();
            let mut reader = BufReader::new(&stream);
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            let verb = line.split_whitespace().next().unwrap_or("");
            let reply = match verb {
                "info" => format!("ok pid={pid} runtime=rosemary state=running\n"),
                other => format!(
                    "err {other:?} is not available in Cordial (rosemary): it has no Cordial frame or input path\n"
                ),
            };
            let mut out = &stream;
            let _ = out.write_all(reply.as_bytes());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[test]
    fn the_clients_output_is_piped_to_be_read() {
        let mut command = Command::new("sh");
        command.args(["-c", "echo 'rosemary-login-item: enabled com.roblox.RobloxPlayer' >&2"]);
        pipe_output(&mut command);
        let mut child = command.spawn().unwrap();
        let mut text = String::new();
        child.stderr.take().expect("stderr must be piped").read_to_string(&mut text).unwrap();
        child.wait().unwrap();
        assert_eq!(cordial_rosemary::events::login_item(text.trim_end()), Some(true));
    }
}
