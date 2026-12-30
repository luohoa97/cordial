//! Log reports (ADR-101), off unless turned on at the bottom of Settings >
//! General: when Cordial starts, a filtered copy of the previous session's log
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
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

const ENDPOINT: &str = "https://eu.aptabase.com/api/v0/error";

/// Aptabase refuses a report with more than 5,000 characters in the first or
/// 10,000 in the second, which holds the log compressed.
const SUMMARY: usize = 4_900;
const LOG: usize = 9_900;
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

/// Send the previous session if it is due, and note this one for the next
/// start. Off the main thread, as [`usage::count`] is.
pub fn start(config: &ShellConfig) {
    let on = config.send_logs && usage::counted_here();
    let profile = config.profile.clone();
    let spawned = std::thread::Builder::new().name("log-report".into()).spawn(move || {
        let previous = marker().and_then(|path| std::fs::read_to_string(path).ok());
        note(on);
        let Some(previous) = previous.filter(|_| on) else { return };
        match send(previous.trim(), &profile) {
            Ok(true) => tracing::info!(target: "usage", "sent a report on the previous session's log"),
            Ok(false) => {}
            Err(why) => tracing::info!(target: "usage", "no report on the previous session's log: {why}"),
        }
    });
    if let Err(why) = spawned {
        tracing::info!(target: "usage", "no report on the previous session's log: {why}");
    }
}

/// Note this session as one to send at the next start, or that none is. Called
/// at the start and when the switch is flipped, so that a session which ran
/// with the switch off is never sent.
// ponytail: one session is remembered, so of several launchers open at once
// only the last to start is reported. Keep a list if those logs are missed.
pub fn note(on: bool) {
    let Some(marker) = marker() else { return };
    let current = session_log::current_file().filter(|_| on);
    let name = current.as_deref().and_then(Path::file_name).and_then(|n| n.to_str());
    let done = match name {
        Some(name) => std::fs::write(&marker, name),
        None => std::fs::remove_file(&marker),
    };
    if let Err(why) = done.or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) }) {
        tracing::warn!(target: "usage", "could not change {}: {why}", marker.display());
    }
}

fn marker() -> Option<PathBuf> {
    Some(session_log::logs_dir()?.with_file_name("log-report-due"))
}

/// What the last report said, for whoever wants to check.
fn copy_path() -> Option<PathBuf> {
    Some(session_log::logs_dir()?.with_file_name("last-log-report.txt"))
}

// ponytail: a report that fails to send is dropped, not retried.
fn send(session: &str, profile: &str) -> Result<bool, String> {
    let log = read_session(&session_log::logs_dir().ok_or("no log folder")?, session)?;
    let Some(report) = Report::read(&log, Identity::here()) else { return Ok(false) };
    // As for the usage count: a profile that must not be seen without its VPN
    // is not to be given away by the launcher (ADR-016).
    let dir = profile::dir(profile).map_err(|e| e.to_string())?;
    if !network::passes_within(&dir, Duration::from_secs(10)) {
        return Err("this profile's VPN is not up".into());
    }
    let body = report.body(&Machine::here(), &glib::uuid_string_random());
    let copy = copy_path().ok_or("no log folder")?;
    let summary = body["errorMessage"].as_str().unwrap_or_default();
    std::fs::write(&copy, format!("{summary}\n\nThe log, sent compressed:\n{}\n", report.log))
        .map_err(|e| format!("could not write {}: {e}", copy.display()))?;
    usage::post(ENDPOINT, &body).map(|()| true)
}

/// The session file `name` in `dir`, after the beginning that was kept if it
/// grew too long. `name` comes from a file, so it must be a session's.
fn read_session(dir: &Path, name: &str) -> Result<String, String> {
    if !name.starts_with("cordial-") || !name.ends_with(".log") || name.contains('/') {
        return Err("the session noted is not a log's name".into());
    }
    let path = dir.join(name);
    let mut bytes = std::fs::read(path.with_extension("log.start")).unwrap_or_default();
    std::fs::File::open(&path)
        .and_then(|file| file.take(32 * 1024 * 1024).read_to_end(&mut bytes))
        .map_err(|e| format!("could not read {name}: {e}"))?;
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
    /// `None` when there is nothing to learn: no game ran and nothing went wrong.
    fn read(log: &str, identity: Identity) -> Option<Report> {
        let mut redactor = Redactor::new(identity);
        redactor.learn(log);
        let mut lines = Vec::new();
        let mut problems: Vec<(String, u32)> = Vec::new();
        let (mut crash, mut stopped, mut version) = (None, None, None);
        for line in log.lines() {
            let Some((time, what, level)) = line_kept(line) else { continue };
            let what = no_long_numbers(&redactor.redact_line(what));
            let bare = unlabelled(&what).trim();
            if let Some(rest) = bare.strip_prefix("*** Cordial crashed: ") {
                crash = Some((rest.split(' ').next().unwrap_or_default().to_string(), None));
            } else if let (Some((_, at @ None)), Some(place)) = (&mut crash, bare.strip_prefix("at ")) {
                *at = Some(place.to_string());
            }
            if let Some((_, status)) =
                bare.strip_suffix("; showing the crash page").and_then(|l| l.split_once("client "))
            {
                stopped = Some(status.to_string());
            }
            if let Some((before, _)) = bare.split_once(" launcher, log filter") {
                version = before.split_once("Cordial ").map(|(_, v)| v.to_string());
            }
            if matches!(level, "WARN" | "ERROR")
                || bare.starts_with("*** Cordial crashed: ")
                || bare.contains(" panicked at ")
            {
                match problems.iter_mut().find(|(known, _)| known == bare) {
                    Some((_, times)) => *times += 1,
                    None => problems.push((bare.to_string(), 1)),
                }
            }
            lines.push(format!("{time} {what}"));
        }
        if problems.is_empty() && !log.contains(" [game ") {
            return None;
        }
        let crashed = crash.is_some() || stopped.is_some();
        let kind = match (crash, stopped) {
            (Some((signal, at)), _) => format!("crash: {signal} at {}", at.as_deref().unwrap_or("an unknown place")),
            (None, Some(status)) => format!("stopped: {status}"),
            _ if lines.iter().any(|l| l.contains("Roblox got stuck starting")) => "froze while starting".into(),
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
    let crash = trimmed.starts_with("*** Cordial crashed: ")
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

    #[test]
    fn only_a_session_log_is_read() {
        let dir = std::env::temp_dir();
        for name in ["../../secret.log", "cordial-/../secret.log", "shell.json", ""] {
            assert!(read_session(&dir, name).unwrap_err().contains("not a log's name"), "{name}");
        }
    }
}
