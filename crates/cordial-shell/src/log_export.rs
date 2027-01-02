//! The log archive a bug report attaches ([`export`]: terminal output, the
//! engine's log, core-dump information and health lines, zipped from Report a
//! Problem), and the redaction it rests on.
//!
//! These files can carry user ids, `[identity]` and `[cookies]` narration, a
//! deep link's live auth ticket and typed chat, so everything is scrubbed on
//! the way out: [`Redactor::learn`] over every source, then
//! [`Redactor::redact`], so one user id becomes the same `<user-id-1>`
//! everywhere.
//!
//! Removed, in this order per line: saved-session lines and chat channel text
//! (`[FLog::...Chat...]`, and the same under `DFLog` and `SFLog`) and share links
//! (`ShareLink`), replaced by a marker, as is what a profile's VPN check printed;
//! ids and names already learned, ids in a `/users/` path, the home directory (`~`), `/home/<name>`
//! and profile names, often the account's, a short one or a word only in quotes or a path; the
//! value after any key naming a secret, a user id, a username or typed text
//! (`text=`); every URL's query, fragment and `user:pass@`, since an
//! authentication URL is identified by its query; and any `_|WARNING:` value,
//! how Roblox starts a session cookie.
//!
//! It is pattern matching and will miss a secret nobody thought of, so the user
//! is told it is redacted, not safe, and the rules are over-eager on purpose.
//! No core file is ever included: it holds the client's memory, session and
//! all.

use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use crate::profile::Build;

/// The most of one log kept, from its end. A log from a long game can run to
/// tens of megabytes and the interesting part is the tail.
const LOG_BYTES: u64 = 2 * 1024 * 1024;
/// How much of the beginning of a session file is kept as well. It names the
/// versions, the graphics card and the settings of the run.
pub(crate) const START_BYTES: u64 = 256 * 1024;
/// How many engine logs per build.
const ENGINE_LOGS: usize = 2;
/// How many launcher session files: this one and the one before, because a
/// crash is often reported from the session after it.
const SESSION_LOGS: usize = 2;

const SESSION_MARKER: &str = "    (a line about the saved session was left out)";

/// Whether a line is about the saved session, and so never shown or kept. By
/// target, so that a new line in those modules is covered; the bracketed
/// markers are for lines without one (the arm64 guest path, logs older than
/// ADR-075).
pub fn is_session_line(line: &str) -> bool {
    if line.contains("[cookies]") || line.contains("[identity]") {
        return true;
    }
    let mut words = line.split_whitespace().peekable();
    words.next_if(|w| crate::session_log::already_stamped(w));
    if words.next_if_eq(&"[game").is_some() {
        words.next();
    }
    if !words.next().is_some_and(|level| ["TRACE", "DEBUG", "INFO", "WARN", "ERROR"].contains(&level)) {
        return false;
    }
    let target = words.next().and_then(|w| w.strip_suffix(':')).unwrap_or("");
    matches!(target.split("::").next(), Some("cookies" | "identity"))
}

/// Names that are words rather than accounts: log targets, and words of Cordial's
/// own messages that an account, a PC's user or a profile is likely to be called.
/// Replacing one wherever it occurs mangles ordinary lines, and the gaps then say
/// what the name is.
#[rustfmt::skip]
const NOT_A_NAME: &[&str] = &[
    "roblox", "default", "guest", "user", "player", "true", "false", "null", "none", "unknown", "nil", "cordial",
    "accessibility", "account", "admin", "amd", "android", "app", "arch", "assets", "audio", "bar", "base",
    "battery", "bazzite", "bit", "box", "bridge", "browser", "buffer", "build", "cache", "call", "card", "channel",
    "character", "client", "clipboard", "code", "computer", "core", "data", "date", "debian", "deck", "desktop",
    "dev", "device", "disk", "display", "draw", "driver", "engine", "error", "eye", "fedora", "field", "file",
    "flag", "flags", "float", "fonts", "frame", "full", "game", "gamemode", "gamepad", "gamer", "games", "gate",
    "gnome", "graphics", "half", "hand", "health", "help", "hidden", "hitch", "home", "host", "input", "intel",
    "item", "kde", "kernel", "key", "keyboard", "keys", "laptop", "last", "launch", "launcher", "layer", "limit",
    "line", "linker", "linux", "list", "live", "load", "local", "lock", "log", "logo", "loop", "looper", "machine",
    "main", "manager", "match", "media", "memory", "menu", "mirror", "mode", "monitor", "mouse", "native", "new",
    "nice", "night", "nobody", "nvidia", "object", "old", "one", "open", "order", "output", "owner", "page", "peak",
    "phone", "picture", "pipewire", "place", "platform", "play", "plugin", "plugins", "pointer", "presence",
    "present", "private", "probe", "process", "profile", "pulse", "pump", "quest", "record", "render", "report",
    "right", "ring", "root", "round", "run", "same", "scale", "screen", "search", "seat", "secret", "secrets",
    "server", "session", "settings", "shape", "signal", "silence", "six", "size", "sleigh", "socket", "sound",
    "source", "stack", "start", "startup", "state", "stats", "steam", "stream", "super", "surface", "sweep",
    "system", "table", "target", "task", "test", "thread", "time", "timer", "title", "touch", "trace", "trip",
    "turn", "two", "ubuntu", "update", "usage", "version", "video", "view", "virtual", "voice", "vulkan", "wayland",
    "web", "webview", "will", "win", "window", "windows", "with", "worker", "writer", "xml", "yes", "zero",
];

fn is_ordinary_word(name: &str) -> bool {
    NOT_A_NAME.contains(&name.to_ascii_lowercase().as_str())
}

/// What [`Redactor`] puts between `<` and `>`, without the number.
const PLACEHOLDERS: &[&str] =
    &["user-id", "username", "os-user", "user", "profile", "redacted", "withheld", "query removed", "removed"];

/// Whether `text[start..end]` is part of a placeholder. A session file is
/// redacted as it is written and again for a report, so a name can meet one.
fn in_placeholder(text: &str, start: usize, end: usize) -> bool {
    let (Some(open), Some(close)) = (text[..start].rfind('<'), text[end..].find('>')) else { return false };
    let inner = text[open + 1..end + close].trim_end_matches(|c: char| c.is_ascii_digit());
    PLACEHOLDERS.contains(&inner.trim_end_matches('-'))
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Secret,
    UserId,
    UserName,
    Text,
}

struct Hit {
    start: usize,
    end: usize,
    kind: Kind,
}

fn is_ident(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

/// What a key says about the value after it.
fn classify(ident: &str) -> Option<Kind> {
    let l = ident.to_ascii_lowercase();
    if l.contains("roblosecurity") {
        return Some(Kind::Secret);
    }
    const SECRET: &[&str] = &[
        "ticket",
        "token",
        "secret",
        "password",
        "passwd",
        "cookie",
        "authorization",
        "apikey",
        "api_key",
        "api-key",
        "sessionid",
        "session_id",
        "sessionkey",
        "gameinfo",
        "placelauncherurl",
        "launchdata",
        "credential",
    ];
    if SECRET.iter().any(|s| l.ends_with(s)) {
        return Some(Kind::Secret);
    }
    for s in ["userid", "user_id", "user-id"] {
        if l.ends_with(s) {
            return Some(Kind::UserId);
        }
    }
    for s in ["username", "user_name", "displayname", "display_name", "loginname"] {
        if l.ends_with(s) {
            return Some(Kind::UserName);
        }
    }
    if l == "text" || ["typedtext", "inputtext", "committext", "preedit"].iter().any(|s| l.ends_with(s)) {
        return Some(Kind::Text);
    }
    None
}

/// Every `key: value` or `key=value` in `line` whose key says what the value
/// is. Non-overlapping, in order.
fn keyed_hits(line: &str) -> Vec<Hit> {
    let b = line.as_bytes();
    let mut hits = Vec::new();
    let mut i = 0;
    while i < b.len() {
        if !is_ident(b[i]) {
            i += 1;
            continue;
        }
        let s = i;
        while i < b.len() && is_ident(b[i]) {
            i += 1;
        }
        let ident = &line[s..i];
        // `input::text: ` is a log target (ADR-075), not a key: read as one, it
        // cost every text-entry line its first word.
        if line[..i].ends_with("input::text") && line[i..].starts_with(": ") {
            continue;
        }
        let Some(kind) = classify(ident) else { continue };
        let lower = ident.to_ascii_lowercase();

        let mut j = i;
        if j < b.len() && (b[j] == b'"' || b[j] == b'\'') {
            j += 1;
        }
        while j < b.len() && b[j] == b' ' {
            j += 1;
        }
        if j >= b.len() {
            continue;
        }
        match b[j] {
            b'=' | b':' => j += 1,
            // The Netscape cookie-jar layout puts the value after a tab.
            b'\t' if lower.contains("roblosecurity") => j += 1,
            _ => continue,
        }
        if b[j - 1] == b':' && line[j..].starts_with("//") {
            continue;
        }
        while j < b.len() && (b[j] == b' ' || b[j] == b'\t') {
            j += 1;
        }
        if j >= b.len() {
            continue;
        }

        let (vs, ve) = if b[j] == b'"' || b[j] == b'\'' {
            let q = b[j];
            let mut k = j + 1;
            while k < b.len() && b[k] != q {
                if b[k] == b'\\' {
                    k += 1;
                }
                k += 1;
            }
            (j + 1, k.min(b.len()))
        } else if lower.ends_with("cookie") || lower.ends_with("authorization") {
            // A header's value runs to the end of the line and has spaces and
            // semicolons in it.
            (j, b.len())
        } else {
            let plus_stops = lower == "gameinfo" || lower == "placelauncherurl";
            let mut k = j;
            while k < b.len()
                && !(b[k].is_ascii_whitespace()
                    || matches!(b[k], b';' | b',' | b'&' | b'"' | b'\'' | b'}' | b')' | b']' | b'>')
                    || (plus_stops && b[k] == b'+'))
            {
                k += 1;
            }
            (j, k)
        };
        if vs >= ve {
            continue;
        }
        let value = &line[vs..ve];
        // Already a placeholder, or a length like `<5 bytes, 5 chars>`.
        if value.starts_with('<') {
            i = ve;
            continue;
        }
        let lowered = value.to_ascii_lowercase();
        if matches!(lowered.as_str(), "null" | "none" | "nil" | "true" | "false" | "0") {
            i = ve;
            continue;
        }
        if kind == Kind::UserId && !value.bytes().all(|c| c.is_ascii_digit()) {
            i = ve;
            continue;
        }
        hits.push(Hit { start: vs, end: ve, kind });
        i = ve;
    }
    hits
}

/// Cut every URL's query, fragment and credentials.
fn strip_urls(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    loop {
        let Some(p) = rest.find("://") else {
            out.push_str(rest);
            return out;
        };
        let b = rest.as_bytes();
        let mut e = p + 3;
        while e < b.len() && !matches!(b[e], b' ' | b'\t' | b'"' | b'\'' | b'<' | b'>' | b')' | b']' | b'}' | b'|') {
            e += 1;
        }
        let url = &rest[p + 3..e];
        let auth_end = url.find(['/', '?', '#']).unwrap_or(url.len());
        let (auth, tail) = url.split_at(auth_end);
        let auth = auth.rsplit('@').next().unwrap_or(auth);
        let cut = tail.find(['?', '#']);
        let path = cut.map_or(tail, |k| &tail[..k]);
        out.push_str(&rest[..p + 3]);
        out.push_str(auth);
        out.push_str(path);
        match cut.map(|k| &tail[k..]) {
            // Nothing in it, or a placeholder from an earlier pass is next.
            Some(empty @ ("?" | "#")) => out.push_str(empty),
            Some(query) if query.starts_with('?') => out.push_str("?<query removed>"),
            Some(_) => out.push_str("#<removed>"),
            None => {}
        }
        rest = &rest[e..];
    }
}

/// Replace every `_|WARNING:...` run, which is how a Roblox session cookie
/// begins wherever it turns up.
fn strip_warning_tokens(line: &str) -> String {
    let mut out = String::with_capacity(line.len());
    let mut rest = line;
    while let Some(p) = rest.find("_|WARNING") {
        out.push_str(&rest[..p]);
        out.push_str("<redacted>");
        let tail = &rest[p..];
        let end = tail.find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | ';' | ',')).unwrap_or(tail.len());
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// Replace whole-word occurrences of `needle`, but for those in a placeholder.
/// `boundary` says which bytes count as part of a word and so forbid a match from
/// touching them.
fn replace_bounded(text: &str, needle: &str, with: &str, boundary: fn(u8) -> bool) -> String {
    if needle.is_empty() || !text.contains(needle) {
        return text.to_string();
    }
    let b = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    let mut from = 0;
    while let Some(off) = text[from..].find(needle) {
        let s = from + off;
        let e = s + needle.len();
        let before_ok = s == 0 || !boundary(b[s - 1]);
        let after_ok = e >= b.len() || !boundary(b[e]);
        if before_ok && after_ok && !in_placeholder(text, s, e) {
            out.push_str(&text[last..s]);
            out.push_str(with);
            last = e;
        }
        from = e;
    }
    out.push_str(&text[last..]);
    out
}

fn is_digit(b: u8) -> bool {
    b.is_ascii_digit()
}

fn is_word(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Digits after `/users/` or `/user/`, which carry an id with no key.
fn path_ids(line: &str) -> Vec<String> {
    let mut ids = Vec::new();
    for marker in ["/users/", "/user/"] {
        let mut rest = line;
        while let Some(p) = rest.find(marker) {
            let after = &rest[p + marker.len()..];
            let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
            if digits.len() >= 5 {
                ids.push(digits);
            }
            rest = after;
        }
    }
    ids
}

/// Who is running Cordial, for the parts of a log that name the machine.
#[derive(Default, Clone, Debug)]
pub struct Identity {
    pub home: Option<String>,
    pub os_user: Option<String>,
    pub profiles: Vec<String>,
}

impl Identity {
    /// From the environment and the profile directory.
    pub fn here() -> Identity {
        Identity {
            home: std::env::var("HOME").ok().filter(|h| h.len() > 1),
            os_user: std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).ok(),
            profiles: crate::profile::list(),
        }
    }
}

/// Redacts text, with placeholders that stay the same across everything it is
/// shown. See the module documentation for the rules.
#[derive(Default)]
pub struct Redactor {
    identity: Identity,
    ids: Vec<String>,
    names: Vec<String>,
}

impl Redactor {
    pub fn new(identity: Identity) -> Redactor {
        Redactor { identity, ids: Vec::new(), names: Vec::new() }
    }

    /// First pass: remember every id and name `text` reveals. Call on every
    /// source before redacting any of them.
    pub fn learn(&mut self, text: &str) {
        for line in text.lines() {
            if is_session_line(line) {
                continue;
            }
            for hit in keyed_hits(line) {
                let value = &line[hit.start..hit.end];
                match hit.kind {
                    Kind::UserId => self.note_id(value),
                    Kind::UserName => self.note_name(value),
                    _ => {}
                }
            }
            for id in path_ids(line) {
                self.note_id(&id);
            }
        }
    }

    fn note_id(&mut self, id: &str) {
        if id.len() >= 5 && !self.ids.iter().any(|i| i == id) {
            self.ids.push(id.to_string());
        }
    }

    fn note_name(&mut self, name: &str) {
        if name.len() >= 3 && !is_ordinary_word(name) && !self.names.iter().any(|n| n == name) {
            self.names.push(name.to_string());
        }
    }

    fn id_placeholder(&self, id: &str) -> String {
        match self.ids.iter().position(|i| i == id) {
            Some(n) => format!("<user-id-{}>", n + 1),
            None => "<user-id>".to_string(),
        }
    }

    fn name_placeholder(&self, name: &str) -> String {
        match self.names.iter().position(|n| n == name) {
            Some(n) => format!("<username-{}>", n + 1),
            None => "<username>".to_string(),
        }
    }

    /// Redact a whole text, line by line.
    pub fn redact(&self, text: &str) -> String {
        let mut out = String::with_capacity(text.len());
        for line in text.lines() {
            out.push_str(&self.redact_line(line));
            out.push('\n');
        }
        out
    }

    /// Redact one line.
    pub fn redact_line(&self, line: &str) -> String {
        if is_session_line(line) {
            return SESSION_MARKER.to_string();
        }
        if let Some(prefix) = withheld_prefix(line) {
            return format!("{prefix} (message withheld)");
        }
        if let Some((before, _)) = line.split_once(cordial_host_core::network::CHECK_OUTPUT) {
            return format!("{before}(what the VPN check printed was left out)");
        }

        let mut s = line.to_string();
        for (n, id) in self.ids.iter().enumerate() {
            s = replace_bounded(&s, id, &format!("<user-id-{}>", n + 1), is_digit);
        }
        // The session file is redacted as it is written, with nothing learnt.
        for id in path_ids(&s) {
            s = replace_bounded(&s, &id, "<user-id>", is_digit);
        }
        for (n, name) in self.names.iter().enumerate() {
            s = replace_bounded(&s, name, &format!("<username-{}>", n + 1), is_word);
        }
        if let Some(home) = &self.identity.home {
            s = s.replace(home.as_str(), "~");
        }
        if let Some(user) = &self.identity.os_user
            && user.len() >= 3
            && !is_ordinary_word(user)
        {
            s = replace_bounded(&s, user, "<os-user>", is_word);
        }
        s = replace_after(&s, "/home/", "<user>");
        s = replace_after(&s, "instances/", "<profile>");
        // With the slash, or OpenXR's `/interaction_profiles/` would match.
        s = replace_after(&s, "/profiles/", "<profile>");
        for profile in self.identity.profiles.iter().filter(|p| !p.is_empty() && *p != "default") {
            if profile.len() >= 4 && !is_ordinary_word(profile) {
                s = replace_bounded(&s, profile, "<profile>", is_word);
                continue;
            }
            // Anywhere, one this short or a word such as `main` would be part of
            // ordinary lines. These are the ways a line gives a profile's name.
            for (before, after) in [("\"", "\""), ("“", "”")] {
                s = s.replace(&format!("{before}{profile}{after}"), &format!("{before}<profile>{after}"));
            }
            s = replace_bounded(&s, &format!("--profile {profile}"), "--profile <profile>", is_word);
        }

        let hits = keyed_hits(&s);
        for hit in hits.iter().rev() {
            let value = s[hit.start..hit.end].to_string();
            let with = match hit.kind {
                Kind::Secret => "<redacted>".to_string(),
                Kind::UserId => self.id_placeholder(&value),
                Kind::UserName => self.name_placeholder(&value),
                Kind::Text => "<withheld>".to_string(),
            };
            s.replace_range(hit.start..hit.end, &with);
        }

        strip_warning_tokens(&strip_urls(&s))
    }
}

/// Replace the path segment after each `marker` with `with`, unless it already
/// is a placeholder or the stock `default` profile.
fn replace_after(text: &str, marker: &str, with: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(p) = rest.find(marker) {
        let (head, tail) = rest.split_at(p + marker.len());
        out.push_str(head);
        let end = tail
            .find(|c: char| c == '/' || c.is_whitespace() || matches!(c, '"' | '\'' | ':' | ',' | ')' | '>'))
            .unwrap_or(tail.len());
        let segment = &tail[..end];
        if segment.is_empty() || segment.starts_with('<') || segment.starts_with('~') || segment == "default" {
            out.push_str(segment);
        } else {
            out.push_str(with);
        }
        rest = &tail[end..];
    }
    out.push_str(rest);
    out
}

/// The line up to and including its channel, if that channel carries what
/// people said or a share link, or `None`. Dynamic and synced channels print as `DFLog` and
/// `SFLog`. The earliest match wins, so a tag typed into a message is not kept.
fn withheld_prefix(line: &str) -> Option<&str> {
    line.match_indices('[').find_map(|(p, _)| {
        let tag = ["[FLog::", "[DFLog::", "[SFLog::"].into_iter().find(|t| line[p..].starts_with(t))?;
        let close = p + line[p..].find(']')?;
        let channel = line[p + tag.len()..close].to_ascii_lowercase();
        // What a share link stands for can be the way into a private server.
        (channel.contains("chat") || channel.contains("sharelink")).then(|| &line[..=close])
    })
}

/// A log file chosen for the archive.
#[derive(Debug, Clone)]
pub struct LogFile {
    pub label: &'static str,
    pub name: String,
    pub text: String,
    pub cut: bool,
}

/// The newest engine logs in `dir`: `*_last.log` first, and any `*.log` if the
/// engine has not rotated one yet.
pub fn newest_engine_logs(dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut all: Vec<(std::time::SystemTime, PathBuf, bool)> = read
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let name = path.file_name()?.to_str()?.to_string();
            if !name.ends_with(".log") {
                return None;
            }
            let modified = e.metadata().ok()?.modified().ok()?;
            Some((modified, path, name.ends_with("_last.log")))
        })
        .collect();
    let any_last = all.iter().any(|(_, _, last)| *last);
    if any_last {
        all.retain(|(_, _, last)| *last);
    }
    all.sort_by_key(|l| std::cmp::Reverse(l.0));
    all.into_iter().take(ENGINE_LOGS).map(|(_, p, _)| p).collect()
}

/// The macOS client's logs, from `Library/Logs/Roblox` in the profile's
/// Rosemary prefix. A file that resolves outside its own place (a symlink on
/// the way) is left out, so the archive cannot be made to carry another file.
fn mac_logs(profile_dir: &Path) -> Vec<PathBuf> {
    let prefix = crate::rosemary_login::prefix_for(profile_dir);
    let (Ok(real), Some(home)) = (prefix.canonicalize(), crate::rosemary_login::prefix_home(&prefix)) else {
        return Vec::new();
    };
    newest_engine_logs(&home.join("Library/Logs/Roblox"))
        .into_iter()
        .filter(|p| {
            p.is_file()
                && p.strip_prefix(&prefix).is_ok_and(|rest| p.canonicalize().is_ok_and(|c| c == real.join(rest)))
        })
        .collect()
}

/// The newest engine logs a profile has, from every runtime it has been played in.
fn engine_logs(profile_dir: &Path) -> Vec<LogFile> {
    let found = [
        ("phone", newest_engine_logs(&crate::freeze_recovery::logs_dir(profile_dir, Build::Phone))),
        ("quest", newest_engine_logs(&crate::freeze_recovery::logs_dir(profile_dir, Build::Quest))),
        ("mac", mac_logs(profile_dir)),
    ];
    let mut engine = Vec::new();
    for (label, paths) in found {
        for path in paths {
            let Ok((text, cut)) = read_tail(&path, LOG_BYTES) else { continue };
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("engine.log").to_string();
            engine.push(LogFile { label, name, text, cut });
        }
    }
    engine
}

/// A session file's beginning and its last [`LOG_BYTES`], reaching into the
/// rolled files `session_log` leaves beside a long one.
pub(crate) fn read_session(path: &Path) -> std::io::Result<String> {
    let (mut tail, mut cut) = read_tail(path, LOG_BYTES)?;
    let room = LOG_BYTES.saturating_sub(tail.len() as u64);
    if !cut
        && room > 0
        && let Ok((older, older_cut)) = read_tail(&path.with_extension("log.1"), room)
    {
        tail.insert_str(0, &older);
        cut = older_cut;
    }
    if !cut {
        return Ok(tail);
    }
    let kept = path.with_extension("log.start");
    let (from, most) = if kept.exists() {
        (kept.as_path(), START_BYTES)
    } else {
        // Not rolled yet: stop where the tail begins.
        (path, START_BYTES.min(std::fs::metadata(path)?.len().saturating_sub(LOG_BYTES)))
    };
    let mut start = Vec::new();
    std::fs::File::open(from)?.take(most).read_to_end(&mut start)?;
    let start = String::from_utf8_lossy(&start);
    let start = &start[..start.rfind('\n').map_or(0, |nl| nl + 1)];
    Ok(format!("{start}(the middle of this log was left out)\n{tail}"))
}

/// The last `most` bytes of a file, from a line boundary.
fn read_tail(path: &Path, most: u64) -> std::io::Result<(String, bool)> {
    let mut file = std::fs::File::open(path)?;
    let len = file.metadata()?.len();
    let cut = len > most;
    if cut {
        file.seek(SeekFrom::Start(len - most))?;
    }
    let mut bytes = Vec::new();
    file.take(most).read_to_end(&mut bytes)?;
    let mut text = String::from_utf8_lossy(&bytes).into_owned();
    if cut && let Some(nl) = text.find('\n') {
        text.drain(..=nl);
    }
    Ok((text, cut))
}

/// Everything that goes in the archive, before redaction.
#[derive(Default)]
pub struct Inputs {
    pub diagnostics: String,
    /// Launcher session files, newest first.
    pub launcher: Vec<LogFile>,
    pub client: Option<(Vec<String>, String)>,
    pub health: Vec<String>,
    pub engine: Vec<LogFile>,
    pub coredump: String,
    pub identity: Identity,
}

/// One file in the archive.
pub struct Entry {
    pub name: String,
    pub data: Vec<u8>,
}

fn safe_name(name: &str) -> String {
    name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') { c } else { '_' }).collect()
}

/// Redact `inputs` and lay out the archive's files.
pub fn entries(inputs: &Inputs) -> Vec<Entry> {
    let mut redactor = Redactor::new(inputs.identity.clone());
    redactor.learn(&inputs.diagnostics);
    for log in &inputs.launcher {
        redactor.learn(&log.text);
    }
    if let Some((lines, command)) = &inputs.client {
        redactor.learn(&lines.join("\n"));
        redactor.learn(command);
    }
    redactor.learn(&inputs.health.join("\n"));
    for log in &inputs.engine {
        redactor.learn(&log.text);
    }

    let mut out = Vec::new();
    let mut add = |name: &str, text: String| out.push(Entry { name: name.to_string(), data: text.into_bytes() });

    let mut listed = vec![("diagnostics.txt", "the Report a Problem block, with the machine checks")];
    add("diagnostics.txt", redactor.redact(&inputs.diagnostics));

    let mut launcher_listed = Vec::new();
    for log in &inputs.launcher {
        let name = format!("launcher/{}", safe_name(&log.name));
        add(&name, redactor.redact(&log.text));
        launcher_listed.push(name);
    }

    match &inputs.client {
        Some((lines, command)) => {
            let body = format!(
                "{}\nIt was started with:\n{}\n",
                redactor.redact(&lines.join("\n")).trim_end(),
                redactor.redact_line(command)
            );
            add("client-output.log", body);
        }
        None => add("client-output.log", "No client was started this session.\n".into()),
    }
    listed.push(("client-output.log", "the last 200 lines of the most recent client, and its command line"));

    if inputs.health.is_empty() {
        add("health.log", "No `[cordial] health:` line was seen this session.\n".into());
    } else {
        add("health.log", redactor.redact(&inputs.health.join("\n")));
    }
    listed.push(("health.log", "the last `[cordial] health:` lines"));

    let mut engine_listed = Vec::new();
    for log in &inputs.engine {
        let name = format!("engine/{}-{}", log.label, safe_name(&log.name));
        let note = if log.cut { "(the start of this log was cut to its last 2 MiB)\n" } else { "" };
        add(&name, format!("{note}{}", redactor.redact(&log.text)));
        engine_listed.push(name);
    }

    add("coredump.txt", redactor.redact(&inputs.coredump));
    listed.push(("coredump.txt", "whether a core dump exists, and the command to read it; no core file is included"));

    let mut readme = format!("Cordial log archive, made by {}.\n\nFiles:\n", crate::version::full());
    for (name, what) in &listed {
        readme.push_str(&format!("  {name}  {what}\n"));
    }
    if launcher_listed.is_empty() {
        readme.push_str("  launcher/  no launcher log was found on disk, or log capture was switched off\n");
    }
    for name in &launcher_listed {
        readme.push_str(&format!(
            "  {name}  everything the launcher printed in one session, every client run included\n"
        ));
    }
    if engine_listed.is_empty() {
        readme.push_str("  engine/  no Roblox engine log was found for this profile\n");
    }
    for name in &engine_listed {
        readme.push_str(&format!("  {name}  the engine's own log, newest first\n"));
    }
    readme.push_str(
        "\nRedacted before writing: cookie, ticket, token, password and authorization values; \
         every URL's query string; user ids and usernames (replaced by numbered placeholders, the \
         same throughout this archive); chat channels; typed text; your home directory and \
         profile names.\n\
         The machine's hostname is kept in diagnostics.txt, as it is when you press Copy. \
         That is pattern matching, so read the files before you post them if the account \
         matters to you. Core files are never included.\n",
    );
    out.insert(0, Entry { name: "README.txt".into(), data: readme.into_bytes() });
    out
}

/// The archive's tamper check: one tag per entry, then one over those lines.
const MANIFEST: &str = "manifest.txt";
/// Public, like the rest of the source, so this catches a hand edit and not
/// somebody who reads this line and recomputes the tags.
const MANIFEST_KEY: &[u8] = b"cordial log archive manifest v1";
/// The most of one entry [`verify`] reads, since the archive is somebody else's.
const VERIFY_BYTES: u64 = 16 * 1024 * 1024;

fn tag(parts: &[&[u8]]) -> String {
    let mut ctx = ring::hmac::Context::with_key(&ring::hmac::Key::new(ring::hmac::HMAC_SHA256, MANIFEST_KEY));
    for part in parts {
        ctx.update(part);
    }
    ctx.sign().as_ref().iter().map(|b| format!("{b:02x}")).collect()
}

fn manifest(entries: &[Entry]) -> String {
    let mut out: String =
        entries.iter().map(|e| format!("{}  {}\n", tag(&[e.name.as_bytes(), b"\0", &e.data]), e.name)).collect();
    let total = tag(&[out.as_bytes()]);
    out.push_str(&total);
    out.push('\n');
    out
}

/// Each file of a saved archive against its manifest, as (name, `OK`, `changed`,
/// `added` or `missing`). `None` when there is no manifest.
pub fn verify(zip: &[u8]) -> Result<Option<Vec<(String, &'static str)>>, String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(zip)).map_err(|e| e.to_string())?;
    let mut found = Vec::new();
    let mut listing = None;
    for i in 0..archive.len() {
        let file = archive.by_index(i).map_err(|e| e.to_string())?;
        if file.is_dir() {
            continue;
        }
        let name = file.name().map_err(|e| e.to_string())?.into_owned();
        let mut data = Vec::new();
        file.take(VERIFY_BYTES).read_to_end(&mut data).map_err(|e| format!("{name}: {e}"))?;
        if name == MANIFEST {
            listing = Some(String::from_utf8_lossy(&data).into_owned());
        } else {
            found.push((name, data));
        }
    }
    let Some(listing) = listing else { return Ok(None) };

    let body = listing.trim_end_matches('\n');
    let (lines, total) = body.rsplit_once('\n').map_or(("", body), |(l, t)| (l, t));
    let mut expected: Vec<(&str, &str)> =
        lines.lines().filter_map(|l| l.split_once("  ")).map(|(t, n)| (n, t)).collect();

    let mut out = Vec::new();
    if tag(&[lines.as_bytes(), b"\n"]) != total {
        out.push((MANIFEST.to_string(), "changed"));
    }
    for (name, data) in found {
        let state = match expected.iter().position(|(n, _)| *n == name) {
            Some(at) if expected.remove(at).1 == tag(&[name.as_bytes(), b"\0", &data]) => "OK",
            Some(_) => "changed",
            None => "added",
        };
        out.push((name, state));
    }
    out.extend(expected.iter().map(|(n, _)| (n.to_string(), "missing")));
    Ok(Some(out))
}

/// The archive as `.zip` bytes, with its manifest last.
pub fn zip_bytes(entries: &[Entry]) -> Result<Vec<u8>, String> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let manifest = Entry { name: MANIFEST.into(), data: manifest(entries).into_bytes() };
    for entry in entries.iter().chain([&manifest]) {
        writer.start_file(entry.name.as_str(), options).map_err(|e| e.to_string())?;
        writer.write_all(&entry.data).map_err(|e| e.to_string())?;
    }
    writer.finish().map(|c| c.into_inner()).map_err(|e| e.to_string())
}

/// What `coredumpctl list cordial-run` said, as the text of `coredump.txt`.
pub fn coredump_text(listing: Result<String, String>) -> String {
    const HOW: &str = "\nTo list them:   coredumpctl list cordial-run\n\
                       To read one:    coredumpctl info cordial-run\n\
                       To save one:    coredumpctl dump cordial-run -o cordial.core\n\
                       A core file holds the client's memory, session included, so this archive never \
                       carries one. Keep it, and say so in the issue; a maintainer will say how to share it.\n";
    match listing {
        Err(why) => format!(
            "Cordial could not check for a core dump: {why}.\nIf the client crashed, run this on the host:\n{HOW}"
        ),
        Ok(text) => {
            let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
            match lines.last() {
                None => format!("systemd-coredump has no core dump of cordial-run.\n{HOW}"),
                Some(newest) => format!(
                    "systemd-coredump has {} core dump(s) of cordial-run. Newest:\n  {newest}\n{HOW}",
                    lines.len()
                ),
            }
        }
    }
}

fn coredump_listing() -> Result<String, String> {
    if Path::new("/.flatpak-info").exists() {
        return Err("Cordial is running inside the Flatpak sandbox, which cannot see the host's coredumpctl".into());
    }
    let out = std::process::Command::new("coredumpctl")
        .args(["list", "--no-pager", "--no-legend", "-q", "cordial-run"])
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("coredumpctl did not run ({e})"))?;
    // Exit 1 with nothing on stdout is how it says there are none.
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Which session files to send: the one this launcher writes, then the newest.
/// Starting Cordial while it is open writes a file of two lines and hands over to
/// the open one, and two of those pushed the session with the games out.
fn chosen_sessions(current: Option<PathBuf>, newest_first: Vec<PathBuf>) -> Vec<PathBuf> {
    let others = newest_first.into_iter().filter(|path| Some(path) != current.as_ref());
    current.iter().cloned().chain(others).take(SESSION_LOGS).collect()
}

/// Read everything the archive holds from this session and the profile.
pub fn gather(profile: &str, diagnostics: String) -> Inputs {
    let engine = crate::profile::dir(profile).map(|d| engine_logs(&d)).unwrap_or_default();
    let mut launcher = Vec::new();
    if let Some(dir) = crate::session_log::logs_dir() {
        let files = crate::session_log::session_files(&dir);
        for path in chosen_sessions(crate::session_log::current_file(), files) {
            let Ok(text) = read_session(&path) else { continue };
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("cordial.log").to_string();
            launcher.push(LogFile { label: "launcher", name, text, cut: false });
        }
    }
    Inputs {
        diagnostics,
        launcher,
        client: crate::session_log::last_client(),
        health: crate::session_log::health_lines(),
        engine,
        coredump: coredump_text(coredump_listing()),
        identity: Identity::here(),
    }
}

/// The finished `.zip` for `profile`. Blocks on a subprocess and on file
/// reads, so call it from a worker.
pub fn export(profile: &str, diagnostics: String) -> Result<Vec<u8>, String> {
    zip_bytes(&entries(&gather(profile, diagnostics)))
}

#[cfg(test)]
mod tests;
