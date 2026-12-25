//! One game: start plugins, start the runtime, connect, forward, wait.

use crate::env::SessionEnv;
use crate::events::{core_event_for, Tracker};
use crate::relay::Relay;
use cordial_plugin_host as host;
use cordial_plugins::core_events as core;
use cordial_runtime_link::{self as link, OpenOptions};
use serde_json::json;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How long a runtime has to stop before it is killed. `cordial-rosemary` can
/// take five seconds to end its client and two more to sweep what that left, and
/// killing it in between leaves those processes holding the profile.
const STOP_GRACE: Duration = Duration::from_secs(10);

/// Lines of the runtime's output kept for the exit record.
const TAIL_LINES: usize = 200;

pub struct Config {
    pub profile: PathBuf,
    /// The runtime's command line, program first.
    pub command: Vec<std::ffi::OsString>,
    /// The runtime's manifest `id`, which the handshake must match. `None`
    /// accepts any, and the session says so.
    pub expect_id: Option<String>,
    /// Where the exit record goes. Defaults to `<profile>/session/last-exit.json`.
    pub exit_record: Option<PathBuf>,
    /// How long to wait for the runtime's socket before giving up on the link.
    /// The game is not stopped for want of a link: plugins just hear nothing.
    pub connect_within: Duration,
    /// The directory the launcher made and will connect to. The session serves
    /// `cordial.runtime/1` there (see `relay`); `None` serves nothing and the
    /// launcher has no channel to the game.
    pub outer_dir: Option<PathBuf>,
}

/// How a session ended.
#[derive(Debug)]
pub struct Summary {
    pub exit_code: Option<i32>,
    /// Whether the protocol link ever opened.
    pub linked: bool,
    /// Events the runtime sent that became a core event.
    pub forwarded: u64,
    pub plugins_started: usize,
    /// The launcher (or a signal) asked for the stop that ended the game.
    pub stopped: bool,
    pub exit_record: PathBuf,
}

/// Copy a child's stream to our own stdout, prefixed, keeping a tail.
///
/// A line the runtime logged itself goes as it came: it already says when and
/// how loud it was, and the launcher's redaction looks for its target right
/// after the stamp (ADR-075).
fn capture(
    name: &'static str,
    stream: impl std::io::Read + Send + 'static,
    tail: Arc<Mutex<VecDeque<String>>>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        // Not `lines`, which fails on one that is not UTF-8. Stopping there would
        // close the pipe, and the runtime's next write to it would be fatal.
        for line in BufReader::new(stream).split(b'\n').map_while(Result::ok) {
            let line = String::from_utf8_lossy(&line);
            let line = line.strip_suffix('\r').unwrap_or(&line);
            let line = if logged(line) { line.to_string() } else { format!("[{name}] {line}") };
            println!("{line}");
            let mut t = tail.lock().unwrap_or_else(|e| e.into_inner());
            if t.len() == TAIL_LINES {
                t.pop_front();
            }
            t.push_back(line);
        }
    })
}

/// How long the runtime's last output may take to arrive after it has exited.
const READERS_LINGER: Duration = Duration::from_secs(2);

/// Whether Cordial's own logger wrote `line`. The macOS engine's lines start with
/// a time as well, in UTC and with a comma after it.
fn logged(line: &str) -> bool {
    cordial_log::already_stamped(line) && line.as_bytes().get(cordial_log::stamp().len()) == Some(&b' ')
}

/// The session directory the runtime is given. Named like the launcher's, so
/// the socket path stays short, and kept beside the exit record.
#[derive(Clone)]
struct Inner {
    dir: PathBuf,
    id: String,
}

impl Inner {
    fn create(profile: &Path) -> std::io::Result<Inner> {
        let id = cordial_protocol::socket::session_id();
        let dir = profile.join("session").join(&id);
        cordial_protocol::socket::prepare_dir(&dir)?;
        Ok(Inner { dir, id })
    }

    fn remove(&self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// Run one game to its end. Returns once the runtime has exited and the plugins
/// have been told.
pub fn run(cfg: Config) -> std::io::Result<Summary> {
    let Some((program, args)) = cfg.command.split_first() else {
        return Err(std::io::Error::new(std::io::ErrorKind::InvalidInput, "no runtime command given"));
    };
    let tracker = Arc::new(Tracker::default());
    host::install(Box::new(SessionEnv::new(cfg.profile.clone(), tracker.clone())));

    // Plugins first, so the first thing the runtime says finds subscribers.
    let plugins_started = host::start_all();
    host::start_reconciler();
    tracing::info!(target: "session", "{plugins_started} plugin(s) running");

    // The runtime's own session directory, which the session makes so the
    // runtime need not know a launcher exists (`CORDIAL_SESSION_DIR`).
    let relay = Relay::new(cfg.expect_id.clone().unwrap_or_default());
    // The launcher ends a client with a signal to the process it spawned, and
    // that process is this one now. Left to the default action it would die and
    // leave the runtime running with nobody supervising it, so the signal is
    // turned into the same stop a `lifecycle.stop` makes.
    for sig in [signal_hook::consts::SIGTERM, signal_hook::consts::SIGINT, signal_hook::consts::SIGHUP] {
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
        if signal_hook::flag::register(sig, flag.clone()).is_ok() {
            let relay = relay.clone();
            std::thread::spawn(move || {
                while !flag.load(std::sync::atomic::Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(100));
                }
                relay.stop_flag().store(true, std::sync::atomic::Ordering::SeqCst);
            });
        }
    }
    let server = match &cfg.outer_dir {
        Some(outer) => match cordial_runtime_core::serve_in(outer, relay.clone()) {
            Ok(s) => Some(Arc::new(s)),
            Err(e) => {
                tracing::warn!(target: "session", "could not serve the launcher in {}: {e}", outer.display());
                None
            }
        },
        None => None,
    };
    // **Not under `<profile>/runtime/`**, which is the launcher's: creating a
    // session there would sweep the launcher's own directory away.
    let dir = Inner::create(&cfg.profile)?;
    let mut command = Command::new(program);
    command
        .args(args)
        .env(session_dir_env(), &dir.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child =
        command.spawn().map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", Path::new(program).display())))?;
    tracing::info!(target: "session", "runtime started, pid {}", child.id());

    let tail = Arc::new(Mutex::new(VecDeque::new()));
    let mut readers = Vec::new();
    if let Some(o) = child.stdout.take() {
        readers.push(capture("runtime", o, tail.clone()));
    }
    if let Some(e) = child.stderr.take() {
        readers.push(capture("runtime:err", e, tail.clone()));
    }

    host::publish_core(
        core::CLIENT_LAUNCH,
        json!({ "profile": cfg.profile.file_name().map(|n| n.to_string_lossy().into_owned()) }),
    );

    // Connect on a thread: the runtime may take a long while to load and the
    // wait below must notice it exiting meanwhile.
    let forwarded = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let linked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let ended = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let linker = {
        let (dir, tracker, forwarded, linked) = (dir.clone(), tracker.clone(), forwarded.clone(), linked.clone());
        let (relay, server, ended) = (relay.clone(), server.clone(), ended.clone());
        let expect = cfg.expect_id.clone();
        let within = cfg.connect_within;
        std::thread::spawn(move || {
            let forward = {
                let (tracker, forwarded, relay, server) =
                    (tracker.clone(), forwarded.clone(), relay.clone(), server.clone());
                Arc::new(move |ev: &cordial_protocol::Event| {
                    if let Some(server) = &server {
                        relay.republish(server, ev);
                    }
                    if let Some((name, payload)) = core_event_for(&tracker, ev) {
                        host::publish_core(name, payload);
                        forwarded.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                })
            };
            let make = || {
                let mut o = OpenOptions::new(dir.id.clone());
                o.expect_id = expect.clone();
                o.on_event = forward.clone();
                o
            };
            // Stops retrying once the runtime has ended. With `|| false` a
            // runtime that died before it ever listened kept this thread, and
            // so the session and the profile lock it holds, alive for the whole
            // `connect_within`: the launcher saw a game that would not finish
            // ending and no crash page until the minute was up.
            let opened = link::open_with_retry(&dir.dir, make, within, Duration::from_millis(200), || {
                ended.load(std::sync::atomic::Ordering::SeqCst)
            });
            match opened {
                Ok(l) => {
                    let l = Arc::new(l);
                    relay.attach(l.clone());
                    linked.store(true, std::sync::atomic::Ordering::SeqCst);
                    let est = l.established();
                    tracing::info!(target: "session", "linked to {} {} over {}", est.runtime.id, est.runtime.version, est.protocol);
                    // What was said before this connection existed arrives as
                    // the snapshot, not as events.
                    let snap = l.snapshot();
                    if let Some(v) = snap.engine_version {
                        if let Some(server) = &server {
                            server.publish_engine_version(v.version.clone());
                        }
                        host::publish_core(core::ENGINE_VERSION, json!({ "version": v.version }));
                    }
                    if est.caps.is_empty() {
                        tracing::info!(target: "session", "the runtime offers no capabilities");
                    }
                    // Hold the link until the runtime ends it.
                    while l.alive() && !ended.load(std::sync::atomic::Ordering::SeqCst) {
                        std::thread::sleep(Duration::from_millis(250));
                    }
                }
                Err(e) => {
                    tracing::warn!(target: "session", "no link to the runtime ({e}); plugins get client.launch and client.shutdown only")
                }
            }
        })
    };

    // Polled rather than waited on, so a stop from the launcher is noticed.
    // The runtime is asked through the protocol, or with SIGTERM when there is
    // no link, and killed if it has not gone [`STOP_GRACE`] later. The signal
    // goes through the system `kill`: this crate has no unsafe code (ADR-036).
    let mut asked_at: Option<std::time::Instant> = None;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if relay.stop_requested() {
            let started = *asked_at.get_or_insert_with(|| {
                tracing::info!(target: "session", "the launcher asked for a stop");
                if !relay.forward_stop(STOP_GRACE) {
                    tracing::warn!(target: "session", "no link to pass the stop over; sending SIGTERM");
                    let _ = Command::new("kill").arg("-TERM").arg(child.id().to_string()).status();
                }
                std::time::Instant::now()
            });
            if started.elapsed() > STOP_GRACE {
                tracing::warn!(target: "session", "the runtime did not stop in time; killing it");
                let _ = child.kill();
            }
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    ended.store(true, std::sync::atomic::Ordering::SeqCst);
    // Waited for, but not without limit: a helper the runtime started can outlive
    // it with the pipes open, and the launcher would show a game that never ends.
    let deadline = std::time::Instant::now() + READERS_LINGER;
    while readers.iter().any(|r| !r.is_finished()) {
        if std::time::Instant::now() > deadline {
            tracing::warn!(target: "session", "something the runtime started still holds its output; not waiting for it");
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    let _ = linker.join();

    host::publish_core(core::CLIENT_SHUTDOWN, serde_json::Value::Null);
    for id in host::flush_core_events(Duration::from_millis(500)) {
        tracing::warn!(target: "session", "plugin {id} did not take client.shutdown in time");
    }
    dir.remove();
    if let Some(server) = &server {
        server.shut_down();
    }

    let exit_record = cfg.exit_record.clone().unwrap_or_else(|| cfg.profile.join("session").join("last-exit.json"));
    let record = json!({
        "code": status.code(),
        "signal": signal_of(&status),
        "linked": linked.load(std::sync::atomic::Ordering::SeqCst),
        "tail": tail.lock().unwrap_or_else(|e| e.into_inner()).iter().cloned().collect::<Vec<_>>(),
    });
    if let Some(parent) = exit_record.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let write = std::fs::File::create(&exit_record)
        .and_then(|mut f| f.write_all(serde_json::to_string_pretty(&record)?.as_bytes()));
    if let Err(e) = write {
        tracing::warn!(target: "session", "could not write {}: {e}", exit_record.display());
    }
    tracing::info!(target: "session", "runtime exited: {status}");
    Ok(Summary {
        exit_code: status.code(),
        linked: linked.load(std::sync::atomic::Ordering::SeqCst),
        forwarded: forwarded.load(std::sync::atomic::Ordering::SeqCst),
        plugins_started,
        stopped: relay.stop_requested(),
        exit_record,
    })
}

/// The variable a runtime reads its session directory from. Named in
/// `cordial-runtime-core`, which this crate does not link, so it is repeated
/// and a test pins the two together.
fn session_dir_env() -> &'static str {
    "CORDIAL_SESSION_DIR"
}

#[cfg(unix)]
fn signal_of(status: &std::process::ExitStatus) -> Option<i32> {
    use std::os::unix::process::ExitStatusExt;
    status.signal()
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_session_dir_variable_matches_the_runtime_core() {
        assert_eq!(super::session_dir_env(), cordial_runtime_core::SESSION_DIR_ENV);
    }

    #[test]
    fn only_the_runtimes_own_log_lines_go_unmarked() {
        let log = format!("{}  INFO ctl: controller attached", cordial_log::stamp());
        let engine = "2026-12-23T01:24:06.351Z,7.351218,de4c7800,6 [FLog::Error] Asset";
        let tail = std::sync::Arc::default();
        let input = format!("{log}\n{engine}\nrosemary: created a prefix\n");
        super::capture("runtime:err", std::io::Cursor::new(input), std::sync::Arc::clone(&tail)).join().unwrap();
        let got: Vec<String> = tail.lock().unwrap().iter().cloned().collect();
        assert_eq!(got, [log, format!("[runtime:err] {engine}"), "[runtime:err] rosemary: created a prefix".into()]);
    }

    #[test]
    fn a_line_that_is_not_utf_8_does_not_end_the_reading() {
        let tail = std::sync::Arc::default();
        let input = &b"before\r\ncaf\xe9\nafter\n"[..];
        super::capture("runtime", input, std::sync::Arc::clone(&tail)).join().unwrap();
        let got: Vec<String> = tail.lock().unwrap().iter().cloned().collect();
        assert_eq!(got, ["[runtime] before", "[runtime] caf\u{fffd}", "[runtime] after"]);
    }
}
