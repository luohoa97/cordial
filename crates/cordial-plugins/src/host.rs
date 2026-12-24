//! Launching a plugin and talking to it.
//!
//! A plugin is a Deno process. That gives two independent layers of containment
//! rather than one: Deno's own permission model, and Cordial's capability
//! broker. The Deno process is started with **no permissions at all** — no file,
//! network, environment or subprocess access — so a plugin cannot reach the
//! machine even if the broker had a hole in it. Everything it is allowed to do
//! arrives over stdio and is checked by the broker first.
//!
//! This is ADR-003 made concrete: plugins are isolated by process, and the only
//! channel is a named, brokered one.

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
/// A real host runs one thread per plugin, blocking on that plugin's own
/// stdout (see `cordial-runtime`'s `plugin_host.rs`). Delivering a published
/// event to a *subscriber* means writing to a different plugin's stdin from
/// whichever thread is serving the publisher's `events.publish` call — a
/// write that has nothing to do with that subscriber's own request/response
/// cycle and must not have to wait for one. Splitting the writable half out
/// from `Plugin` and wrapping it in a mutex is what makes that possible
/// without also having to share the read half, which only ever needs to be
/// read from the one thread that owns the `Plugin` itself.
///
/// Cheap to clone: an `Arc` around one mutex, never a duplicated file
/// descriptor.
#[derive(Clone)]
pub struct Writer(Arc<Mutex<ChildStdin>>);

impl Writer {
    fn write_line(&self, line: &str) -> std::io::Result<()> {
        // A poisoned mutex means some other write already panicked mid-line;
        // recovering the guard rather than propagating the poison lets this
        // write still land cleanly rather than every subsequent push to this
        // plugin failing forever over an unrelated panic.
        let mut stdin = self.0.lock().unwrap_or_else(|e| e.into_inner());
        stdin.write_all(line.as_bytes())?;
        stdin.write_all(b"\n")?;
        stdin.flush()
    }

    /// Deliver a [`Push`] through this handle, from whichever thread holds
    /// it — the counterpart to [`Plugin::push`] for a caller that only has
    /// the writable half. `&self` rather than `&mut self`: the mutex inside
    /// is what serialises concurrent writers, not Rust's own borrow checker,
    /// because a `Writer` is meant to be called from a thread that does not
    /// own the `Plugin` at all.
    pub fn push(&self, push: &Push) -> std::io::Result<()> {
        self.write_line(&serde_json::to_string(push).expect("Push always serialises"))
    }
}

/// What one publish achieved, as the client's `plugin_host::publish_core` reports it.
///
/// Two numbers rather than a `Result` because a publish cannot fail. Every
/// plugin entitled to the event was either handed it or was too far behind to
/// take it, and both of those are outcomes the caller may want to report and
/// neither is an error it could act on.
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
/// [`Plugin::push`] is a blocking write into a pipe: a plugin that stops reading fills it (64
/// KiB on Linux) and the caller waits indefinitely. For a platform event that is a thread the
/// client is waiting on. So the write happens on a thread of the plugin's own behind a bounded
/// queue, and an event that finds it full is **dropped and counted**.
pub struct Pump {
    tx: std::sync::mpsc::SyncSender<Push>,
    dropped: Arc<std::sync::atomic::AtomicU64>,
    /// Set when a send found the channel disconnected, which means the pump's
    /// own thread has ended -- the plugin's pipe refused a write, or the
    /// process is gone. Kept apart from a full queue because the two look
    /// identical to [`std::sync::mpsc::SyncSender::try_send`]'s caller and
    /// send a reader of the shutdown report to opposite places: one says the
    /// plugin was too slow, the other that it was not there.
    gone: Arc<std::sync::atomic::AtomicBool>,
    /// Queued but not yet written. What [`Pump::flush`] waits on.
    in_flight: Arc<std::sync::atomic::AtomicU64>,
}

/// Deep enough to absorb a burst, shallow enough that a stuck plugin is
/// noticed rather than accumulating minutes of stale events to deliver in one
/// go when it wakes up. An event nobody read for a minute is not worth
/// delivering late.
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
                    // Whatever is still queued will never be written now, and
                    // leaving it counted would make `flush` wait its entire
                    // budget on a plugin that has already gone -- which at
                    // shutdown is Cordial's exit paying for a dead process.
                    // Draining is what decrements, so it is done here rather
                    // than by letting the receiver drop with items in it.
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
            // Remembered rather than merely counted, because the shutdown
            // report is the one place anybody reads these numbers and
            // "its queue was full" sends them to the queue depth and the
            // plugin's read loop when the plugin was not slow at all.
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

    /// Wait for what is queued to reach the plugin, up to `limit`.
    ///
    /// **Without this a plugin never learns the client shut down.** Delivery is
    /// asynchronous by design, so a publish followed by an exit is a race the
    /// exit wins: the pump thread is still holding the last event when the
    /// process goes. That is fine for an observation nobody is waiting on and
    /// wrong for the final one, which is the whole point of a shutdown event.
    ///
    /// Bounded, because a plugin that has stopped reading must not be able to
    /// hold up Cordial's exit -- which would be the blocking-publish hazard
    /// arriving at the one moment it is least welcome. Returns whether the
    /// queue actually drained.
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
    /// `--no-prompt` matters as much as the absence of allow flags: without it
    /// Deno would *ask* for a permission on first use, and a plugin host has
    /// nobody to ask. With it, an attempt to touch the filesystem fails
    /// immediately instead of hanging on a prompt nothing will answer.
    pub fn spawn(id: &str, entry: &Path) -> std::io::Result<Self> {
        Self::spawn_with(id, entry, false)
    }

    /// As [`Plugin::spawn`], with Deno's `--watch` when `reload` is set.
    ///
    /// Only unpacked plugins get it -- see `manifest::unpacked_dirs`. An
    /// installed one does not change under a running client, so watching it is
    /// a thread doing nothing, and a `.tar.zst` being replaced mid-session is
    /// an install rather than an edit.
    pub fn spawn_with(id: &str, entry: &Path, reload: bool) -> std::io::Result<Self> {
        // A third layer under the two above, when the host can enforce one. It
        // does not replace either: a sub-sandbox only ever subtracts from what
        // Cordial holds, so every effect is still performed by the broker. See
        // `crate::sandbox`, which says so at length because "we sandbox now" is
        // the argument someone will use to justify handing a plugin an fd.
        //
        // Absence is a downgrade rather than a hole -- the Deno process still
        // has no permissions at all -- so a missing `bwrap` does not stop a
        // plugin running. It is said out loud instead, because a layer nobody
        // can tell is missing is one nobody notices went away.
        // Nothing below can work without the interpreter, and under `bwrap`
        // the spawn would succeed anyway -- see `sandbox::interpreter_present`.
        // Failing here, with the kind the caller checks for, is what makes the
        // "started" line honest and puts the reason in Settings.
        if !crate::sandbox::interpreter_present() {
            return Err(std::io::Error::new(std::io::ErrorKind::NotFound, "deno is not on PATH"));
        }
        let sandbox = crate::sandbox::available();
        crate::sandbox::check_interpreter(sandbox)?;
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
    /// Capped at [`MAX_REQUEST_LINE`]: a bare `read_line` keeps growing its
    /// buffer until a newline arrives, so a plugin holding no capability at all
    /// could write without one and grow the client until the OOM killer picked
    /// something. Over the cap is an error, which ends the serving loop.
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

    /// Deliver a message the plugin did not ask for in this call — a
    /// lifecycle event, or another plugin's published event arriving for a
    /// subscriber. See [`Push`] for how a plugin tells this apart from a
    /// reply to one of its own requests.
    pub fn push(&mut self, push: &Push) -> std::io::Result<()> {
        self.writer.write_line(&serde_json::to_string(push).expect("Push always serialises"))
    }

    /// A cloneable handle to this plugin's stdin, for a host that wants to
    /// push to it from a thread other than the one reading its stdout — see
    /// [`Writer`].
    pub fn writer(&self) -> Writer {
        self.writer.clone()
    }

    /// This process's pid, for a caller that wants to signal it from outside
    /// without taking `&mut Plugin` -- the hot-swap reconciler in
    /// `cordial-runtime::plugin_host` is the one that exists for. `Plugin`
    /// itself is moved into the thread that serves it at spawn time (see
    /// `plugin_host::start_all`), so nothing outside that thread can reach
    /// `kill()` on it directly; a bare pid is `Copy` and costs nothing to keep
    /// alongside it in a shared map instead.
    pub fn pid(&self) -> u32 {
        self.child.id()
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

    /// A cloned [`Writer`] really does deliver to the same process, from a
    /// thread that never reads that process's stdout at all.
    ///
    /// This is the property `cordial-runtime`'s real host depends on: one
    /// thread blocks reading a plugin's own requests, and a *different*
    /// plugin's publish has to be able to push into this one's stdin without
    /// waiting for that read loop to be between requests. Proven against a
    /// real Deno process rather than a mock, because the property in question
    /// is about `ChildStdin` actually being safe to write from two threads
    /// through one mutex — a unit test with a fake writer would not exercise
    /// that at all.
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

    /// bwrap arms `--die-with-parent` in its inner process some milliseconds
    /// after it starts, so a kill inside that window used to leave the whole
    /// sandbox running. End of stream is the check: whatever survives holds the
    /// write end of the plugin's stdout.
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
