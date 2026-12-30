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
use cordial_shell::log_export::{Identity, Redactor};
use cordial_shell::{network, profile, session_log};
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
/// and on crashes and freezes. Aptabase allows the project 10,000 a month.
const A_DAY: [u32; 2] = [1, 10];
/// Lines kept from the beginning, with the versions and graphics card, when a
/// log is too long even compressed.
const LOG_START: usize = 60;

/// Log targets (ADR-075) whose lines are about the machine and Cordial. Before
/// adding one, read what it prints: not here are the ones that name a game, a
/// server, a page or an account, or that print what a plugin says.
const TARGETS: &[&str] = &[
    "audio", "battery", "cordial", "display", "flags", "gamemode", "graphics", "health", "input", "launch", "linker",
    "looper", "secrets", "startup", "vulkan", "wayland", "window", "xr",
];

/// This session as one to be reported.
struct Session {
    /// The file beside the log that says so. Locked while this launcher runs,
    /// so that no other one sends half a session.
    mark: Option<File>,
    /// The profiles that ran a game, one a line in `mark`.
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

/// Note that a game ran on `profile`, whose VPN the report then has to go by.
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
    Ok(())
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
        if today.full(report.problem()) {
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
        let body = report.body(&Machine::here(), &glib::uuid_string_random());
        write_copy(&logs.with_file_name("last-log-report.txt"), &body, &report.log)?;
        // Before sending, so that a count that cannot be written means no report
        // rather than one too many at every start.
        today.add(report.problem(), 1)?;
        if let Err(why) = usage::post(ENDPOINT, &body) {
            today.add(report.problem(), -1)?;
            return Err(why);
        }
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
    /// `None` for a launcher that ran no game and did not crash. A warning alone
    /// is not enough: one printed at every start would use up what Aptabase
    /// allows.
    fn read(log: &str, identity: Identity) -> Option<Report> {
        let mut redactor = Redactor::new(identity);
        redactor.learn(log);
        let mut lines = Vec::new();
        let mut problems: Vec<(String, u32)> = Vec::new();
        let (mut crash, mut stopped, mut panicked, mut version) = (None::<Crash>, None, None, None);
        let (mut frozen, mut froze) = (None, false);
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
            // Both ways `report_exit` in `window.rs` has of saying it.
            let ended = ["; showing the crash page", "; quitting"].iter().find_map(|end| bare.strip_suffix(end));
            if let Some((_, status)) = ended.and_then(|l| l.split_once("client ")) {
                stopped = Some(status.to_string());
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
            if matches!(level, "WARN" | "ERROR") || bare.starts_with(CRASHED) || bare.contains(" panicked at ") {
                match problems.iter_mut().find(|(known, _)| known == bare) {
                    Some((_, times)) => *times += 1,
                    None => problems.push((bare.to_string(), 1)),
                }
            }
            lines.push(format!("{time} {what}"));
        }
        let crashed = crash.is_some() || stopped.is_some() || panicked.is_some();
        if !crashed && !log.contains(" [game ") {
            return None;
        }
        // A frozen game is usually stopped by whoever was playing it, so what
        // it froze on says more than how it ended.
        let kind = match (crash, panicked, frozen, stopped) {
            (Some(crash), ..) => crash.name(),
            (_, Some(place), ..) => format!("panic at {place}"),
            (_, _, Some(frozen), _) => frozen.into(),
            (_, _, _, Some(status)) => format!("stopped: {status}"),
            _ if lines.iter().any(|l| l.contains("Roblox got stuck starting")) => "froze while starting".into(),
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

    /// Whether the game or Cordial crashed or froze.
    fn problem(&self) -> bool {
        !["no problems", "warnings"].contains(&self.kind.as_str())
    }

    /// Everything that is sent. Adding to it means changing
    /// `docs/log-reports.md`, which lists it, and ADR-101.
    fn body(&self, machine: &Machine, id: &str) -> Value {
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
        for (problem, times) in &self.problems {
            summary.push_str(&if *times > 1 { format!("\n{times}x {problem}") } else { format!("\n{problem}") });
        }
        // The rest is packed, so what is read most goes here too: the end.
        summary.push_str("\n\nThe end of the log:\n");
        let room = SUMMARY.saturating_sub(summary.len());
        let end = self.log.len().saturating_sub(room);
        summary.push_str(self.log[end..].split_once('\n').map_or("", |(_, whole)| whole));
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
            return TARGETS.contains(&target).then_some((time, what, level));
        }
    }
    // Lines without a level come from anywhere, macOS Roblox's own output
    // included. Of a crash report (ADR-078) the registers stay out, as they can
    // hold typed text, and of a panic its message, which is on the next line.
    let place = !trimmed.contains(' ') && trimmed.contains("+0x");
    let crash = trimmed.starts_with(CRASHED)
        || trimmed.starts_with("*** end of crash report")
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

/// `lines` as text, and that text compressed into [`LOG`] characters. Whatever
/// does not fit is left out after the first [`LOG_START`] lines.
fn pack(lines: &[String]) -> (String, String) {
    let (start, rest) = lines.split_at(LOG_START.min(lines.len()));
    let mut kept = rest.len();
    loop {
        let mut log = start.join("\n");
        if kept < rest.len() {
            log += &format!("\n({} lines left out)", rest.len() - kept);
        }
        for line in &rest[rest.len() - kept..] {
            log.push('\n');
            log += line;
        }
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
        let bytes = gzip.write_all(log.as_bytes()).and_then(|()| gzip.finish()).unwrap_or_default();
        let packed = glib::base64_encode(&bytes);
        if packed.len() <= LOG {
            return (log, packed.into());
        }
        if kept == 0 {
            return (log, String::new());
        }
        kept = kept * 4 / 5;
    }
}

fn cut(text: &str, most: usize) -> String {
    text.chars().take(most).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEADER: &str =
        "2026-12-29T15:27:07.001-05:00  INFO cordial: Cordial 0.37.6 (1e2f) launcher, log filter info,engine=debug\n";

    fn machine() -> Machine {
        Machine {
            package: "flatpak".into(),
            os: ("fedora".into(), "44".into()),
            desktop: "KDE".into(),
            session: "wayland".into(),
            gpu: "nvidia".into(),
        }
    }

    /// The report on `log`, with the log in it unpacked.
    fn body(log: &str) -> Value {
        let mut body = Report::read(log, Identity::default()).unwrap().body(&machine(), "id");
        let packed = glib::base64_decode(text(&body, "stackTrace"));
        let mut log = String::new();
        flate2::read::GzDecoder::new(&packed[..]).read_to_string(&mut log).unwrap();
        body["stackTrace"] = log.into();
        body
    }

    fn text<'a>(body: &'a Value, key: &str) -> &'a str {
        body[key].as_str().unwrap()
    }

    /// Lines of the shapes a real log has, each with something in it that must
    /// not be sent.
    #[test]
    fn nothing_that_names_a_player_a_game_or_a_server_is_sent() {
        let private = [
            "[game 1]  INFO game: joining server 7f3e5d1a-1b2c of place 292439477",
            "[game 1]  INFO game: joined place 292439477 (universe 113491250) user_id=<user-id>",
            "[game 1]  INFO game: server 128.116.1.2:50123",
            "[game 1]  INFO game: Secret Game by Secret Studio",
            "[game 1]  INFO game: server place Chicago, US, ping 31 ms",
            "[game 1]  WARN engine: Players.SecretName.PlayerScripts: attempt to index nil",
            "[game 1]  WARN webview: https://www.roblox.com/games/292439477/Secret failed",
            "[game 1]  INFO plugins: [secret-plugin] hello",
            "[game 1]  INFO input::text: SecretTyped",
            "[game 1] Secret line that some library printed",
            "[game 1]     rax 0x5365637265745077  rbx 0x0000000000000001",
            "[game 1] thread 'main' panicked at crates/x/src/y.rs:1:2:",
            "[game 1] SecretPanicMessage",
            " INFO launch: join box: place 292439477",
            " INFO launch: could not remove /home/secretuser/x: gone",
        ];
        let log: String = private.iter().map(|l| format!("2026-12-29T15:29:39.526-05:00 {l}\n")).collect();
        let sent = body(&(HEADER.to_string() + &log)).to_string();
        for secret in ["ecret", "292439477", "113491250", "128.116", "Chicago", "7f3e5d1a", "0x5365"] {
            assert!(!sent.contains(secret), "{secret} in {sent}");
        }
        assert!(sent.contains("join box: place <number>") && sent.contains("panicked at crates/x/src/y.rs:1:2:"));
    }

    #[test]
    fn a_crash_is_named_by_its_signal_and_place_and_a_quiet_game_is_not_one() {
        let crash = "2026-12-29T15:29:39.526-05:00 [game 1] *** Cordial crashed: SIGSEGV (signal 11, code 1), address 0x8 ***\n\
                     2026-12-29T15:29:39.526-05:00 [game 1]     at libroblox.so+0x1234567\n\
                     2026-12-29T15:29:39.526-05:00 [game 1]       libroblox.so+0x89\n\
                     2026-12-29T15:29:40.526-05:00  WARN launch: the client signal: 11 (SIGSEGV); showing the crash page\n";
        let sent = body(&(HEADER.to_string() + crash));
        assert_eq!(sent["errorType"], "crash: SIGSEGV at libroblox.so+0x1234567");
        assert_eq!((&sent["severity"], &sent["kind"]), (&json!("fatal"), &json!("crash")));
        assert_eq!(sent["appVersion"], "0.37.6", "the session's version, not this one's");
        assert!(text(&sent, "stackTrace").contains("libroblox.so+0x89"));

        let killed =
            "2026-12-29T15:29:40.526-05:00  WARN launch: the client signal: 9 (SIGKILL); showing the crash page\n";
        assert_eq!(body(&(HEADER.to_string() + killed))["errorType"], "stopped: signal: 9 (SIGKILL)");

        let quiet = "2026-12-29T15:29:40.526-05:00 [game 1]  INFO audio: host backend: pipewire\n";
        assert_eq!(body(&(HEADER.to_string() + quiet))["errorType"], "no problems");
        assert!(Report::read(HEADER, Identity::default()).is_none(), "no game and no problem");
    }

    /// `lines` after [`HEADER`], each with a time.
    fn session(lines: &[&str]) -> String {
        let lines = lines.iter().map(|l| format!("2026-12-29T15:29:40.526-05:00 {l}\n"));
        HEADER.to_string() + &lines.collect::<String>()
    }

    fn kind(lines: &[&str]) -> String {
        text(&body(&session(lines)), "errorType").to_string()
    }

    #[test]
    fn a_launcher_that_ran_no_game_is_reported_only_if_it_crashed() {
        let warned = session(&[" WARN secrets: no secret service"]);
        assert!(Report::read(&warned, Identity::default()).is_none(), "every start would send this one");
        assert_eq!(kind(&["thread 'main' panicked at crates/x/src/y.rs:1:2:"]), "panic at crates/x/src/y.rs:1:2");
    }

    #[test]
    fn a_crash_under_play_is_a_crash() {
        assert_eq!(kind(&[" WARN launch: the client signal: 9 (SIGKILL); quitting"]), "stopped: signal: 9 (SIGKILL)");
    }

    #[test]
    fn a_freeze_is_named_until_it_ends() {
        let stuck = "[game 1]  WARN looper: the main loop has not run for 5s, so input and window events are waiting";
        let still = "[game 1]  WARN looper: the engine has presented nothing for 5s after 9 frames, and the main loop is still running";
        let hidden = "[game 1]  INFO looper: the engine has presented nothing for 5s after 9 frames; the window is hidden or unfocused";
        let killed = " WARN launch: the client signal: 9 (SIGKILL); showing the crash page";
        assert_eq!(kind(&[stuck, killed]), "froze: the main loop stopped");
        assert_eq!(kind(&[still]), "froze: no new picture");
        assert_eq!(kind(&[hidden]), "no problems");
        let ended = "[game 1]  WARN looper: the main loop is running again after about 7s";
        assert_eq!(kind(&[stuck, ended]), "froze for a while");
        assert_eq!(kind(&[stuck, ended, killed]), "stopped: signal: 9 (SIGKILL)");
    }

    /// The shape of a real one. libc's offset differs between distributions,
    /// and an address can hold six characters of typed text.
    #[test]
    fn a_crash_in_a_library_is_named_by_roblox_and_its_address_is_not_sent() {
        let crash = [
            "[game 1] *** Cordial crashed: SIGSEGV (signal 11, code 1), address 0x7fd92b1ecec0 ***",
            "[game 1]     at libc.so.6+0x18fb64",
            "[game 1]       libroblox.so+0x1d0b943",
            "[game 1]       libroblox.so+0x205b36d",
        ];
        assert_eq!(kind(&crash), "crash: SIGSEGV in libc.so.6, from libroblox.so+0x1d0b943");
        let sent = body(&session(&crash)).to_string();
        assert!(!sent.contains("7fd92b1ecec0") && sent.contains("libc.so.6+0x18fb64"), "{sent}");
    }

    #[test]
    fn a_long_log_fits_and_keeps_both_ends() {
        let mut log = HEADER.to_string();
        for n in 0..20_000_u64 {
            // Hexadecimal and not a word twice, so that it packs badly.
            let noise = n.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            log += &format!("2026-12-29T15:29:39.526-05:00 [game 1]  WARN vulkan: \u{e9} x{noise:x} number {n}\n");
        }
        let sent = Report::read(&log, Identity::default()).unwrap().body(&machine(), "id");
        // As Aptabase counts, in UTF-16.
        let length = |key| text(&sent, key).encode_utf16().count();
        assert!(length("errorMessage") <= 5_000 && (5_000..=10_000).contains(&length("stackTrace")));
        let kept = body(&log);
        let kept = text(&kept, "stackTrace");
        assert!(kept.contains("0.37.6") && kept.contains(" lines left out)") && kept.contains("number 19999"));

        let short =
            body(&(HEADER.to_string() + "2026-12-29T15:29:39.526-05:00 [game 1]  INFO vulkan: the last line\n"));
        assert!(text(&short, "errorMessage").ends_with("vulkan: the last line"));
        assert_eq!(text(&short, "stackTrace").lines().count(), 2, "nothing left out");
    }

    /// One that is over goes and loses its mark, one that failed is tried again,
    /// and one whose launcher still runs is left alone.
    #[test]
    fn a_session_is_sent_once_it_is_over_and_again_if_that_failed() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        for day in 1..=4 {
            write(&format!("cordial-2026120{day}T000000.log"), &format!("day {day}"));
        }
        // The fourth has no mark: its switch was off.
        write("cordial-20261201T000000.log.due", "main\nalt\n");
        write("cordial-20261202T000000.log.due", "");
        write("cordial-20261203T000000.log.due", "");
        let running = File::open(dir.path().join("cordial-20261203T000000.log.due")).unwrap();
        running.lock().unwrap();

        let mut seen = Vec::new();
        let offline = send_marked(dir.path(), |log, profiles| {
            seen.push(format!("{log}: {profiles}"));
            if log == "day 2" {
                Err("offline".into())
            } else {
                Ok(true)
            }
        });
        assert_eq!(seen, ["day 2: ", "day 1: main\nalt\n"]);
        assert_eq!(offline, Err("offline".to_string()));

        drop(running);
        let mut seen = Vec::new();
        let sent = send_marked(dir.path(), |log, _| {
            seen.push(log);
            Ok(true)
        });
        assert_eq!((sent, seen), (Ok(2), vec!["day 3".to_string(), "day 2".to_string()]));
        assert_eq!(send_marked(dir.path(), |_, _| panic!("nothing is due")), Ok(0));
    }

    #[test]
    fn a_day_has_room_for_one_quiet_session_and_ten_problems() {
        let problem = |lines: &[&str]| Report::read(&session(lines), Identity::default()).unwrap().problem();
        assert!(!problem(&["[game 1]  INFO audio: host backend: pipewire"]) && !problem(&["[game 1]  WARN audio: x"]));
        assert!(problem(&[" WARN launch: the client signal: 9 (SIGKILL); quitting"]));

        let dir = tempfile::tempdir().unwrap();
        let on = |day: &str| Today::read(dir.path().join("log-reports"), day.into());
        let mut today = on("2026-12-30");
        assert!(!today.full(false) && !today.full(true));
        today.add(false, 1).unwrap();
        (0..10).for_each(|_| today.add(true, 1).unwrap());
        let mut today = on("2026-12-30");
        assert!(today.full(false) && today.full(true), "remembered by the next start");
        today.add(true, -1).unwrap();
        assert!(today.full(false) && !on("2026-12-30").full(true), "one that failed does not count");
        assert!(!on("2026-12-31").full(false));
    }

    #[test]
    fn only_the_user_can_read_the_copy() {
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("last-log-report.txt");
        std::fs::write(&copy, "an older and longer one that anybody could read").unwrap();
        write_copy(&copy, &json!({"errorMessage": "kind"}), "log").unwrap();
        assert_eq!(copy.metadata().unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "kind\n\nThe log, sent compressed:\nlog\n");
    }
}
