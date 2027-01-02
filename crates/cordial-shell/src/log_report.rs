//! Log reports (ADR-101), off unless turned on at the bottom of Settings >
//! General: when Cordial starts, a filtered copy of each earlier session's log
//! goes to Aptabase's error endpoint. [`Report::read`] decides all of its text.
//!
//! At the next start and not when a game ends, because the launcher quits with
//! the last game, and so that a launcher that crashed is reported too.
//!
//! The session file is redacted for somebody who chooses to attach it. This is
//! sent unread, so it is an allowlist: a line that [`line_kept`] does not know
//! is left out, the engine's and the games' among them.

use crate::shell_config::ShellConfig;
use crate::usage::{self, Machine};
use cordial_host_core::cause;
use cordial_shell::log_export::{Identity, Redactor};
use cordial_shell::{network, profile, session_log, startup_watch};
use libadwaita::glib;
use serde_json::{json, Value};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

const ENDPOINT: &str = "https://eu.aptabase.com/api/v0/error";

/// Aptabase refuses a report with more than 5,000 characters in the first or
/// 10,000 in the second, which holds the log compressed.
const SUMMARY: usize = 4_900;
const LOG: usize = 9_900;
/// Reports one PC may send in a day: on sessions that went well or only warned,
/// and on crashes, freezes and failed starts, Cordial's own among them. Aptabase
/// allows the project 10,000 a month.
const A_DAY: [u32; 2] = [1, 10];
/// Lines kept from the beginning, with the versions and graphics card, and before
/// each crash, freeze or stop, when a log is too long even compressed.
const LOG_START: usize = 60;
const LOG_BEFORE: usize = 30;
/// The most of one line in the summary. A list of threads can be far longer.
const SUMMARY_LINE: usize = 300;

/// Log targets (ADR-075) whose lines are about the machine and Cordial. Before
/// adding one, read what it prints: not here are the ones that name a game, a
/// server, a page or an account, or that print what a plugin says.
const TARGETS: &[&str] = &[
    "audio", "battery", "cordial", "display", "flags", "gamemode", "graphics", "health", "input", "launch", "linker",
    "looper", "secrets", "startup", "vulkan", "wayland", "window", "xr",
];

/// Lines that held a server's or a place's id, a sound device's name, a flag's value,
/// a dialog's text or a display's name up to 0.37.8. What replaced them does not, but
/// the first start after an update sends a session of the older version.
const NAMED_IN_0_37_8: &[&str] = &[
    "asking for server ",
    "arrived: placeId ",
    "deep link to place ",
    "join box: place ",
    "device '",
    "device set to '",
    "sink '",
    "source '",
    "stream(s) re-linked",
    "could not open PCM \"",
    "would not take float32",
    "per period, on \"",
    "frames per burst, on ",
    " (overrides ",
    " is a bare number",
    "Roblox could not start: ",
    "Could not close the other client: ",
    "Cordial could not delete that profile: ",
    "Cordial could not open that profile: ",
    "The account was not signed in: ",
    "Your browser could not be opened: ",
    " Environment: GDK_BACKEND=",
    "its check command could not be run: ",
];

/// This session as one to be reported.
struct Session {
    /// The file beside the log that says so. Locked while this launcher runs,
    /// so that no other one sends half a session.
    mark: Option<File>,
    /// The profiles Play was pressed on, one a line in `mark`.
    profiles: Vec<String>,
}

fn this_session() -> MutexGuard<'static, Session> {
    static SESSION: Mutex<Session> = Mutex::new(Session { mark: None, profiles: Vec::new() });
    SESSION.lock().unwrap_or_else(|e| e.into_inner())
}

/// Mark this session, and send the marked ones that are over. Off the main
/// thread, as [`usage::count`] is.
pub fn start(config: &ShellConfig) {
    if !usage::counted_here() {
        return;
    }
    let (on, profile) = (config.send_logs, config.profile.clone());
    let spawned = std::thread::Builder::new().name("log-report".into()).spawn(move || {
        note(on);
        if !on {
            return;
        }
        match send_due(&profile) {
            Ok(0) => {}
            Ok(sent) => tracing::info!(target: "usage", "log reports sent on earlier sessions: {sent}"),
            Err(why) => {
                tracing::info!(target: "usage", "a log report was not sent and is kept for the next start: {why}")
            }
        }
    });
    if let Err(why) = spawned {
        tracing::info!(target: "usage", "no log reports sent: {why}");
    }
}

/// Mark this session as one to send once it is over, or withdraw every mark.
/// Called at the start and when the switch is flipped, so that a session which
/// ran with the switch off is never sent.
pub fn note(on: bool) {
    let mut session = this_session();
    let done = if on { mark(&mut session) } else { withdraw(&mut session) };
    if let Err(why) = done {
        tracing::warn!(target: "usage", "could not change which sessions are reported: {why}");
    }
}

/// Note that Play was pressed on `profile`, whose VPN the report then has to go by.
pub fn ran(profile: &str) {
    let mut session = this_session();
    if session.profiles.iter().any(|known| known == profile) {
        return;
    }
    session.profiles.push(profile.to_string());
    if let Some(Err(why)) = session.mark.as_mut().map(|mark| writeln!(mark, "{profile}")) {
        tracing::warn!(target: "usage", "could not note a profile for the log report: {why}");
    }
}

/// How [`could_not_start`] begins, after the level and target.
const COULD_NOT_START: &str = "could not start: ";

/// Say in the log that Play started no game, which is reported even if none runs.
/// `step` is what failed. Of `why` only its [`cause`] is said. A VPN that is down is
/// the profile's own rule at work, and no failure.
pub fn could_not_start(step: &'static str, why: &str) {
    let cause = cause::of(why);
    if cause != cause::VPN {
        tracing::warn!(target: "launch", "{COULD_NOT_START}{step} ({cause})");
    }
}

fn mark(session: &mut Session) -> std::io::Result<()> {
    if session.mark.is_some() {
        return Ok(());
    }
    let Some(log) = session_log::current_file() else { return Ok(()) };
    let mut file = File::options().create(true).append(true).mode(0o600).open(mark_of(&log))?;
    file.try_lock()?;
    for profile in &session.profiles {
        writeln!(file, "{profile}")?;
    }
    session.mark = Some(file);
    Ok(())
}

fn withdraw(session: &mut Session) -> std::io::Result<()> {
    session.mark = None;
    let marks = session_log::logs_dir().map(|dir| session_log::session_files(&dir)).unwrap_or_default();
    for mark in marks.iter().map(|log| mark_of(log)).filter(|mark| mark.exists()) {
        std::fs::remove_file(mark)?;
    }
    match session_log::logs_dir().map(|dir| std::fs::remove_file(launches_path(&dir))) {
        Some(Err(why)) if why.kind() != std::io::ErrorKind::NotFound => Err(why),
        _ => Ok(()),
    }
}

/// Where the sessions that no sent report has counted yet are kept, as two numbers.
fn launches_path(logs: &Path) -> PathBuf {
    logs.with_file_name("log-report-launches")
}

/// The kept numbers with one more session added: how many, and how many of them
/// failed. Not written back: that is for whoever drops the session.
fn one_more_launch(path: &Path, failed: bool) -> (u32, u32) {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut words = text.split_whitespace().map(|n| n.parse().unwrap_or(0));
    let (launches, failures): (u32, u32) = (words.next().unwrap_or(0), words.next().unwrap_or(0));
    (launches.saturating_add(1), failures.saturating_add(u32::from(failed)))
}

fn mark_of(log: &Path) -> PathBuf {
    log.with_extension("log.due")
}

/// Send every marked session that is over, and say how many went. One that
/// could not be sent keeps its mark, and is tried at each start until
/// `session_log` deletes the log. `selected` is the profile in use now.
fn send_due(selected: &str) -> Result<usize, String> {
    let logs = session_log::logs_dir().ok_or("no log folder")?;
    // Several launchers started at once must not send the same one.
    let count = logs.with_file_name("log-reports");
    let Some(_claim) = usage::claim(&count).map_err(|e| e.to_string())? else { return Ok(0) };
    let day = glib::DateTime::now_utc().and_then(|now| now.format("%Y-%m-%d")).map_err(|e| e.to_string())?;
    let mut today = Today::read(count, day.into());
    send_marked(&logs, |log, profiles| {
        let Some(report) = Report::read(&log, Identity::here()) else { return Ok(false) };
        let unreported = launches_path(&logs);
        let launches = one_more_launch(&unreported, report.problem());
        if today.full(report.problem()) {
            // Dropped, but counted by the next report that goes.
            std::fs::write(&unreported, format!("{} {}", launches.0, launches.1))
                .map_err(|e| format!("could not write {}: {e}", unreported.display()))?;
            return Ok(false);
        }
        // As for the usage count: a profile that must not be seen without its
        // VPN is not to be given away by the launcher (ADR-016).
        for name in profiles.lines().chain([selected]) {
            let dir = profile::dir(name).map_err(|e| e.to_string())?;
            if !network::passes_within(&dir, Duration::from_secs(10)) {
                return Err("a profile's VPN is not up".into());
            }
        }
        let body = report.body(&Machine::here(), &report.id(), launches);
        write_copy(&logs.with_file_name("last-log-report.txt"), &body, &report.log)?;
        // Before sending, so that a count that cannot be written means no report
        // rather than one too many at every start.
        today.add(report.problem(), 1)?;
        if let Err(why) = usage::post(ENDPOINT, &body) {
            today.add(report.problem(), -1)?;
            return Err(why);
        }
        // Counted now. Not there unless a session was dropped.
        let _ = std::fs::remove_file(&unreported);
        Ok(true)
    })
}

/// How many reports went today, of each kind in [`A_DAY`].
struct Today {
    path: PathBuf,
    day: String,
    sent: [u32; 2],
}

impl Today {
    fn read(path: PathBuf, day: String) -> Today {
        let text = std::fs::read_to_string(&path).unwrap_or_default();
        let mut words = text.split_whitespace();
        let same = words.next() == Some(&day);
        let sent = [(); 2].map(|()| words.next().filter(|_| same).and_then(|n| n.parse().ok()).unwrap_or(0));
        Today { path, day, sent }
    }

    fn full(&self, problem: bool) -> bool {
        self.sent[usize::from(problem)] >= A_DAY[usize::from(problem)]
    }

    fn add(&mut self, problem: bool, change: i32) -> Result<(), String> {
        let sent = &mut self.sent[usize::from(problem)];
        *sent = sent.saturating_add_signed(change);
        std::fs::write(&self.path, format!("{} {} {}", self.day, self.sent[0], self.sent[1]))
            .map_err(|e| format!("could not write {}: {e}", self.path.display()))
    }
}

/// Give `send` the log and the profiles of every marked session in `logs` that
/// is over. The mark goes if it answers, and stays if it fails.
fn send_marked(logs: &Path, mut send: impl FnMut(String, &str) -> Result<bool, String>) -> Result<usize, String> {
    let (mut sent, mut failed) = (0, None);
    for log in session_log::session_files(logs) {
        let mark = mark_of(&log);
        let Ok(mut file) = File::open(&mark) else { continue };
        if file.try_lock().is_err() {
            continue;
        }
        let mut profiles = String::new();
        let done = file.read_to_string(&mut profiles).and_then(|_| read_session(&log)).map_err(|e| e.to_string());
        match done.and_then(|text| send(text, &profiles)) {
            Ok(reported) => {
                sent += usize::from(reported);
                std::fs::remove_file(&mark).map_err(|e| format!("could not remove {}: {e}", mark.display()))?;
            }
            Err(why) => failed = Some(why),
        }
    }
    failed.map_or(Ok(sent), Err)
}

/// What the last report said, for whoever wants to check. As private as the
/// session logs it comes from.
fn write_copy(path: &Path, body: &Value, log: &str) -> Result<(), String> {
    let summary = body["errorMessage"].as_str().unwrap_or_default();
    let write = || {
        let mut file = File::options().create(true).truncate(true).write(true).mode(0o600).open(path)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        write!(file, "{summary}\n\nThe log, sent compressed:\n{log}\n")
    };
    write().map_err(|e| format!("could not write {}: {e}", path.display()))
}

/// A session's log, after the beginning that was kept if it grew too long.
fn read_session(log: &Path) -> std::io::Result<String> {
    let mut bytes = std::fs::read(log.with_extension("log.start")).unwrap_or_default();
    File::open(log)?.take(32 * 1024 * 1024).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// What a session's log comes down to.
struct Report {
    /// What Aptabase groups by.
    kind: String,
    crashed: bool,
    version: String,
    problems: Vec<(String, u32)>,
    log: String,
    /// `log` as it is sent: gzip, then base64.
    packed: String,
}

impl Report {
    /// `None` for a launcher that ran no game, did not fail to start one, opened its
    /// window in time and did not crash. A warning alone is not enough: one printed at
    /// every start would use up what Aptabase allows.
    fn read(log: &str, identity: Identity) -> Option<Report> {
        let mut redactor = Redactor::new(identity);
        redactor.learn(log);
        let mut lines = Vec::new();
        let mut problems: Vec<(String, u32)> = Vec::new();
        // How many of `problems`, at its front, are about the crash or the stop.
        let mut first = 0;
        let (mut crash, mut stopped, mut panicked, mut version) = (None::<Crash>, None, None, None);
        let (mut frozen, mut froze, mut not_started) = (None, false, None);
        let mut no_window = None::<(&str, String)>;
        let mut guest = None::<String>;
        for line in log.lines() {
            let Some((time, what, level)) = line_kept(line) else { continue };
            let what = no_long_numbers(&redactor.redact_line(what));
            let raw = [CRASHED, "at 0x"].iter().any(|start| unlabelled(&what).trim_start().starts_with(start));
            let what = if raw { no_addresses(&what) } else { what };
            let bare = unlabelled(&what).trim();
            if let Some(rest) = bare.strip_prefix(CRASHED) {
                let signal = rest.split(' ').next().unwrap_or_default().to_string();
                crash = Some(Crash { signal, at: None, from: None });
            } else if let Some(crash) = &mut crash {
                if let Some(place) = bare.strip_prefix("at ") {
                    crash.at.get_or_insert_with(|| place.to_string());
                } else if bare.starts_with("libroblox.so+0x") {
                    crash.from.get_or_insert_with(|| bare.to_string());
                }
            }
            if let Some((_, place)) = bare.split_once(" panicked at ") {
                panicked = Some(place.trim_end_matches(':').to_string());
            }
            // Both ways `report_exit` in `window/start_game.rs` has of saying it.
            let ended = ["; showing the crash page", "; quitting"].iter().find_map(|end| bare.strip_suffix(end));
            if let Some((_, status)) = ended.and_then(|l| l.split_once("client ")) {
                stopped = Some(status.to_string());
            }
            let failed = bare.strip_prefix("WARN launch: ").filter(|what| what.starts_with(COULD_NOT_START));
            if let Some(what) = failed {
                not_started = Some(what.to_string());
            }
            let (before, after) = startup_watch::STEP;
            if let Some(stall) =
                bare.strip_prefix("WARN startup: ").filter(|l| l.starts_with(startup_watch::NOT_APPEARED))
            {
                let step = stall.split_once(before).and_then(|(_, rest)| rest.split_once(after));
                no_window = Some(("never appeared", step.map_or("unknown step", |(step, _)| step).to_string()));
            } else if let Some((how, _)) = &mut no_window
                && bare.strip_prefix("INFO startup: ").is_some_and(|l| l.starts_with(startup_watch::APPEARED))
            {
                *how = "appeared late";
            }
            // What `stop.rs` in cordial-guest logs, before an abort that is the same for
            // every fault of the translated Roblox. The first is the one that ended it.
            let vr = bare.strip_prefix("ERROR xr: VR guest stopped: ");
            if guest.is_none() {
                guest = vr.map(|what| what.split(", in ").next().unwrap_or(what).to_string());
            }
            // What `freeze_watch.rs` prints. Behind another window it is not a
            // warning, and not a freeze.
            if level == "WARN" && bare.contains("the main loop has not run for") {
                (frozen, froze) = (Some("froze: the main loop stopped"), true);
            } else if level == "WARN" && bare.contains("the engine has presented nothing for") {
                frozen.get_or_insert("froze: no new picture");
                froze = true;
            } else if bare.contains("the main loop is running again") || bare.contains("the engine is presenting again")
            {
                frozen = None;
            }
            if let Some((before, _)) = bare.split_once(" launcher, log filter") {
                version = before.split_once("Cordial ").map(|(_, v)| v.to_string());
            }
            // A stub alone is not a problem: most are survived.
            let fatal = last_words(bare) && !bare.starts_with("[stub] ");
            let crashed = bare.starts_with(CRASHED) || crashed_thread(bare) || bare.contains(" panicked at ");
            if matches!(level, "WARN" | "ERROR") || fatal || crashed {
                match problems.iter_mut().find(|(known, _)| known == bare) {
                    Some((_, times)) => *times += 1,
                    None if fatal || crashed || ended.is_some() || failed.is_some() || vr.is_some() => {
                        problems.insert(first, (bare.to_string(), 1));
                        first += 1;
                    }
                    None => problems.push((bare.to_string(), 1)),
                }
            }
            // A freeze is followed by its threads and stack, under the same target.
            // GTK's warnings have no level either, and say little.
            let looper = ["WARN looper: ", "ERROR looper: ", "WARN startup: "].iter().any(|l| bare.starts_with(l));
            let raw = level.is_empty() && !bare.contains(" **: ");
            let stuck = bare.contains("Roblox got stuck starting");
            let part = if looper || raw || ended.is_some() || failed.is_some() || vr.is_some() || stuck {
                Part::Problem
            } else if bare.starts_with("INFO health: ") {
                Part::Health
            } else {
                Part::Other
            };
            lines.push((format!("{time} {what}"), part));
        }
        let crashed = crash.is_some() || stopped.is_some() || panicked.is_some() || guest.is_some();
        let ran = log.contains(" [game ");
        // A launcher can be hidden on purpose, for a game started from a browser, and
        // without a window no game is started in it.
        let no_window = no_window.filter(|_| !ran);
        let not_started = not_started.or(no_window.map(|(how, step)| format!("froze: launcher window {how} ({step})")));
        if !crashed && not_started.is_none() && !ran {
            return None;
        }
        // A frozen game is usually stopped by whoever was playing it, so what
        // it froze on says more than how it ended.
        let kind = match (crash, panicked, frozen, stopped, not_started) {
            _ if guest.is_some() => format!("VR stopped: {}", guest.unwrap_or_default()),
            (Some(crash), ..) => crash.name(),
            (_, Some(place), ..) => format!("panic at {place}"),
            (_, _, Some(frozen), ..) => frozen.into(),
            (_, _, _, Some(status), _) => format!("stopped: {status}"),
            (.., Some(what)) => what,
            _ if lines.iter().any(|(l, _)| l.contains("Roblox got stuck starting")) => "froze while starting".into(),
            _ if froze => "froze for a while".into(),
            _ if problems.is_empty() => "no problems".into(),
            _ => "warnings".into(),
        };
        let (log, packed) = pack(&lines);
        Some(Report {
            kind: cut(&kind, 100),
            crashed,
            version: version.unwrap_or_else(|| "unknown".into()),
            problems,
            log,
            packed,
        })
    }

    /// Whether the game or Cordial crashed or froze, or Play started no game.
    fn problem(&self) -> bool {
        !["no problems", "warnings"].contains(&self.kind.as_str())
    }

    /// From the text, and not by chance: a report that arrived although its answer
    /// was lost is sent again, and is then the same one twice.
    fn id(&self) -> String {
        let hash = ring::digest::digest(&ring::digest::SHA256, self.log.as_bytes());
        let hex: String = hash.as_ref()[..16].iter().map(|b| format!("{b:02x}")).collect();
        format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
    }

    /// Everything that is sent. Adding to it means changing
    /// `docs/log-reports.md`, which lists it, and ADR-101.
    fn body(&self, machine: &Machine, id: &str, (launches, failed): (u32, u32)) -> Value {
        let mut summary = format!(
            "{}\nCordial {}, {}\n{} {}, {} ({}), {}\n",
            self.kind,
            self.version,
            machine.package,
            machine.os.0,
            machine.os.1,
            machine.desktop,
            machine.session,
            machine.gpu
        );
        if let Some(hardware) = machine.hardware {
            summary.push_str(&format!("hardware: {hardware}\n"));
        }
        summary.push_str(&format!("Launches since the last report: {launches}, failed: {failed}\n"));
        for (problem, times) in &self.problems {
            let problem = shorten(problem);
            summary.push_str(&if *times > 1 { format!("\n{times}x {problem}") } else { format!("\n{problem}") });
        }
        // The rest is packed, so what is read most goes here too: the end.
        summary.push_str("\n\nThe end of the log:\n");
        let mut room = SUMMARY.saturating_sub(summary.len());
        let mut end = Vec::new();
        for line in self.log.lines().rev().map(shorten) {
            let Some(left) = room.checked_sub(line.len() + 1) else { break };
            room = left;
            end.push(line);
        }
        end.reverse();
        summary.push_str(&end.join("\n"));
        json!({
            "errorType": self.kind,
            "errorMessage": cut(&summary, SUMMARY),
            "stackTrace": self.packed,
            "severity": if self.crashed { "fatal" } else { "error" },
            "kind": if self.crashed { "crash" } else { "handled" },
            "platform": "Linux",
            "osName": machine.os.0,
            "osVersion": machine.os.1,
            // The session's, which an update since may have left behind.
            "appVersion": cut(self.version.split(' ').next().unwrap_or_default(), 50),
            "sdkVersion": format!("cordial@{}", cordial_shell::version::VERSION),
            "sessionId": id,
            "isDebug": cfg!(debug_assertions),
        })
    }
}

/// How a crash report begins (ADR-078).
const CRASHED: &str = "*** Cordial crashed: ";

/// What glibc prints before it aborts over damaged memory, whole lines. Of glibc
/// 2.44, and a few that older ones have.
const GLIBC: &[&str] = &[
    "break adjusted to free malloc space",
    "corrupted double-linked list",
    "corrupted double-linked list (not small)",
    "corrupted size vs. prev_size",
    "corrupted size vs. prev_size in fastbins",
    "corrupted size vs. prev_size while consolidating",
    "double free or corruption (!prev)",
    "double free or corruption (fasttop)",
    "double free or corruption (out)",
    "double free or corruption (top)",
    "free(): chunks in smallbin corrupted",
    "free(): corrupted unsorted chunks",
    "free(): double free detected in tcache 2",
    "free(): invalid next size (fast)",
    "free(): invalid next size (normal)",
    "free(): invalid pointer",
    "free(): invalid size",
    "free(): too many chunks detected in tcache",
    "free(): unaligned chunk detected in tcache 2",
    "invalid fastbin entry (free)",
    "malloc(): corrupted top size",
    "malloc(): corrupted unsorted chunks",
    "malloc(): corrupted unsorted chunks 2",
    "malloc(): invalid next size (unsorted)",
    "malloc(): invalid next->prev_inuse (unsorted)",
    "malloc(): invalid size (unsorted)",
    "malloc(): largebin double linked list corrupted (bk)",
    "malloc(): largebin double linked list corrupted (nextsize)",
    "malloc(): memory corruption",
    "malloc(): memory corruption (fast)",
    "malloc(): mismatching next->prev_size (unsorted)",
    "malloc(): smallbin double linked list corrupted",
    "malloc(): unaligned fastbin chunk detected",
    "malloc(): unaligned fastbin chunk detected 2",
    "malloc(): unaligned fastbin chunk detected 3",
    "malloc(): unaligned tcache chunk detected",
    "malloc(): unsorted double linked list corrupted",
    "malloc_consolidate(): invalid chunk size",
    "malloc_consolidate(): unaligned fastbin chunk detected",
    "mremap_chunk(): invalid pointer",
    "munmap_chunk(): invalid pointer",
    "realloc(): invalid next size",
    "realloc(): invalid old size",
    "realloc(): invalid pointer",
    "tcache_thread_shutdown(): unaligned tcache chunk detected",
    "*** buffer overflow detected ***: terminated",
    "*** stack smashing detected ***: terminated",
];

/// Whether `line` is the thread of a crash report, `thread 1234 "RBX Worker"`.
fn crashed_thread(line: &str) -> bool {
    let Some((id, name)) = line.strip_prefix("thread ").and_then(|rest| rest.split_once(' ')) else { return false };
    // A thread's name is at most 15 bytes.
    let name = name.strip_prefix('"').and_then(|n| n.strip_suffix('"'));
    is_number(id) && name.is_some_and(|n| n.len() <= 15)
}

/// Whether `line` is what GDK prints before it exits with status 1 because the
/// display is gone, `Gdk-Message: 12:34:56.789: Error 71 (Protocol error)
/// dispatching to Wayland display.` The error's name can be translated.
fn display_lost(line: &str) -> bool {
    let Some((clock, what)) = line.strip_prefix("Gdk-Message: ").and_then(|rest| rest.split_once(": ")) else {
        return false;
    };
    let name = |text: &str| text.len() <= 80 && !text.contains([':', '/', '"']);
    let number = |text: &str| text.split_once(" (").is_some_and(|(n, text)| is_number(n) && name(text));
    clock.bytes().all(|b| b.is_ascii_digit() || b":.".contains(&b))
        && (what == "Lost connection to Wayland compositor."
            || what.strip_prefix("Error reading events from display: ").is_some_and(name)
            || what.strip_prefix("Error flushing display: ").is_some_and(name)
            || what
                .strip_prefix("Error ")
                .and_then(|w| w.strip_suffix(") dispatching to Wayland display."))
                .is_some_and(number))
}

/// How Xlib's report on a failed request begins, after which it exits with
/// status 1, and the lines under it. They hold request names and numbers.
const X_ERROR: &str = "X Error of failed request:  ";
const X_ERROR_DETAILS: &[&str] = &[
    "Major opcode of failed request:  ",
    "Minor opcode of failed request:  ",
    "Value in failed request:  ",
    "Resource id in failed request:  ",
    "AtomID in failed request:  ",
    "Serial number of failed request:  ",
    "Current serial number in output stream:  ",
];

fn x_error(line: &str) -> bool {
    let rest = [X_ERROR].iter().chain(X_ERROR_DETAILS).find_map(|start| line.strip_prefix(start));
    rest.is_some_and(|rest| rest.len() <= 100)
}

/// Whether `line` says why the client is about to stop itself: glibc's message,
/// GDK's or Xlib's, or the first line of one of Cordial's. Roblox wrote the lines
/// after that one.
fn last_words(line: &str) -> bool {
    let exception = line.strip_prefix("*** uncaught C++ exception on thread ").and_then(|l| l.strip_suffix(" ***"));
    let stub = line.strip_prefix("[stub] ");
    GLIBC.contains(&line)
        || display_lost(line)
        || (line.starts_with(X_ERROR) && x_error(line))
        || ["*** Roblox assertion failed ***", "*** Roblox fatal assertion ***"].contains(&line)
        || exception.is_some_and(is_number)
        || stub.is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_'))
}

/// Also what [`no_long_numbers`] leaves of a long one: a thread's id can have
/// seven digits, and a line is looked at before and after.
fn is_number(text: &str) -> bool {
    text == "<number>" || (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
}

struct Crash {
    signal: String,
    at: Option<String>,
    /// The nearest place in Roblox on the stack.
    from: Option<String>,
}

impl Crash {
    /// Without the offset into a system library, which differs between
    /// distributions and would file one crash under many names.
    fn name(&self) -> String {
        let at = self.at.as_deref().unwrap_or("an unknown place");
        match &self.from {
            Some(from) if !at.starts_with("libroblox.so") => {
                let library = at.split("+0x").next().filter(|l| !l.starts_with("0x") && !l.starts_with('<'));
                format!("crash: {} in {}, from {from}", self.signal, library.unwrap_or("no library"))
            }
            _ => format!("crash: {} at {at}", self.signal),
        }
    }
}

/// `line` with its addresses gone, as one can be six characters of typed text.
/// One too small for that stays: it says that a pointer was null.
fn no_addresses(line: &str) -> String {
    let word = |word| if str::starts_with(word, "0x") && word.len() > 7 { "<address>" } else { word };
    line.split(' ').map(word).collect::<Vec<_>>().join(" ")
}

/// `line` without the `[game N] ` the launcher puts before a game's.
fn unlabelled(line: &str) -> &str {
    line.strip_prefix("[game ").and_then(|rest| rest.split_once("] ")).map_or(line, |(_, rest)| rest)
}

/// The time, the text and the level of a line that may be sent.
fn line_kept(line: &str) -> Option<(&str, &str, &'static str)> {
    let (stamp, what) = line.split_once(' ')?;
    let time = stamp.get(11..19)?;
    let trimmed = unlabelled(what).trim_start();
    for level in ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"] {
        if let Some((target, _)) = trimmed.strip_prefix(level).and_then(|r| r.strip_prefix(' ')?.split_once(": ")) {
            let named = NAMED_IN_0_37_8.iter().any(|old| trimmed.contains(old));
            return (TARGETS.contains(&target) && !named).then_some((time, what, level));
        }
    }
    // Lines without a level come from anywhere, macOS Roblox's own output
    // included. Of a crash report (ADR-078) the registers stay out, as they can
    // hold typed text, and of a panic its message, which is on the next line, as
    // is what an assertion or an exception says.
    let place = !trimmed.contains(' ') && trimmed.contains("+0x");
    let crash = trimmed.starts_with(CRASHED)
        || trimmed.starts_with("*** end of crash report")
        || crashed_thread(trimmed)
        || last_words(trimmed)
        || x_error(trimmed)
        || trimmed.strip_prefix("at ").is_some_and(|at| at.starts_with("0x") || at.contains("+0x"));
    let panic = trimmed.starts_with("thread '") && trimmed.contains(" panicked at ");
    let toolkit = ["Gdk-", "Gsk-"].iter().any(|t| trimmed.contains(t)) && trimmed.contains(" **: ");
    (place || crash || panic || toolkit).then_some((time, what, ""))
}

/// Plain ASCII, so that Aptabase counts as many characters as [`cut`], and with
/// every number of six digits or more gone: a place's, a user's or a group's.
/// Addresses are hexadecimal and stay.
fn no_long_numbers(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut word = String::new();
    for c in line.chars().chain(['\n']) {
        if c.is_ascii_alphanumeric() {
            word.push(c);
            continue;
        }
        let long = word.len() >= 6 && word.bytes().all(|b| b.is_ascii_digit());
        out.push_str(if long { "<number>" } else { &word });
        word.clear();
        out.push(if c.is_ascii() { c } else { '?' });
    }
    out.pop();
    out
}

/// What a line is to [`pack`].
#[derive(Clone, Copy, PartialEq)]
enum Part {
    /// Frame rates and memory, every 30 seconds.
    Health,
    Other,
    /// Of a crash, a freeze or a stop.
    Problem,
}

/// The lines in the order to leave them out: every second health line, then every
/// second of what is left, and so on; the rest from the oldest; what came before a
/// problem; the beginning of the log, from its end; and the problems themselves.
fn drop_order(lines: &[(String, Part)]) -> Vec<usize> {
    let mut before = vec![false; lines.len()];
    for (at, _) in lines.iter().enumerate().filter(|(_, (_, part))| *part == Part::Problem) {
        before[at.saturating_sub(LOG_BEFORE)..at].fill(true);
    }
    let mut health = 0_usize;
    let mut order: Vec<(u8, usize, usize)> = Vec::with_capacity(lines.len());
    for (at, (_, part)) in lines.iter().enumerate() {
        health += usize::from(*part == Part::Health);
        let (step, turn) = match part {
            Part::Problem => (4, 0),
            _ if at < LOG_START => (3, LOG_START - at),
            _ if before[at] => (2, 0),
            Part::Health => (0, health.trailing_zeros() as usize),
            Part::Other => (1, 0),
        };
        order.push((step, turn, at));
    }
    order.sort_unstable();
    order.into_iter().map(|(_, _, at)| at).collect()
}

/// `lines` as text, and that text compressed into [`LOG`] characters. As few are
/// left out as it takes, in [`drop_order`].
fn pack(lines: &[(String, Part)]) -> (String, String) {
    let order = drop_order(lines);
    let without = |dropped: usize| {
        let mut kept = vec![true; lines.len()];
        order[..dropped].iter().for_each(|at| kept[*at] = false);
        let log = joined(lines, &kept);
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        let bytes = gzip.write_all(log.as_bytes()).and_then(|()| gzip.finish()).unwrap_or_default();
        let packed = glib::base64_encode(&bytes);
        (packed.len() <= LOG).then(|| (log, packed.to_string()))
    };
    if let Some(whole) = without(0) {
        return whole;
    }
    let (mut too_few, mut enough, mut best) = (0, lines.len(), Default::default());
    while too_few + 1 < enough {
        let dropped = too_few.midpoint(enough);
        match without(dropped) {
            Some(fits) => (enough, best) = (dropped, fits),
            None => too_few = dropped,
        }
    }
    best
}

/// The `kept` ones of `lines`, saying where others were. Of the health lines only
/// how many, as the gaps would take the room that leaving them out makes.
fn joined(lines: &[(String, Part)], kept: &[bool]) -> String {
    let health = lines.iter().zip(kept).filter(|((_, part), kept)| *part == Part::Health && !**kept).count();
    let mut out = String::new();
    if health > 0 {
        out += &format!("({health} health lines left out)\n");
    }
    let mut gap = 0;
    for ((line, part), kept) in lines.iter().zip(kept) {
        if !kept {
            gap += usize::from(*part != Part::Health);
            continue;
        }
        if gap > 0 {
            out += &format!("({gap} lines left out)\n");
            gap = 0;
        }
        out += line;
        out.push('\n');
    }
    if gap > 0 {
        out += &format!("({gap} lines left out)\n");
    }
    out.pop();
    out
}

fn shorten(line: &str) -> String {
    if line.len() > SUMMARY_LINE {
        cut(line, SUMMARY_LINE) + "..."
    } else {
        line.to_string()
    }
}

fn cut(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

#[cfg(test)]
mod tests;
