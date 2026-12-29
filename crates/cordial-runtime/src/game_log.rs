//! What the engine's own log says about joining and leaving a game. Cordial only
//! reads the file, so this runs into neither ADR-001 nor ADR-003, and feeds
//! `bloxstrap_rpc`'s parser.
//!
//! The markers, from a real capture of the same engine:
//!
//! ```text
//! [FLog::GameJoinLoadTime] Report game_join_loadtime: sid:6baeb082-..., \
//!     clienttime:..., join_time:1.2011154180, referral_page:, \
//!     placeid:17625359962, userid:1826805362, universeid:6035872082,
//! [FLog::Network] UDMUX Address = 128.116.51.33, Port = 50363 | \
//!     RCC Server Address = 10.60.2.168, Port = 50363
//! [FLog::SingleSurfaceApp] leaveUGCGameInternal
//! ```
//!
//! **The log carries no game name**, only ids. **`UDMUX Address` is the server's
//! address, not its location**; `server_place` looks that up in a table Cordial
//! ships, so nobody is asked (ADR-083).

use std::io::{BufRead, BufReader, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

pub use cordial_runtime_core::game_log::{parse_line, Event};

/// How often the directory is re-scanned for a newer log file. The engine writes
/// one log per session, so this only has to notice it appearing.
const RESCAN: Duration = Duration::from_secs(1);

/// Tails the newest log in a directory, reporting whole lines as they land.
/// Polled rather than inotify-backed, because `looper::pump` polls anyway and
/// must never block.
pub struct Watcher {
    dir: PathBuf,
    /// The file being followed and how far into it has been read. An offset, so a
    /// truncated or rotated file is noticed.
    current: Option<(PathBuf, u64)>,
    last_scan: Option<Instant>,
    /// A partial final line, held until its newline arrives: a poll can land
    /// mid-line, and either half alone parses as nothing. Bytes, because it can
    /// also land inside a character.
    partial: Vec<u8>,
}

impl Watcher {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into(), current: None, last_scan: None, partial: Vec::new() }
    }

    /// Whatever has been written since the last call. Never blocks or errors: the
    /// log appears some seconds into startup, so "not there yet" is ordinary.
    pub fn poll(&mut self) -> Vec<Event> {
        self.rescan_if_due();
        let Some((path, offset)) = self.current.clone() else { return Vec::new() };

        let Ok(file) = std::fs::File::open(&path) else { return Vec::new() };
        let len = file.metadata().map(|m| m.len()).unwrap_or(0);
        if len < offset {
            // Truncated or replaced under the same name. Start again rather
            // than read from an offset that no longer means anything.
            self.current = Some((path.clone(), 0));
            self.partial.clear();
            return Vec::new();
        }
        if len == offset {
            return Vec::new();
        }

        let mut reader = BufReader::new(file);
        if reader.seek(SeekFrom::Start(offset)).is_err() {
            return Vec::new();
        }

        let mut events = Vec::new();
        let mut read = offset;
        // Bytes, not `read_line`: a game can print any, and failing on one that
        // is not UTF-8 would leave the offset in front of it for good.
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    read += n as u64;
                    self.partial.extend_from_slice(&line);
                    // With no newline the writer is mid-line: held, and counted
                    // in the offset, so the rest is joined onto it next poll.
                    if line.ends_with(b"\n") {
                        if let Some(event) = parse_line(String::from_utf8_lossy(&self.partial).trim_end()) {
                            events.push(event);
                        }
                        self.partial.clear();
                    }
                }
            }
        }
        self.current = Some((path, read));
        events
    }

    /// Adopt the newest `*.log` by modification time, if not already following it.
    fn rescan_if_due(&mut self) {
        let now = Instant::now();
        if self.last_scan.is_some_and(|t| now.duration_since(t) < RESCAN) {
            return;
        }
        self.last_scan = Some(now);

        let Some(newest) = newest_log(&self.dir) else { return };
        if self.current.as_ref().is_some_and(|(p, _)| *p == newest) {
            return;
        }
        // Start at zero: the file is this session's, and a join during startup
        // still counts.
        tracing::info!(target: "engine", "the engine's own log is {}", newest.display());
        self.current = Some((newest, 0));
        self.partial.clear();
    }
}

/// The most recently modified `*.log` in `dir`.
fn newest_log(dir: &Path) -> Option<PathBuf> {
    let mut best: Option<(std::time::SystemTime, PathBuf)> = None;
    for entry in std::fs::read_dir(dir).ok()?.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|e| e != "log") {
            continue;
        }
        let Ok(modified) = entry.metadata().and_then(|m| m.modified()) else { continue };
        if best.as_ref().is_none_or(|(t, _)| modified > *t) {
            best = Some((modified, path));
        }
    }
    best.map(|(_, p)| p)
}

// ------------------------------------------------------------- the live one
//
// One watcher for the process, polled from `looper::pump` beside the cookie
// flush -- the same kind of cheap per-tick housekeeping, and on the same
// thread, so nothing here needs a lock against the engine.

/// Where the engine writes its logs, for this profile: under the same root
/// `bin/load/` builds, from the same function (ADR-053).
fn logs_dir() -> PathBuf {
    crate::profile::engine_data().join("files/appData/logs")
}

/// `CORDIAL_CLOSE_ON_LEAVE=1`: exit when the user leaves a game. Off unless asked
/// for, because closing somebody's client is hard to undo. The shell's
/// `settings.set` can change it live (ADR-044).
fn close_on_leave() -> bool {
    close_on_leave_cell().load(std::sync::atomic::Ordering::Relaxed)
}

fn close_on_leave_cell() -> &'static std::sync::atomic::AtomicBool {
    static ON: OnceLock<std::sync::atomic::AtomicBool> = OnceLock::new();
    ON.get_or_init(|| {
        std::sync::atomic::AtomicBool::new(close_on_leave_for(std::env::var("CORDIAL_CLOSE_ON_LEAVE").ok().as_deref()))
    })
}

/// Change the quit-on-leave choice in a running client.
pub fn set_close_on_leave(on: bool) {
    close_on_leave_cell().store(on, std::sync::atomic::Ordering::Relaxed);
}

/// The value in force, for the live-settings `get` reply.
pub fn current_close_on_leave() -> bool {
    close_on_leave()
}

/// The gate's decision, split out so it can be tested -- `close_on_leave`
/// caches into a `OnceLock`, so a test that set the variable would decide the
/// answer for every other test in the binary.
fn close_on_leave_for(v: Option<&str>) -> bool {
    matches!(v, Some("1") | Some("true") | Some("yes"))
}

/// The game's presence so far, folded from every `[BloxstrapRPC]` line. Reset
/// when the user leaves, so it does not outlive the experience.
static PRESENCE: Mutex<crate::bloxstrap_rpc::Presence> = Mutex::new(crate::bloxstrap_rpc::Presence::new());

/// What the client is doing, as the log has revealed it. Kept here so plugins do
/// not each fold the event stream their own way; core events are published from
/// the same updates (see `cordial_plugins::state`).
static STATE: Mutex<cordial_plugins::state::SessionState> = Mutex::new(cordial_plugins::state::SessionState {
    place_id: None,
    universe_id: None,
    job_id: None,
    server_address: None,
    user_id: None,
    joined_at: None,
});

/// A copy of the session state, for `state.get`.
pub fn session_state() -> cordial_plugins::state::SessionState {
    STATE.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// What Cordial shows for a game that says nothing of its own.
///
/// Resolved once per experience by [`resolve_game_in_background`].
static DEFAULTS: Mutex<Option<crate::roblox_api::GameDetails>> = Mutex::new(None);

/// Look up the experience and republish, off the poll thread: the HTTP worst case
/// is twenty seconds, and a stalled watcher stops noticing BloxstrapRPC lines.
fn resolve_game_in_background(universe_id: u64) {
    std::thread::spawn(move || {
        let details = crate::roblox_api::resolve_game(universe_id);
        if let Some(d) = &details {
            tracing::info!(target: "game", "{} by {}", d.name, d.creator);
            crate::play_session::named(universe_id, d);
        }
        // Another game by now: this answer is not about it.
        let state = STATE.lock().unwrap_or_else(|e| e.into_inner());
        if state.universe_id != Some(universe_id) {
            return;
        }
        *DEFAULTS.lock().unwrap_or_else(|e| e.into_inner()) = details;
        drop(state);
        // The join already published a presence without any of this; this is
        // the second one, with the name and the icon filled in.
        crate::plugin_host::publish_core(cordial_plugins::core_events::GAME_PRESENCE, presence_payload());
    });
}

/// The presence to publish: the game's own BloxstrapRPC over Cordial's defaults,
/// which only fill keys `to_payload` left out. Buttons are merged here, not in
/// `Presence::to_payload`, which never sees a job id.
///
/// The default set is Bloxstrap's field for field, so moving between the two does
/// not change what the presence means (shape from `DiscordRichPresence.cs`, MIT,
/// Bloxstrap Labs; not its code).
fn presence_payload() -> serde_json::Value {
    let mut payload = PRESENCE.lock().unwrap_or_else(|e| e.into_inner()).to_payload();
    let state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    let Some(map) = payload.as_object_mut() else {
        return payload;
    };
    let Some(place) = state.place_id else {
        return payload;
    };

    map.insert("place_id".into(), serde_json::json!(place));
    if let Some(job) = &state.job_id {
        map.insert("job_id".into(), serde_json::json!(job));
    }
    if let Some(joined) = state.joined_at {
        map.entry("start").or_insert_with(|| serde_json::json!(joined));
    }

    if let Some(universe) = state.universe_id {
        // The icon is only a default: a game that set its own large image has
        // already written the key, and `or_insert_with` leaves it alone.
        map.entry("large_image_key").or_insert_with(|| serde_json::json!(crate::roblox_api::universe_key(universe)));
    }
    // A Discord application asset, not a URL; see `ROBLOX_BADGE_KEY`.
    map.entry("small_image_key").or_insert_with(|| serde_json::json!(cordial_plugins::presence::ROBLOX_BADGE_KEY));
    fill_lines(map, DEFAULTS.lock().unwrap_or_else(|e| e.into_inner()).as_ref());
    payload
}

/// Fill the lines the game left alone, and list them under `cordial` beside the experience's plain
/// name and creator: a plugin with its own wording cannot otherwise tell Cordial's "by X" from the
/// same words printed by the game. A line the game cleared is present as "", so it is left alone.
fn fill_lines(map: &mut serde_json::Map<String, serde_json::Value>, details: Option<&crate::roblox_api::GameDetails>) {
    let mut filled = Vec::new();
    let mut fill = |key: &'static str, text: &str| {
        if !map.contains_key(key) {
            map.insert(key.into(), text.into());
            filled.push(key);
        }
    };
    let mut own = serde_json::Map::new();
    fill("small_text", "Roblox");
    if let Some(d) = details {
        fill("details", &d.name);
        fill("large_text", &d.name);
        own.insert("experience".into(), d.name.as_str().into());
        if !d.creator.is_empty() {
            fill("state", &format!("by {}", d.creator));
            own.insert("creator".into(), d.creator.as_str().into());
        }
    }
    own.insert("filled".into(), filled.into());
    map.insert("cordial".into(), own.into());
}

/// Poll the log and act on whatever it said. Called every pump tick.
pub fn poll() {
    // Pump ticks wake on every mouse event; checking logs more than 10x/s only
    // adds repeated open/fstat syscalls with no benefit to presence latency.
    const POLL_INTERVAL_MS: u64 = 100;
    static LAST_POLL_MS: AtomicU64 = AtomicU64::new(0);
    let now_ms = crate::android::looper::clock_ms().saturating_add(1);
    let last = LAST_POLL_MS.load(Ordering::Relaxed);
    if last != 0 && now_ms.saturating_sub(last) < POLL_INTERVAL_MS {
        return;
    }
    if LAST_POLL_MS.compare_exchange(last, now_ms, Ordering::AcqRel, Ordering::Relaxed).is_err() {
        return;
    }

    static WATCHER: Mutex<Option<Watcher>> = Mutex::new(None);
    let mut guard = WATCHER.lock().unwrap_or_else(|e| e.into_inner());
    let watcher = guard.get_or_insert_with(|| Watcher::new(logs_dir()));

    crate::play_session::tick();
    for event in watcher.poll() {
        match event {
            // Not a game event. Handed to the worker that owns the re-apply,
            // which does the work off this thread; see `flag_reapply`.
            Event::SettingsRefreshed => crate::flag_reapply::note_engine_refresh(),
            Event::FlagCacheCopied => crate::flag_reapply::note_flag_cache_copied(),
            Event::Joined { place_id, universe_id, user_id } => {
                tracing::info!(
                    target: "game",
                    "joined place {place_id} (universe {universe_id}) user_id={user_id}"
                );
                {
                    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
                    // A job id belongs to the place it was seen for. Keeping
                    // one across a teleport would name a server the player has
                    // left, and the join button would send people to it.
                    if state.place_id != Some(place_id) {
                        state.job_id = None;
                    }
                    state.place_id = Some(place_id);
                    state.universe_id = Some(universe_id);
                    state.user_id = Some(user_id);
                    // Here rather than at `Joining`: this line means the join
                    // finished.
                    state.joined_at = Some(now_secs());
                }
                // Told to the launcher from the same update that wrote the state,
                // so the snapshot it can ask for and the event it hears are one
                // thing seen twice (ADR-055).
                crate::control::game_joined(&session_state());
                crate::play_session::joined(universe_id, place_id);
                crate::plugin_host::publish_core(cordial_plugins::core_events::GAME_PRESENCE, presence_payload());
                resolve_game_in_background(universe_id);
            }
            Event::Joining { job_id, place_id } => {
                tracing::info!(target: "game", "joining server {job_id} of place {place_id}");
                let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
                // A different place means a different visit, so nothing from
                // the last one carries over. Same place is a rejoin of the
                // server we were told about, and the rest is still true.
                if state.place_id != Some(place_id) {
                    state.left();
                }
                state.place_id = Some(place_id);
                state.job_id = Some(job_id);
            }
            Event::Server { address, port } => {
                tracing::info!(target: "game", "server {address}:{port}");
                crate::play_session::server(&address);
                STATE.lock().unwrap_or_else(|e| e.into_inner()).server_address = Some(address);
            }
            Event::Left => {
                tracing::info!(target: "game", "left");
                // Or the game's presence would stay on the Discord profile.
                *PRESENCE.lock().unwrap_or_else(|e| e.into_inner()) = crate::bloxstrap_rpc::Presence::new();
                // The experience's name and creator go with the experience too.
                *DEFAULTS.lock().unwrap_or_else(|e| e.into_inner()) = None;
                STATE.lock().unwrap_or_else(|e| e.into_inner()).left();
                crate::control::game_left();
                crate::play_session::end();
                crate::plugin_host::publish_core(cordial_plugins::core_events::GAME_PRESENCE, serde_json::json!({}));
                if close_on_leave() {
                    // `request_quit` rather than `process::exit`, which would
                    // drop the engine's cookie jar and storage mid-write.
                    tracing::info!(target: "game", "CORDIAL_CLOSE_ON_LEAVE is set; closing");
                    crate::android::looper::request_quit();
                }
            }
            Event::Rpc(line) => match crate::bloxstrap_rpc::parse_line(&line) {
                Ok(Some(command)) => {
                    // **Folded, then published.** A game sends partial updates,
                    // where "leave alone" differs from "clear", and
                    // `Presence::apply` knows that.
                    let mut merged = PRESENCE.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(launch) = merged.apply(command) {
                        // The join button's payload, carried no further: that is
                        // a different capability nobody has asked for.
                        tracing::debug!(target: "game", "BloxstrapRPC launch data ({} bytes)", launch.len());
                    } else {
                        // Newly asked-for pictures need HTTP, so publish the text
                        // now and again once they resolve.
                        let wanted: Vec<String> = [merged.large_image.value(), merged.small_image.value()]
                            .into_iter()
                            .flatten()
                            .map(|image| image.asset_id.clone())
                            .collect();
                        drop(merged);
                        crate::plugin_host::publish_core(
                            cordial_plugins::core_events::GAME_PRESENCE,
                            presence_payload(),
                        );
                        if !wanted.is_empty() {
                            std::thread::spawn(move || {
                                for asset in &wanted {
                                    crate::roblox_api::resolve_asset(asset);
                                }
                                crate::plugin_host::publish_core(
                                    cordial_plugins::core_events::GAME_PRESENCE,
                                    presence_payload(),
                                );
                            });
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => tracing::warn!(target: "game", "unusable BloxstrapRPC line: {e}"),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    /// Every line below is verbatim from the capture named in the module
    /// comment. Hand-written approximations of a log format are how a parser
    /// comes to work on the example and fail on the file.
    const JOIN: &str = "2026-08-31T03:14:18.878Z,159.878708,bf08c6c0,6 [FLog::GameJoinLoadTime] \
         Report game_join_loadtime: sid:6baeb082-4060-42cf-85f4-e8282c7a8bfd, \
         clienttime:1788146058.128000021, join_time:1.2011154180000005454, referral_page:, \
         placeid:17625359962, userid:1826805362, universeid:6035872082, ";
    const UDMUX: &str = "2026-08-31T03:14:18.884Z,159.884491,bf08c6c0,7 [FLog::Network] \
         UDMUX Address = 128.116.51.33, Port = 50363 | RCC Server Address = 10.60.2.168, Port = 50363";
    const LEAVE: &str = "2026-08-31T03:14:53.310Z,194.310760,bd3bd6c0,6 [FLog::SingleSurfaceApp] leaveUGCGameInternal";

    #[test]
    fn a_join_yields_every_id_on_the_line() {
        assert_eq!(
            parse_line(JOIN),
            Some(Event::Joined { place_id: 17625359962, universe_id: 6035872082, user_id: 1826805362 })
        );
    }

    /// The server instance: without the job id a "Join server" button could only
    /// start a new server.
    #[test]
    fn joining_yields_the_job_id() {
        let line = "2026-08-31T03:14:17.000Z,1,a,6 [FLog::Output] ! Joining game \
                    '3182c122-8e1c-4f50-b0ac-6fb67ba0082f' place 17625359962 at 10.60.2.168";
        assert_eq!(
            parse_line(line),
            Some(Event::Joining { job_id: "3182c122-8e1c-4f50-b0ac-6fb67ba0082f".into(), place_id: 17625359962 })
        );
    }

    /// A plugin's template replaces only what `filled` names, so a line the game set or cleared
    /// must not be in it.
    #[test]
    fn only_the_lines_the_game_left_alone_are_listed_as_cordials() {
        let details = crate::roblox_api::GameDetails { name: "Obby".into(), creator: "Ann".into(), root_place: None };
        let mut map = serde_json::json!({"details": "In the lobby", "state": ""}).as_object().unwrap().clone();
        fill_lines(&mut map, Some(&details));
        assert_eq!(
            serde_json::Value::Object(map),
            serde_json::json!({
                "details": "In the lobby", "state": "", "large_text": "Obby", "small_text": "Roblox",
                "cordial": {"experience": "Obby", "creator": "Ann", "filled": ["small_text", "large_text"]},
            })
        );

        let mut unresolved = serde_json::Map::new();
        fill_lines(&mut unresolved, None);
        assert_eq!(
            serde_json::Value::Object(unresolved),
            serde_json::json!({"small_text": "Roblox", "cordial": {"filled": ["small_text"]}})
        );
    }

    /// The job id ends up in a `roblox://` link handed to another program.
    #[test]
    fn a_job_id_that_is_not_a_uuid_is_refused() {
        for bad in ["short", "../../etc/passwd", "3182c122 8e1c 4f50 b0ac 6fb67ba0082f!!"] {
            let line = format!("[FLog::Output] ! Joining game '{bad}' place 1 at 10.0.0.1");
            assert_eq!(parse_line(&line), None, "{bad}");
        }
    }

    /// The same line carries the private `RCC Server Address`, which must not be
    /// the one picked.
    #[test]
    fn the_server_is_the_udmux_address_and_not_the_rcc_one() {
        assert_eq!(parse_line(UDMUX), Some(Event::Server { address: "128.116.51.33".into(), port: 50363 }));
    }

    #[test]
    fn leaving_is_recognised() {
        assert_eq!(parse_line(LEAVE), Some(Event::Left));
    }

    /// **A disconnect is not a leave**: close-on-leave acts on `Event::Left`, and a
    /// teleport logs disconnect-shaped lines.
    #[test]
    fn a_disconnect_is_not_a_leave() {
        for line in [
            "2026-08-31T03:11:44.510Z,5.510133,409d16c0,6 [DFLog::SignalRCoreError] ID: 1 \
             Disconnected - Websocket error: 401 Unauthorized",
            "2026-08-31T03:14:53.338Z,194.338837,bf08c6c0,6,Info [DFLog::NetworkClient] \
             Client:Disconnect",
            "2026-08-31T03:16:55.333Z,316.333099,5b43f6c0,7 [FLog::Network] Connection lost: \
             connectMode: Peer Disconnected, timeMS:316332, connectionTime 200359",
            "2026-08-31T03:16:55.333Z,316.333221,5b43f6c0,7 [FLog::Network] Disconnection \
             Notification. Reason: 267",
            "2026-08-31T03:14:54.395Z,195.395447,bf08c6c0,7 \
             [DFLog::MegaReplicatorLogDisconnectCleanUpLog] Destroying MegaReplicator.",
        ] {
            assert_eq!(parse_line(line), None, "{line}");
        }
    }

    /// Ordinary log traffic must not look like anything.
    #[test]
    fn an_uninteresting_line_is_uninteresting() {
        for line in ["", "   ", "not a log line at all", "[FLog::Output] hello"] {
            assert_eq!(parse_line(line), None, "{line:?}");
        }
    }

    /// A `[BloxstrapRPC]` line is handed on whole, not decoded here.
    #[test]
    fn an_rpc_line_is_passed_through_for_the_protocol_module() {
        let line = "2026-08-31T03:14:18.878Z,1,a,6 [FLog::Output] [BloxstrapRPC] {\"command\":\"x\"}";
        assert_eq!(parse_line(line), Some(Event::Rpc(line.to_owned())));
    }

    /// A join line missing one of its two ids is not half a join.
    #[test]
    fn a_join_line_without_both_ids_is_not_a_join() {
        let no_universe = "[FLog::GameJoinLoadTime] Report game_join_loadtime: placeid:1, userid:2,";
        assert_eq!(parse_line(no_universe), None);
    }

    /// A poll can land mid-line, and the join must not be lost.
    #[test]
    fn a_line_that_arrives_in_two_pieces_is_still_parsed() {
        let dir = std::env::temp_dir().join(format!("cordial-gamelog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("session.log");

        let (head, tail) = JOIN.split_at(60);
        std::fs::write(&log, head).unwrap();

        let mut w = Watcher::new(&dir);
        assert_eq!(w.poll(), Vec::new(), "half a line is not an event yet");

        std::fs::write(&log, format!("{head}{tail}\n")).unwrap();
        // The rescan is rate-limited and this is the same file, so poll again
        // directly rather than waiting a second for a scan that changes nothing.
        assert_eq!(
            w.poll(),
            vec![Event::Joined { place_id: 17625359962, universe_id: 6035872082, user_id: 1826805362 }],
            "the two halves must join up"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A game can print any bytes. The line that is not UTF-8 must be passed
    /// over, and the offset must still count the file's bytes rather than the
    /// longer lossy text's, or the next line is read from its middle.
    #[test]
    fn a_line_that_is_not_utf_8_does_not_stall_the_reading() {
        let dir = std::env::temp_dir().join(format!("cordial-gamelog-bytes-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("session.log");
        let append = |bytes: &[u8]| {
            std::fs::OpenOptions::new().create(true).append(true).open(&log).unwrap().write_all(bytes).unwrap();
        };

        append(format!("{JOIN}\n").as_bytes());
        append(b"caf\xe9 \xff\xff\xff\n");
        append(format!("{LEAVE}\n").as_bytes());
        let mut w = Watcher::new(&dir);
        assert_eq!(
            w.poll(),
            vec![Event::Joined { place_id: 17625359962, universe_id: 6035872082, user_id: 1826805362 }, Event::Left]
        );
        append(format!("{LEAVE}\n").as_bytes());
        assert_eq!(w.poll(), vec![Event::Left], "the offset is off");

        // Truncated while half a line is held: the half is dropped with it.
        append(b"half a li");
        assert_eq!(w.poll(), Vec::new());
        std::fs::write(&log, format!("{LEAVE}\n")).unwrap();
        assert_eq!(w.poll(), Vec::new(), "noticing the truncation");
        assert_eq!(w.poll(), vec![Event::Left]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A poll can land inside a character, which is only damaged if it is
    /// decoded before the rest of it arrives.
    #[test]
    fn a_character_cut_in_two_by_a_poll_survives() {
        let dir = std::env::temp_dir().join(format!("cordial-gamelog-cut-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("session.log");

        let line = "[FLog::Output] [BloxstrapRPC] caf\u{e9}";
        let (head, tail) = line.as_bytes().split_at(line.len() - 1);
        std::fs::write(&log, head).unwrap();
        let mut w = Watcher::new(&dir);
        assert_eq!(w.poll(), Vec::new());
        std::fs::write(&log, [head, tail, b"\n"].concat()).unwrap();
        assert_eq!(w.poll(), vec![Event::Rpc(line.to_owned())]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Run the parser over a whole real log. `#[ignore]` because a log carries a
    /// user id and must not be committed; this is what notices a Roblox update
    /// changing the lines the frozen tests above use.
    ///
    /// ```text
    /// CORDIAL_GAME_LOG=~/.var/app/org.vinegarhq.Sober/data/sober/appData/logs/<file> \
    ///     cargo test -p cordial-runtime --lib whole_log -- --ignored --nocapture
    /// ```
    #[test]
    #[ignore = "needs a real engine log; set CORDIAL_GAME_LOG"]
    fn whole_log_from_a_real_session() {
        let Ok(path) = std::env::var("CORDIAL_GAME_LOG") else {
            panic!("set CORDIAL_GAME_LOG to a real *_Player_*.log");
        };
        let text = std::fs::read_to_string(&path).expect("read the log");
        let (mut joins, mut leaves, mut servers, mut rpc) = (0, 0, 0, 0);
        for line in text.lines() {
            match parse_line(line) {
                Some(Event::Joined { place_id, universe_id, user_id }) => {
                    joins += 1;
                    println!("join   place {place_id} universe {universe_id} user {user_id}");
                }
                Some(Event::Joining { job_id, place_id }) => {
                    println!("server {job_id} place {place_id}");
                }
                Some(Event::Server { address, port }) => {
                    servers += 1;
                    println!("server {address}:{port}");
                }
                Some(Event::Left) => {
                    leaves += 1;
                    println!("leave");
                }
                Some(Event::Rpc(_)) => rpc += 1,
                Some(Event::SettingsRefreshed) => println!("settings refresh finished"),
                Some(Event::FlagCacheCopied) => println!("flag cache copied"),
                None => {}
            }
        }
        println!("{} lines: {joins} joins, {leaves} leaves, {servers} servers, {rpc} rpc", text.lines().count());
        assert!(joins > 0, "no join found in {path}");
        assert!(leaves > 0, "no leave found in {path}");
    }

    /// **Close-on-leave is off unless asked for, and only the explicit words
    /// turn it on.** Closing somebody's client is the least reversible thing
    /// this crate does unprompted; a typo in the variable must read as "no".
    #[test]
    fn closing_on_leave_is_opt_in() {
        assert!(!close_on_leave_for(None), "absent means no");
        assert!(!close_on_leave_for(Some("0")));
        assert!(!close_on_leave_for(Some("")));
        assert!(!close_on_leave_for(Some("off")));
        assert!(!close_on_leave_for(Some("no")));
        for on in ["1", "true", "yes"] {
            assert!(close_on_leave_for(Some(on)), "{on} should turn it on");
        }
    }

    /// The whole chain across three modules, since a break anywhere looks the same
    /// from Discord. Partial updates on purpose: the second line must still carry
    /// the first's details.
    #[test]
    fn a_games_bloxstrap_rpc_becomes_a_presence_payload() {
        let printed = [
            r#"2026-09-01T00:10:00.000Z,1,a,6 [FLog::Output] [BloxstrapRPC] {"command":"SetRichPresence","data":{"details":"Fighting the Boss","state":"Round 3 of 5"}}"#,
            r#"2026-09-01T00:10:05.000Z,1,a,6 [FLog::Output] [BloxstrapRPC] {"command":"SetRichPresence","data":{"timeStart":1788200000}}"#,
        ];
        let mut merged = crate::bloxstrap_rpc::Presence::new();
        for line in printed {
            let Some(Event::Rpc(raw)) = parse_line(line) else {
                panic!("the watcher did not recognise {line}");
            };
            let command = crate::bloxstrap_rpc::parse_line(&raw).expect("parses").expect("is a command");
            assert!(merged.apply(command).is_none(), "neither line is launch data");
        }

        let payload = merged.to_payload();
        assert_eq!(payload["details"], "Fighting the Boss");
        assert_eq!(payload["state"], "Round 3 of 5", "the first line must survive the second");
        assert_eq!(payload["start"], 1788200000);
        assert!(payload.get("end").is_none(), "a field the game never set is absent, not null");
    }

    /// Leaving clears it, so one experience's presence does not outlive it.
    #[test]
    fn a_fresh_presence_carries_nothing() {
        let payload = crate::bloxstrap_rpc::Presence::new().to_payload();
        assert_eq!(payload, serde_json::json!({}));
    }

    /// The reloader's 120 s refresh: the finished line is an event, the failed
    /// fetch and its following `rollout` line are not.
    #[test]
    fn a_refresh_is_an_event_and_a_failed_fetch_is_not() {
        let finished = "2026-08-24T02:40:30.525Z,120.525764,c616d6c0,6,Info \
             [FLog::DynamicFastVariableReloader] DynamicFastVariableReloader finished flag fetch. \
             Tombstone status: invalid";
        let failed = "2026-08-02T04:25:33.438Z,120.438156,348886c0,6,Warning \
             [FLog::DynamicFastVariableReloader] Could not fetch settings";
        let rollout = "2026-08-02T04:25:33.438Z,120.438156,348886c0,6,Info \
             [FLog::DynamicFastVariableReloader] Setting rollout time to local time";
        assert_eq!(parse_line(finished), Some(Event::SettingsRefreshed));
        let skipped = "2026-09-30T22:33:02.260Z,120,260689,61bfb6c0,6,Info \
             [FLog::DynamicFastVariableReloader] Skipping flag cache write: server channel differs \
             from current session channel, preserving prefetched cache";
        assert_eq!(parse_line(skipped), Some(Event::SettingsRefreshed), "another wording of the same refresh");
        assert_eq!(parse_line(failed), None);
        assert_eq!(parse_line(rollout), None);
    }

    /// The engine copies the launch settings between these two lines, so only the
    /// second one says the copy is over.
    #[test]
    fn the_flag_cache_is_copied_once_the_file_is_being_written() {
        let before = "2026-12-29T20:26:57.702Z,2.702354,b87f96c0,6,Info [DFLog::FlagCache] \
             [FlagCache] Writing pending flag cache to disk";
        let after = "2026-12-29T20:27:10.116Z,1.116400,c15ff6c0,6,Info [DFLog::FlagCache] \
             [FlagCache] writeFlagCache: Writing flag cache file to : /data/cache/flag_cache.dat";
        assert_eq!(parse_line(before), None);
        assert_eq!(parse_line(after), Some(Event::FlagCacheCopied));
    }

    /// The same, through the tail: a watcher following a growing log reports
    /// the refresh once, when its line is complete.
    #[test]
    fn the_watcher_reports_a_refresh_when_the_line_lands() {
        let dir = std::env::temp_dir().join(format!("cordial-game-log-refresh-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("player.log");
        let line = "2026-08-24T02:40:30.525Z,120.525764,c616d6c0,6,Info \
             [FLog::DynamicFastVariableReloader] DynamicFastVariableReloader finished flag fetch. \
             Tombstone status: invalid";
        std::fs::write(&log, "2026-08-24T02:40:30.489Z,120.4,c6,6 [FLog::Output] Settings Date header\n").unwrap();
        let mut w = Watcher::new(&dir);
        assert_eq!(w.poll(), Vec::new());
        // Half a line first: the writer is mid-line, and the event must wait.
        let (head, tail) = line.split_at(40);
        std::fs::OpenOptions::new().append(true).open(&log).unwrap().write_all(head.as_bytes()).unwrap();
        assert_eq!(w.poll(), Vec::new());
        let mut f = std::fs::OpenOptions::new().append(true).open(&log).unwrap();
        f.write_all(tail.as_bytes()).unwrap();
        f.write_all(b"\n").unwrap();
        assert_eq!(w.poll(), vec![Event::SettingsRefreshed]);
        assert_eq!(w.poll(), Vec::new(), "reported once");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// An absent directory is silence: it is the ordinary case at launch.
    #[test]
    fn nothing_to_watch_is_not_a_failure() {
        let mut w = Watcher::new("/nonexistent/cordial/logs");
        assert_eq!(w.poll(), Vec::new());
        assert_eq!(w.poll(), Vec::new());
    }
}
