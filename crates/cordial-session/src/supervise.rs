//! One game: start plugins, start the runtime, connect, forward, wait.

use crate::env::SessionEnv;
use crate::events::{core_event_for, Tracker};
use cordial_plugin_host as host;
use cordial_plugins::core_events as core;
use cordial_runtime_link::{self as link, OpenOptions, SessionDir};
use serde_json::json;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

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
    pub exit_record: PathBuf,
}

fn say(line: &str) {
    println!("[session] {line}");
}

/// Copy a child's stream to our own stdout, prefixed, keeping a tail.
fn capture(name: &'static str, stream: impl std::io::Read + Send + 'static, tail: Arc<Mutex<VecDeque<String>>>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        for line in BufReader::new(stream).lines().map_while(Result::ok) {
            println!("[{name}] {line}");
            let mut t = tail.lock().unwrap_or_else(|e| e.into_inner());
            if t.len() == TAIL_LINES {
                t.pop_front();
            }
            t.push_back(format!("[{name}] {line}"));
        }
    })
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
    say(&format!("{plugins_started} plugin(s) running"));

    // The runtime's own session directory, which the session makes so the
    // runtime need not know a launcher exists (`CORDIAL_SESSION_DIR`).
    let dir = SessionDir::create(&cfg.profile)?;
    let mut command = Command::new(program);
    command
        .args(args)
        .env(session_dir_env(), &dir.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", Path::new(program).display())))?;
    say(&format!("runtime started, pid {}", child.id()));

    let tail = Arc::new(Mutex::new(VecDeque::new()));
    let mut readers = Vec::new();
    if let Some(o) = child.stdout.take() {
        readers.push(capture("runtime", o, tail.clone()));
    }
    if let Some(e) = child.stderr.take() {
        readers.push(capture("runtime:err", e, tail.clone()));
    }

    host::publish_core(core::CLIENT_LAUNCH, json!({ "profile": cfg.profile.file_name().map(|n| n.to_string_lossy().into_owned()) }));

    // Connect on a thread: the runtime may take a long while to load and the
    // wait below must notice it exiting meanwhile.
    let forwarded = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let linked = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let linker = {
        let (dir, tracker, forwarded, linked) = (dir.clone(), tracker.clone(), forwarded.clone(), linked.clone());
        let expect = cfg.expect_id.clone();
        let within = cfg.connect_within;
        std::thread::spawn(move || {
            let forward = {
                let (tracker, forwarded) = (tracker.clone(), forwarded.clone());
                Arc::new(move |ev: &cordial_protocol::Event| {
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
            let opened = link::open_with_retry(&dir.dir, make, within, Duration::from_millis(200), || false);
            match opened {
                Ok(l) => {
                    linked.store(true, std::sync::atomic::Ordering::SeqCst);
                    let est = l.established();
                    say(&format!("linked to {} {} over {}", est.runtime.id, est.runtime.version, est.protocol));
                    // What was said before this connection existed arrives as
                    // the snapshot, not as events.
                    let snap = l.snapshot();
                    if let Some(v) = snap.engine_version {
                        host::publish_core(core::ENGINE_VERSION, json!({ "version": v.version }));
                    }
                    if est.caps.is_empty() {
                        say("the runtime offers no capabilities");
                    }
                    // Hold the link until the runtime ends it.
                    while l.alive() {
                        std::thread::sleep(Duration::from_millis(250));
                    }
                }
                Err(e) => say(&format!("no link to the runtime ({e}); plugins get client.launch and client.shutdown only")),
            }
        })
    };

    let status = child.wait()?;
    for r in readers {
        let _ = r.join();
    }
    let _ = linker.join();

    host::publish_core(core::CLIENT_SHUTDOWN, serde_json::Value::Null);
    for id in host::flush_core_events(Duration::from_millis(500)) {
        say(&format!("plugin {id} did not take client.shutdown in time"));
    }
    dir.remove();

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
    let write = std::fs::File::create(&exit_record).and_then(|mut f| f.write_all(serde_json::to_string_pretty(&record)?.as_bytes()));
    if let Err(e) = write {
        say(&format!("could not write {}: {e}", exit_record.display()));
    }
    say(&format!("runtime exited: {status}"));
    Ok(Summary {
        exit_code: status.code(),
        linked: linked.load(std::sync::atomic::Ordering::SeqCst),
        forwarded: forwarded.load(std::sync::atomic::Ordering::SeqCst),
        plugins_started,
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
}
