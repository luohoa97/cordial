//! Launching a plugin and talking to it.
//!
//! A plugin is a Deno process started with **no permissions at all** (no file, network,
//! environment or subprocess access), so there are two independent layers: Deno's and Cordial's
//! broker. Everything it may do arrives over stdio and is checked first (ADR-003).

use crate::broker::Broker;
use crate::protocol::{required_capability, Push, Request, Response};
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::{Arc, Mutex};

/// The longest request line a plugin may send, newline included. Four times
/// the 1 MiB `settings.set` accepts (`settings::MAX_BYTES`), so no request the
/// broker would take comes near it.
pub const MAX_REQUEST_LINE: u64 = 4 * 1024 * 1024;

/// A plugin's stdin, shareable across threads.
///
/// Publishing an event means writing to a *subscriber's* stdin from whichever thread serves the
/// publisher, without waiting for the thread blocked reading the subscriber's stdout. Cheap to
/// clone: an `Arc` around one mutex.
#[derive(Clone)]
pub struct Writer(Arc<Mutex<ChildStdin>>);

impl Writer {
    fn write_line(&self, line: &str) -> std::io::Result<()> {
        // A poisoned mutex only means another write panicked. Recovering it keeps later pushes to
        // this plugin working.
        let mut stdin = self.0.lock().unwrap_or_else(|e| e.into_inner());
        stdin.write_all(line.as_bytes())?;
        stdin.write_all(b"\n")?;
        stdin.flush()
    }

    /// [`Plugin::push`] for a caller holding only the writable half, from any thread.
    pub fn push(&self, push: &Push) -> std::io::Result<()> {
        self.write_line(&serde_json::to_string(push).expect("Push always serialises"))
    }
}

/// What one publish achieved. Not a `Result`, because a publish cannot fail: each entitled plugin
/// was handed the event or was too far behind to take it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Delivered {
    pub sent: usize,
    /// Plugins that did not take it: the queue was full, or the plugin has
    /// gone. See [`Pump`] for why this is a number rather than a stall, and
    /// [`Pump::plugin_gone`] for telling the two apart.
    pub dropped: usize,
}

/// A plugin's own delivery queue, so publishing never blocks the publisher.
///
/// [`Plugin::push`] blocks on a pipe that a plugin which stops reading fills (64 KiB), and for a
/// platform event the waiting thread is the client's. So a thread per plugin writes from a bounded
/// queue, and an event that finds it full is **dropped and counted**.
pub struct Pump {
    tx: std::sync::mpsc::SyncSender<Push>,
    dropped: Arc<std::sync::atomic::AtomicU64>,
    /// Set when a send found the pump's thread gone (the pipe refused a write, or the process
    /// ended). Kept apart from a full queue so the shutdown report can tell "too slow" from "not
    /// there".
    gone: Arc<std::sync::atomic::AtomicBool>,
    /// Queued but not yet written. What [`Pump::flush`] waits on.
    in_flight: Arc<std::sync::atomic::AtomicU64>,
}

/// Deep enough for a burst, shallow enough that a stuck plugin does not get minutes of stale
/// events at once.
const QUEUE_DEPTH: usize = 256;

impl Pump {
    pub fn start(writer: Writer) -> Pump {
        let (tx, rx) = std::sync::mpsc::sync_channel::<Push>(QUEUE_DEPTH);
        let in_flight = Arc::new(std::sync::atomic::AtomicU64::new(0));
        let counter = in_flight.clone();
        std::thread::spawn(move || {
            // Ends when the Sender is dropped, which happens when the Plugin
            // does. A write error ends it too: the plugin is gone, and
            // retrying into a closed pipe would spin.
            while let Ok(push) = rx.recv() {
                let failed = writer.push(&push).is_err();
                counter.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                if failed {
                    // Drain and uncount what will never be written, or `flush` would spend its
                    // whole budget at exit waiting on a dead plugin.
                    for _ in rx.try_iter() {
                        counter.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                    }
                    break;
                }
            }
        });
        Pump {
            tx,
            dropped: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            gone: Arc::new(std::sync::atomic::AtomicBool::new(false)),
            in_flight,
        }
    }

    /// Queue `push`, or count a drop. Never blocks.
    pub fn offer(&self, push: Push) -> bool {
        // Counted before the send, so a flush racing an offer waits for it
        // rather than missing it. An over-count is corrected below.
        self.in_flight.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        let outcome = self.tx.try_send(push);
        if let Err(std::sync::mpsc::TrySendError::Disconnected(_)) = outcome {
            // Remembered for the shutdown report, which would otherwise blame a full queue.
            self.gone.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        match outcome {
            Ok(()) => true,
            Err(_) => {
                self.in_flight.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
                self.dropped.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                false
            }
        }
    }

    /// Everything this plugin did not receive, whatever the reason.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Whether any of that was because the plugin had stopped reading rather
    /// than fallen behind. See `gone`.
    pub fn plugin_gone(&self) -> bool {
        self.gone.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Wait for what is queued to reach the plugin, up to `limit`; returns whether it drained.
    ///
    /// Without this a publish followed by exit loses the last event, so a plugin would never hear
    /// of the shutdown. Bounded, so one that has stopped reading cannot hold up the exit.
    pub fn flush(&self, limit: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + limit;
        while self.in_flight.load(std::sync::atomic::Ordering::Acquire) > 0 {
            if std::time::Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        true
    }
}

pub struct Plugin {
    pub id: String,
    child: Child,
    writer: Writer,
    stdout: BufReader<ChildStdout>,
}

impl Plugin {
    /// Start a plugin from an entry module.
    ///
    /// Run with `--no-prompt` as well as no allow flags: Deno would otherwise ask on first use and
    /// hang, since nothing can answer.
    pub fn spawn(id: &str, entry: &Path) -> std::io::Result<Self> {
        Self::spawn_with(id, entry, false)
    }

    /// As [`Plugin::spawn`], with Deno's `--watch` when `reload` is set, which only unpacked
    /// plugins get (`manifest::unpacked_dirs`).
    pub fn spawn_with(id: &str, entry: &Path, reload: bool) -> std::io::Result<Self> {
        // The OS layer under Deno and the broker, when the host has one. It only subtracts and
        // replaces neither (see `crate::sandbox`), and its absence does not stop a plugin.
        //
        // The interpreter is checked first because under `bwrap` the spawn succeeds without it,
        // and failing here is what keeps the "started" line honest.
        if !crate::sandbox::interpreter_present() {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "deno is not on PATH"));
        }
        let sandbox = crate::sandbox::available();
        crate::sandbox::check_interpreter(sandbox)?;
        crate::sandbox::check_imports(entry)?;
        tracing::debug!(target: "plugins", "plugin {id}: {}", sandbox.describe());
        if reload {
            // Said, because a plugin restarting on its own is behaviour
            // somebody will otherwise attribute to a crash.
            tracing::info!(target: "plugins", "plugin {id}: reloading on change (Deno --watch)");
        }
        let mut child = crate::sandbox::command(sandbox, entry, reload)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()?;
        let stdin = child.stdin.take().expect("stdin was piped");
        let stdout = BufReader::new(child.stdout.take().expect("stdout was piped"));
        Ok(Plugin { id: id.to_string(), child, writer: Writer(Arc::new(Mutex::new(stdin))), stdout })
    }

    /// Read one request from the plugin. `None` at end of stream.
    ///
    /// Capped at [`MAX_REQUEST_LINE`]: a bare `read_line` grows until a newline, so a plugin with
    /// no capability at all could exhaust the client's memory. Over the cap is an error, which
    /// ends the serving loop.
    pub fn next_request(&mut self) -> Option<Result<Request, String>> {
        use std::io::Read;
        let mut line = String::new();
        match (&mut self.stdout).take(MAX_REQUEST_LINE + 1).read_line(&mut line) {
            Ok(0) => None,
            Ok(n) if n as u64 > MAX_REQUEST_LINE => {
                Some(Err(format!("a request line ran past {MAX_REQUEST_LINE} bytes")))
            }
            Ok(_) => Some(serde_json::from_str(line.trim()).map_err(|e| e.to_string())),
            Err(e) => Some(Err(e.to_string())),
        }
    }

    pub fn reply(&mut self, response: &Response) -> std::io::Result<()> {
        self.writer.write_line(&serde_json::to_string(response).expect("Response always serialises"))
    }

    /// Deliver a message the plugin did not ask for, such as a lifecycle or published event. See
    /// [`Push`].
    pub fn push(&mut self, push: &Push) -> std::io::Result<()> {
        self.writer.write_line(&serde_json::to_string(push).expect("Push always serialises"))
    }

    /// A cloneable handle to this plugin's stdin, for a host that wants to
    /// push to it from a thread other than the one reading its stdout — see
    /// [`Writer`].
    pub fn writer(&self) -> Writer {
        self.writer.clone()
    }

    /// This process's pid, so the hot-swap reconciler can signal it while the `Plugin` itself has
    /// moved into the thread that serves it.
    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Whether the plugin ended by itself and without an error, asked once its stdout has closed.
    /// The exit follows within moments. One that lives on after closing it has not ended.
    ///
    /// Not `try_wait`, which would free the pid that [`Plugin::kill`] is about to signal.
    pub fn finished(&self) -> bool {
        use rustix::process::{waitid, Pid, WaitId, WaitIdOptions};
        let Some(pid) = Pid::from_raw(self.child.id() as i32) else { return false };
        for _ in 0..50 {
            let look = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
            match waitid(WaitId::Pid(pid), look) {
                Ok(Some(status)) => return status.exit_status() == Some(0),
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
                Err(_) => return false,
            }
        }
        false
    }

    /// Takes the whole sandbox with it: see [`kill_process_group`].
    pub fn kill(&mut self) {
        kill_process_group(self.child.id());
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// Send `SIGKILL` to `pid`, its children and the process group it may lead, ignoring the results.
///
/// **The pid alone is not enough.** The pid `Command::spawn` returns is the outer bwrap, and
/// `--die-with-parent` only takes the rest of the tree with it once the inner fork has armed it,
/// some milliseconds after the start. Killed before that, the inner bwrap and Deno ran on,
/// holding the plugin's pipes. So the outer is stopped first, which keeps it from forking between
/// the listing and the kill, and its children are killed by pid: the group signal cannot reach
/// them on a bwrap that leaves the outer in Cordial's group. See
/// [ADR-038](../../../docs/adr/ADR-038-plugin-hot-swap.md).
///
/// The only failures are ESRCH and EPERM, both ignored. If `pid` will not fit a `Pid` all are
/// skipped; `plugin_host::reconcile_tick` retries through `Shared::stopping`.
pub fn kill_process_group(pid: u32) {
    use rustix::process::{kill_process, waitid, Pid, Signal, WaitId, WaitIdOptions};
    let Some(outer) = Pid::from_raw(pid as i32) else { return };
    let _ = kill_process(outer, Signal::STOP);
    // The stop is not instant, so wait for it. `NOWAIT` leaves the exit status to whoever
    // holds the `Child`, and for a process that is not ours this returns at once.
    let _ = waitid(WaitId::Pid(outer), WaitIdOptions::STOPPED | WaitIdOptions::EXITED | WaitIdOptions::NOWAIT);
    // bwrap has one thread, so the main thread's list is all of its children.
    let children = std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children")).unwrap_or_default();
    for child in children.split_whitespace().filter_map(|c| c.parse().ok().and_then(Pid::from_raw)) {
        let _ = kill_process(child, Signal::KILL);
    }
    let _ = kill_process(outer, Signal::KILL);
    let _ = rustix::process::kill_process_group(outer, Signal::KILL);
}

/// `std::process::Child` is not killed on drop. A plugin that reads its stdin exits on EOF
/// anyway, but one that never reads would be left running with nothing watching it, including
/// when a panic unwinds past an explicit `kill()`.
impl Drop for Plugin {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Decide what a request gets, without performing any effect.
///
/// Kept separate from dispatch so the decision is testable on its own, and so
/// the check cannot be accidentally skipped by a future handler that forgets to
/// call it — a handler receives an already-authorised request or nothing.
pub fn authorise(broker: &mut Broker, plugin: &str, req: &Request) -> Result<(), Response> {
    match required_capability(&req.method) {
        None => Err(Response::Error { id: req.id, message: format!("unknown method {:?}", req.method) }),
        Some(cap) if !broker.allows(plugin, cap) => {
            Err(Response::Denied { id: req.id, capability: cap.name().to_string() })
        }
        Some(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::capability::Capability;

    fn req(method: &str) -> Request {
        Request { id: 1, method: method.into(), params: serde_json::Value::Null }
    }

    /// The real host pushes into a plugin's stdin while another thread blocks reading its
    /// requests. Proven against a real Deno process, because a fake writer would not test
    /// `ChildStdin` shared through the mutex.
    #[test]
    fn a_cloned_writer_pushes_into_the_same_process_from_a_different_thread() {
        if std::process::Command::new("deno").arg("--version").output().is_err() {
            eprintln!("skipping: deno is not installed");
            return;
        }
        let entry = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/events_subscriber.ts");
        let mut plugin = Plugin::spawn("writer-clone-test", &entry).expect("deno should start");

        // The clone is what a publishing plugin's own serving thread would
        // hold — never the `Plugin` itself, which stays owned by the thread
        // reading this process's stdout below.
        let writer = plugin.writer();
        std::thread::spawn(move || {
            let _ = writer.write_line(
                &serde_json::to_string(&Push {
                    event: "cross-thread/proof".into(),
                    payload: serde_json::json!({"from": "another thread"}),
                })
                .unwrap(),
            );
        });

        let mut logs = Vec::new();
        while let Some(Ok(req)) = plugin.next_request() {
            if req.method == "log.write" {
                logs.push(req.params["message"].as_str().unwrap_or_default().to_string());
                plugin.reply(&Response::Ok { id: req.id, result: serde_json::Value::Null }).unwrap();
                break;
            }
            // The fixture's own `events.subscribe` call; not answering it is
            // fine, since the pushed message arrives on an independent code
            // path in the fixture's event loop and does not wait for a reply.
        }
        plugin.kill();

        let joined = logs.join("\n");
        assert!(joined.contains("push: cross-thread/proof"), "got:\n{joined}");
        assert!(joined.contains(r#""from":"another thread""#), "got:\n{joined}");
    }

    /// Kills inside the window before bwrap arms `--die-with-parent`. End of stream is the check:
    /// any survivor holds the write end of the plugin's stdout.
    #[test]
    fn a_plugin_killed_while_its_sandbox_is_starting_leaves_nothing_running() {
        if std::process::Command::new("deno").arg("--version").output().is_err() {
            eprintln!("skipping: deno is not installed");
            return;
        }
        let entry = std::env::temp_dir().join(format!("cordial-early-kill-{}.ts", std::process::id()));
        // Outlives the wait below, and ends by itself so a failure here does not
        // leave the test run's output held open.
        std::fs::write(&entry, "setTimeout(() => {}, 20_000);\n").unwrap();
        for i in 0..40u64 {
            let mut plugin = Plugin::spawn("early-kill", &entry).expect("deno should start");
            std::thread::sleep(std::time::Duration::from_micros(i * 250));
            plugin.kill();
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || tx.send(plugin.next_request().is_none()));
            assert_eq!(
                rx.recv_timeout(std::time::Duration::from_secs(5)),
                Ok(true),
                "kill {i}: something in the sandbox was still running 5s later"
            );
        }
        let _ = std::fs::remove_file(&entry);
    }

    /// A plugin is a process the user installed, not one they audited, and the
    /// host reading its stdout lives in the client. Peak RSS is process-wide,
    /// so this is only meaningful run on its own (`--exact`).
    #[test]
    fn a_line_with_no_end_is_refused_without_being_buffered_whole() {
        if std::process::Command::new("deno").arg("--version").output().is_err() {
            eprintln!("skipping: deno is not installed");
            return;
        }
        let peak = || {
            let status = std::fs::read_to_string("/proc/self/status").unwrap();
            let line = status.lines().find(|l| l.starts_with("VmHWM:")).unwrap().to_string();
            line.split_whitespace().nth(1).unwrap().parse::<u64>().unwrap() / 1024
        };
        let entry = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/endless_line.ts");
        let mut plugin = Plugin::spawn("endless-line", &entry).expect("deno should start");
        let before = peak();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let got = plugin.next_request();
            plugin.kill();
            let _ = tx.send(got.map(|r| r.is_err()));
        });
        let got = rx.recv_timeout(std::time::Duration::from_secs(30));
        let grew = peak().saturating_sub(before);
        println!("peak RSS grew by {grew} MiB");
        assert_eq!(got, Ok(Some(true)), "next_request should refuse the line, not keep reading it");
        assert!(grew < 64, "the host buffered {grew} MiB of one line");
    }

    #[test]
    fn an_authorised_call_passes() {
        let mut b = Broker::new();
        b.grant("p", [Capability::FlagsRead]);
        assert!(authorise(&mut b, "p", &req("flags.list")).is_ok());
    }

    #[test]
    fn an_unauthorised_call_is_denied_by_name() {
        let mut b = Broker::new();
        b.grant("p", [Capability::FlagsRead]);
        match authorise(&mut b, "p", &req("flags.set")) {
            Err(Response::Denied { capability, .. }) => assert_eq!(capability, "flags.write"),
            other => panic!("expected a denial, got {other:?}"),
        }
    }

    #[test]
    fn an_unknown_method_is_an_error_not_a_denial() {
        // A typo must not look like a missing permission, or the author goes
        // hunting for a capability that was never the problem.
        let mut b = Broker::new();
        b.grant("p", Capability::all().iter().copied());
        match authorise(&mut b, "p", &req("flags.nonsense")) {
            Err(Response::Error { message, .. }) => assert!(message.contains("unknown method")),
            other => panic!("expected an error, got {other:?}"),
        }
    }
}
