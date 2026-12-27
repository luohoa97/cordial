//! Discord Rich Presence, ADR-007's worked example: Cordial holds the connection to Discord's IPC
//! socket and the plugin only sends a [`PresencePayload`].
//!
//! The framing is Discord's public IPC: `opcode: u32 LE`, `length: u32 LE`, then that many bytes
//! of JSON. Opcode 0 is the handshake (`{"v":1,"client_id":"..."}`) and opcode 1 carries later
//! commands including `SET_ACTIVITY`.

use serde::Deserialize;
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

/// What a plugin may ask Cordial to publish. A closed struct with `deny_unknown_fields`, not a
/// forwarded JSON value, so Cordial decides what crosses to Discord.
#[derive(Debug, Clone, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PresencePayload {
    /// The Discord application the presence is published under. Validated as a snowflake, so no
    /// arbitrary string reaches Discord through it.
    pub client_id: String,
    #[serde(default)]
    pub details: Option<String>,
    #[serde(default)]
    pub state: Option<String>,
    /// Unix seconds. `start` without `end` renders as an elapsed counter;
    /// both together render as a countdown. Discord's own semantics, not
    /// Cordial's.
    #[serde(default)]
    pub start: Option<i64>,
    #[serde(default)]
    pub end: Option<i64>,
    /// The big picture, as **a token Cordial minted**, never a URL: a free string would let a
    /// plugin publish an arbitrary link under Cordial's name and icon. An unresolved key shows no
    /// picture.
    ///
    /// An empty string means the game cleared it; absent means Cordial's own. See
    /// `bloxstrap_rpc::Presence::to_payload`.
    #[serde(default)]
    pub large_image_key: Option<String>,
    #[serde(default)]
    pub large_text: Option<String>,
    /// The small badge in the corner. See [`PresencePayload::large_image_key`].
    #[serde(default)]
    pub small_image_key: Option<String>,
    #[serde(default)]
    pub small_text: Option<String>,
    /// The experience being played, for Cordial's buttons. Unlike `details` and `state` these
    /// become URLs, so they are validated here and a plugin cannot set the link ([`buttons_for`]).
    #[serde(default)]
    pub place_id: Option<u64>,
    /// The server instance, when one is known. `roblox://...&gameInstanceId=`
    /// needs it to join *this* server rather than start a new one.
    #[serde(default)]
    pub job_id: Option<String>,
    /// Whether to add Cordial's own button. A switch and not a button, so a plugin still cannot
    /// set a link.
    #[serde(default = "shown")]
    pub cordial_button: bool,
    /// Text for each button in place of Cordial's: joining the server, the game page, and
    /// Cordial's own. Only the text, the link under it stays Cordial's.
    #[serde(default)]
    pub join_label: Option<String>,
    #[serde(default)]
    pub page_label: Option<String>,
    #[serde(default)]
    pub cordial_label: Option<String>,
    /// What `cordial/game.presence` says about its own lines. Accepted so that a plugin handing
    /// the event straight back is not refused; nothing reads it and it never reaches Discord.
    #[serde(default)]
    pub cordial: Option<serde::de::IgnoredAny>,
}

fn shown() -> bool {
    true
}

/// Discord's own limit on `details` and `state`; rejecting past it here
/// means the plugin author finds out from `presence.set`'s response instead
/// of from Discord silently truncating or refusing the whole activity.
const TEXT_FIELD_LIMIT: usize = 128;

/// Discord's limit on a button's label. Counted in UTF-16 units, the strictest reading of its
/// "32 characters", because it refuses the whole activity over a longer one (INFERRED).
const LABEL_LIMIT: usize = 32;

impl PresencePayload {
    pub fn parse(value: &Value) -> Result<Self, String> {
        let payload: PresencePayload =
            serde_json::from_value(value.clone()).map_err(|e| format!("bad presence payload: {e}"))?;
        if payload.client_id.is_empty() || !payload.client_id.bytes().all(|b| b.is_ascii_digit()) {
            return Err("client_id must be a Discord application snowflake (digits only)".into());
        }
        for (name, text) in [("details", &payload.details), ("state", &payload.state)] {
            if let Some(t) = text {
                if t.chars().count() > TEXT_FIELD_LIMIT {
                    return Err(format!("{name} must be at most {TEXT_FIELD_LIMIT} characters, Discord's own limit"));
                }
            }
        }
        for (name, label) in [
            ("join_label", &payload.join_label),
            ("page_label", &payload.page_label),
            ("cordial_label", &payload.cordial_label),
        ] {
            if label.as_ref().is_some_and(|l| l.trim().is_empty() || l.encode_utf16().count() > LABEL_LIMIT) {
                return Err(format!("{name} must be 1 to {LABEL_LIMIT} characters, Discord's own limit"));
            }
        }
        // A job id becomes part of a `roblox://` URL handed to another
        // program, so it is checked here rather than trusted. Same rule
        // `game_log` applies where it is read: a UUID and nothing else.
        if let Some(job) = &payload.job_id {
            let shaped = job.len() == 36 && job.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
            if !shaped {
                return Err("job_id must be a server instance UUID".into());
            }
        }
        // A key is only looked up, so this is a sanity bound; unknown keys resolve to nothing.
        // Empty means cleared.
        for (name, key) in
            [("large_image_key", &payload.large_image_key), ("small_image_key", &payload.small_image_key)]
        {
            if let Some(key) = key {
                let shaped = key.len() <= 40 && key.bytes().all(|b| b.is_ascii_alphanumeric());
                if !key.is_empty() && !shaped {
                    return Err(format!("{name} is not a key Cordial issued"));
                }
            }
        }
        Ok(payload)
    }

    fn to_activity(&self) -> Value {
        let mut activity = serde_json::Map::new();
        // An activity replaces the one before it, so a line left out shows nothing.
        if let Some(d) = long_enough(&self.details) {
            activity.insert("details".into(), json!(d));
        }
        if let Some(s) = long_enough(&self.state) {
            activity.insert("state".into(), json!(s));
        }
        if self.start.is_some() || self.end.is_some() {
            let mut ts = serde_json::Map::new();
            if let Some(s) = self.start {
                ts.insert("start".into(), json!(s));
            }
            if let Some(e) = self.end {
                ts.insert("end".into(), json!(e));
            }
            activity.insert("timestamps".into(), Value::Object(ts));
        }
        if self.large_image_key.is_some()
            || self.large_text.is_some()
            || self.small_image_key.is_some()
            || self.small_text.is_some()
        {
            let mut assets = serde_json::Map::new();
            if let Some(url) = resolved_image(self.large_image_key.as_deref()) {
                assets.insert("large_image".into(), json!(url));
            }
            if let Some(v) = long_enough(&self.large_text) {
                assets.insert("large_text".into(), json!(v));
            }
            if let Some(url) = resolved_image(self.small_image_key.as_deref()) {
                assets.insert("small_image".into(), json!(url));
            }
            if let Some(v) = long_enough(&self.small_text) {
                assets.insert("small_text".into(), json!(v));
            }
            activity.insert("assets".into(), Value::Object(assets));
        }
        // Built here by the broker, for game-driven presences too, and not a field a payload may set
        // (`deny_unknown_fields` refuses `buttons`): that would publish an arbitrary link under
        // Cordial's name and icon, which nothing has been granted.
        let mut buttons = buttons_for(self.place_id, self.job_id.as_deref(), self.cordial_button);
        let game = if self.job_id.is_some() { &self.join_label } else { &self.page_label };
        if let (Some(_), Some(label)) = (self.place_id, game) {
            buttons[0]["label"] = json!(label);
        }
        if let (true, Some(label)) = (self.cordial_button, &self.cordial_label) {
            buttons.last_mut().expect("Cordial's own")["label"] = json!(label);
        }
        // Left out when empty: Discord documents one or two buttons, and refuses a whole activity
        // over one field it dislikes (INFERRED for an empty list, not watched).
        if !buttons.is_empty() {
            activity.insert("buttons".into(), json!(buttons));
        }
        Value::Object(activity)
    }
}

/// `text`, if Discord will take it. It wants 2 characters or more and refuses the whole activity
/// for less (INFERRED: its documented limit and other clients' reports, not watched here). `""` is
/// a line the game cleared.
fn long_enough(text: &Option<String>) -> Option<&str> {
    text.as_deref().filter(|t| t.chars().count() >= 2)
}

/// Pictures Cordial has resolved, by asset id. **A plugin names an id and never supplies a URL**:
/// only Cordial writes this, from Roblox's thumbnail service, so no plugin string becomes a link
/// under Cordial's name. A host allow-list would still let a URL cross. A map, because a presence
/// has two picture slots.
static RESOLVED_IMAGES: std::sync::Mutex<Option<std::collections::HashMap<String, String>>> =
    std::sync::Mutex::new(None);

/// Record what one of Cordial's image keys resolved to. Cordial's runtime
/// calls this; nothing reachable from a plugin does.
pub fn remember_image(key: &str, url: &str) {
    let mut guard = RESOLVED_IMAGES.lock().unwrap_or_else(|e| e.into_inner());
    guard.get_or_insert_with(Default::default).insert(key.to_string(), url.to_string());
}

/// The Roblox badge: the name of an asset in Cordial's Discord application, the
/// one Bloxstrap uses. Discord draws it only if the application has an image of
/// that name.
pub const ROBLOX_BADGE_KEY: &str = "roblox";

/// The picture for one of Cordial's keys: the badge's name as it is, anything
/// else only if it resolved. An unresolved or empty key is `None`.
fn resolved_image(key: Option<&str>) -> Option<String> {
    let id = key?;
    if id.is_empty() {
        return None;
    }
    if id == ROBLOX_BADGE_KEY {
        return Some(id.to_string());
    }
    let guard = RESOLVED_IMAGES.lock().unwrap_or_else(|e| e.into_inner());
    guard.as_ref()?.get(id).cloned()
}

/// Cordial's own button. Discord requires an `https` URL and a label of at most
/// 32 characters, and silently rejects the whole activity otherwise.
fn cordial_button() -> Value {
    json!({ "label": "Cordial on GitHub", "url": "https://github.com/luohoa97/cordial" })
}

/// The buttons under an activity: at most one about the game, then Cordial's unless the user
/// switched it off, since Discord allows two.
///
/// The join link if there is one, else the game page. **No join button without a job id**: a
/// `placeId` alone launches a new server. Cordial does not know whether the server is public, so
/// Roblox refuses a clicker who cannot join. The URL shape is adapted from Bloxstrap (MIT,
/// Bloxstrap Labs): `roblox://experiences/start?placeId=…&gameInstanceId=…`.
fn buttons_for(place_id: Option<u64>, job_id: Option<&str>, cordial: bool) -> Vec<Value> {
    let mut buttons = Vec::with_capacity(2);
    if let Some(place) = place_id {
        match job_id {
            Some(job) => buttons.push(json!({
                "label": "Join server",
                "url": format!(
                    "roblox://experiences/start?placeId={place}&gameInstanceId={job}"
                ),
            })),
            None => buttons.push(json!({
                "label": "See game page",
                "url": format!("https://www.roblox.com/games/{place}"),
            })),
        }
    }
    if cordial {
        buttons.push(cordial_button());
    }
    buttons
}

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;

/// Every path Discord's IPC socket might be at, in search order: `discord-ipc-0` to `-9` (the
/// suffix rises when one is taken), and under a Flatpak Discord's app-id directory, since Flatpak
/// rewrites `XDG_RUNTIME_DIR` per app.
fn candidate_sockets() -> Vec<PathBuf> {
    let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR") else {
        return Vec::new();
    };
    let runtime_dir = PathBuf::from(runtime_dir);
    let mut candidates = Vec::with_capacity(20);
    for slot in 0..10 {
        candidates.push(runtime_dir.join(format!("discord-ipc-{slot}")));
    }
    for slot in 0..10 {
        candidates.push(runtime_dir.join("app/com.discordapp.Discord").join(format!("discord-ipc-{slot}")));
    }
    candidates
}

fn write_frame(stream: &mut UnixStream, opcode: u32, body: &Value) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(body).expect("presence frames always serialise");
    stream.write_all(&opcode.to_le_bytes())?;
    stream.write_all(&(bytes.len() as u32).to_le_bytes())?;
    stream.write_all(&bytes)
}

/// Read one frame back. The caller's two second timeout turns a dead peer into an error rather
/// than blocking Cordial.
fn read_frame(stream: &mut UnixStream) -> std::io::Result<(u32, Vec<u8>)> {
    let mut header = [0u8; 8];
    stream.read_exact(&mut header)?;
    let opcode = u32::from_le_bytes(header[0..4].try_into().unwrap());
    let len = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
    let mut body = vec![0u8; len];
    stream.read_exact(&mut body)?;
    Ok((opcode, body))
}

fn handshake(stream: &mut UnixStream, client_id: &str) -> std::io::Result<()> {
    write_frame(stream, OP_HANDSHAKE, &json!({"v": 1, "client_id": client_id}))?;
    // Any well-formed frame back (normally DISPATCH/READY) shows the peer speaks Discord's IPC.
    read_frame(stream)?;
    Ok(())
}

static NONCE: AtomicU64 = AtomicU64::new(1);

fn next_nonce() -> String {
    format!("cordial-{}", NONCE.fetch_add(1, Ordering::Relaxed))
}

/// Cordial's side of the Discord IPC connection. One instance per running
/// Cordial process; never exposed to a plugin.
pub struct DiscordPresence {
    connected: Option<(String, UnixStream)>,
    /// "Discord is not running" is the normal case, so it is logged once per stretch of
    /// unavailability. The call still fails every time.
    unavailable_logged: bool,
}

impl DiscordPresence {
    pub fn new() -> Self {
        DiscordPresence { connected: None, unavailable_logged: false }
    }

    fn log_unavailable_once(&mut self, why: &str) {
        if !self.unavailable_logged {
            tracing::info!(target: "presence", "{why}; presence.set will keep failing (silently, after this) until it is");
            self.unavailable_logged = true;
        }
    }

    /// Connect and handshake for `client_id` unless already connected under it. One attempt per
    /// call: an internal retry would be a tight loop against a resource that is routinely absent.
    fn ensure_connected(&mut self, client_id: &str) -> Result<(), String> {
        if let Some((connected_id, _)) = &self.connected {
            if connected_id == client_id {
                return Ok(());
            }
            // A different client_id: drop the old connection rather than
            // hold two, since Cordial only ever brokers one presence at a
            // time in practice and a stale handle left open would leak.
            self.connected = None;
        }
        let candidates = candidate_sockets();
        if candidates.is_empty() {
            self.log_unavailable_once(
                "XDG_RUNTIME_DIR is not set, so there is nowhere to look for Discord's IPC socket",
            );
            return Err("Discord is not running".into());
        }
        for path in &candidates {
            let Ok(mut stream) = UnixStream::connect(path) else {
                continue;
            };
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            if handshake(&mut stream, client_id).is_ok() {
                self.connected = Some((client_id.to_string(), stream));
                self.unavailable_logged = false;
                return Ok(());
            }
        }
        self.log_unavailable_once("no Discord IPC socket answered a handshake; is Discord running?");
        Err("Discord is not running".into())
    }

    fn send_activity(&mut self, activity: Value) -> Result<(), String> {
        let (_, stream) = self.connected.as_mut().expect("ensure_connected must be called first");
        let frame = json!({
            "cmd": "SET_ACTIVITY",
            "args": {"pid": std::process::id(), "activity": activity},
            "nonce": next_nonce(),
        });
        let result = write_frame(stream, OP_FRAME, &frame).and_then(|()| read_frame(stream));
        let (_, body) = match result {
            Ok(frame) => frame,
            Err(e) => {
                // The connection is no good any more; drop it so the next
                // call starts a fresh handshake instead of writing into a
                // socket we already know is broken.
                self.connected = None;
                self.log_unavailable_once("Discord's IPC socket stopped answering");
                return Err(format!("presence update failed: {e}"));
            }
        };

        // Discord rejects a `SET_ACTIVITY` with a well-formed frame carrying `evt: "ERROR"`, so
        // the reply has to be judged, or a refused activity reads as `ok`.
        let reply: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        // `CORDIAL_LOG=presence=trace`. Trace, because the reply echoes the activity, which names
        // the place and server.
        tracing::trace!(target: "presence", "discord replied: {reply}");
        if reply["evt"] == json!("ERROR") {
            // Not a dead socket, so the connection is kept: Discord is
            // answering, it just did not like this payload. Dropping it here
            // would turn one bad activity into a reconnect on every retry.
            let code = &reply["data"]["code"];
            let message = reply["data"]["message"].as_str().unwrap_or("no message");
            return Err(format!("Discord refused the activity ({code}): {message}"));
        }
        Ok(())
    }

    /// Publish a presence payload. Fails cleanly, without panicking or
    /// blocking, when Discord is not running — see the module comment.
    pub fn set(&mut self, payload: &PresencePayload) -> Result<(), String> {
        self.ensure_connected(&payload.client_id)?;
        self.send_activity(payload.to_activity())
    }

    /// Clear whatever presence is currently set. A no-op, not an error, if
    /// nothing has been set in this process yet — there is nothing to clear
    /// and no connection worth opening just to say so.
    pub fn clear(&mut self) -> Result<(), String> {
        let Some((client_id, _)) = &self.connected else {
            return Ok(());
        };
        let client_id = client_id.clone();
        self.ensure_connected(&client_id)?;
        self.send_activity(Value::Null)
    }
}

impl Default for DiscordPresence {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {

    /// Cordial's button is on every activity, including a game's, until it is switched off.
    #[test]
    fn cordials_button_is_last_and_present_by_default() {
        for (place, job) in [(None, None), (Some(1u64), None), (Some(1u64), Some("a"))] {
            let b = super::buttons_for(place, job, true);
            assert_eq!(b.last().unwrap()["label"], "Cordial on GitHub", "{place:?}/{job:?}");
            assert!(b.len() <= 2, "Discord allows two buttons, got {}", b.len());
        }
    }

    /// Off removes that one and not the game's. With neither, the key is absent, not empty.
    #[test]
    fn cordials_button_can_be_switched_off() {
        let buttons = |payload: Value| PresencePayload::parse(&payload).unwrap().to_activity().get("buttons").cloned();
        let page = json!({"label": "See game page", "url": "https://www.roblox.com/games/7"});
        assert_eq!(
            buttons(json!({"client_id": snowflake(), "place_id": 7, "cordial_button": false})),
            Some(json!([page]))
        );
        assert_eq!(buttons(json!({"client_id": snowflake(), "cordial_button": false})), None);
        assert_eq!(buttons(json!({"client_id": snowflake()})), Some(json!([super::cordial_button()])));
    }

    /// The user's text goes on the button it was written for, and never moves the link.
    #[test]
    fn a_label_changes_the_text_and_not_the_link() {
        let buttons = |extra: Value| {
            let mut payload = json!({"client_id": snowflake(), "join_label": "Come along", "page_label": "The game",
                "cordial_label": "My launcher"});
            payload.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
            let activity = PresencePayload::parse(&payload).unwrap().to_activity();
            let buttons = activity.get("buttons").and_then(Value::as_array).cloned().unwrap_or_default();
            buttons.iter().map(|b| (b["label"].clone(), b["url"].clone())).collect::<Vec<_>>()
        };
        let job = "3182c122-8e1c-4f50-b0ac-6fb67ba0082f";
        let join = format!("roblox://experiences/start?placeId=7&gameInstanceId={job}");
        let own = (json!("My launcher"), json!("https://github.com/luohoa97/cordial"));
        assert_eq!(buttons(json!({"place_id": 7, "job_id": job})), [(json!("Come along"), json!(join)), own.clone()]);
        let page = (json!("The game"), json!("https://www.roblox.com/games/7"));
        assert_eq!(buttons(json!({"place_id": 7})), [page.clone(), own.clone()]);
        assert_eq!(buttons(json!({"place_id": 7, "cordial_button": false})), [page]);
        // A job id without a place makes no button, so its label must not land on Cordial's.
        assert_eq!(buttons(json!({"job_id": job})), [own]);
        assert_eq!(buttons(json!({"cordial_button": false})), []);
    }

    #[test]
    fn a_label_discord_would_refuse_is_refused_here() {
        let parse = |label: &str| PresencePayload::parse(&json!({"client_id": snowflake(), "join_label": label}));
        assert!(parse(&"x".repeat(32)).is_ok() && parse(&"\u{1F3AE}".repeat(16)).is_ok());
        for bad in ["", "  ", &"x".repeat(33), &"\u{1F3AE}".repeat(17)] {
            assert!(parse(bad).unwrap_err().contains("join_label"), "{bad:?}");
        }
    }

    /// A `placeId` on its own starts a new server, so the game page is offered instead.
    #[test]
    fn without_a_job_id_there_is_no_join_button() {
        let b = super::buttons_for(Some(17625359962), None, true);
        assert_eq!(b[0]["label"], "See game page");
        assert_eq!(b[0]["url"], "https://www.roblox.com/games/17625359962");
    }

    /// With one, the deeplink names the instance. The shape is Bloxstrap's (MIT), adapted from
    /// `ActivityData.GetInviteDeeplink`.
    #[test]
    fn a_job_id_produces_a_join_deeplink_naming_the_instance() {
        let b = super::buttons_for(Some(17625359962), Some("3182c122-8e1c-4f50-b0ac-6fb67ba0082f"), true);
        assert_eq!(b[0]["label"], "Join server");
        assert_eq!(
            b[0]["url"],
            "roblox://experiences/start?placeId=17625359962&gameInstanceId=3182c122-8e1c-4f50-b0ac-6fb67ba0082f"
        );
    }

    /// The Roblox badge is an asset of Cordial's Discord application, sent by
    /// name. No other unresolved key is.
    #[test]
    fn the_roblox_badge_goes_to_discord_by_name_and_no_other_name_does() {
        let small_image = |key: &str| {
            let payload = json!({"client_id": snowflake(), "small_image_key": key});
            PresencePayload::parse(&payload).unwrap().to_activity()["assets"].get("small_image").cloned()
        };
        assert_eq!(small_image("roblox"), Some(json!("roblox")));
        assert_eq!(small_image("cordial"), None);
    }

    /// Outside a game there is only Cordial's own button.
    #[test]
    fn the_home_screen_gets_one_button() {
        assert_eq!(super::buttons_for(None, None, true).len(), 1);
    }

    /// A job id from a plugin ends up in a `roblox://` link handed to another program, so it is
    /// checked at the boundary.
    #[test]
    fn a_job_id_that_is_not_a_uuid_is_refused_at_the_payload() {
        let bad = serde_json::json!({
            "client_id": "1543200871767212062",
            "job_id": "../../etc/passwd",
        });
        let err = super::PresencePayload::parse(&bad).unwrap_err();
        assert!(err.contains("job_id"), "{err}");

        let good = serde_json::json!({
            "client_id": "1543200871767212062",
            "job_id": "3182c122-8e1c-4f50-b0ac-6fb67ba0082f",
        });
        assert!(super::PresencePayload::parse(&good).is_ok());
    }
    use super::*;
    use std::os::unix::net::UnixListener;

    fn snowflake() -> &'static str {
        "1234567890123456"
    }

    #[test]
    fn a_payload_needs_a_numeric_client_id() {
        let bad = json!({"client_id": "not-a-snowflake", "details": "In a game"});
        assert!(PresencePayload::parse(&bad).is_err());
    }

    #[test]
    fn a_payload_rejects_fields_discord_does_not_define() {
        // The struct is deny_unknown_fields on purpose: a plugin must not be
        // able to smuggle a field Cordial does not itself construct into
        // what eventually reaches Discord's socket.
        let bad = json!({"client_id": snowflake(), "cmd": "SOMETHING_ELSE"});
        assert!(PresencePayload::parse(&bad).is_err());
    }

    #[test]
    fn details_over_the_discord_limit_is_refused() {
        let bad = json!({"client_id": snowflake(), "details": "x".repeat(200)});
        let e = PresencePayload::parse(&bad).unwrap_err();
        assert!(e.contains("128"), "{e}");
    }

    #[test]
    fn a_well_formed_payload_parses() {
        let ok = json!({
            "client_id": snowflake(),
            "details": "Playing Baseplate",
            "state": "In a server",
            "start": 1_700_000_000,
            "large_image_key": "a13913198647",
        });
        let p = PresencePayload::parse(&ok).unwrap();
        assert_eq!(p.client_id, snowflake());
        assert_eq!(p.details.as_deref(), Some("Playing Baseplate"));
    }

    /// A key Cordial resolved becomes the picture; any other is nothing.
    #[test]
    fn a_resolved_key_becomes_the_image_and_an_unknown_one_is_ignored() {
        super::remember_image("a13913198647", "https://tr.rbxcdn.com/180DAY-abc/420/420/Image/Png/noFilter");

        let payload = PresencePayload::parse(&json!({
            "client_id": snowflake(),
            "large_image_key": "a13913198647",
            "large_text": "Game: Crossroads",
        }))
        .unwrap();
        let assets = &payload.to_activity()["assets"];
        assert_eq!(assets["large_image"], "https://tr.rbxcdn.com/180DAY-abc/420/420/Image/Png/noFilter");
        assert_eq!(assets["large_text"], "Game: Crossroads");

        // **The property that replaces host-checking a URL.** A plugin can
        // send any key it likes; one Cordial never issued resolves to nothing,
        // so there is no string it can send that becomes a link.
        let invented = PresencePayload::parse(&json!({
            "client_id": snowflake(),
            "large_image_key": "notakeycordialissued",
        }))
        .unwrap();
        assert!(
            invented.to_activity()["assets"]["large_image"].is_null(),
            "an unresolved key must not become an image"
        );
    }

    #[test]
    fn a_key_that_is_not_key_shaped_is_refused() {
        for bad in ["../../evil", "1&x=2", "http://example.com/x.png", "a13913198647 ", &"a".repeat(41)] {
            let e = PresencePayload::parse(&json!({"client_id": snowflake(), "large_image_key": bad})).unwrap_err();
            assert!(e.contains("key"), "{bad:?} gave: {e}");
        }
    }

    /// **Cleared is not the same as never set.** A game that clears its image
    /// must get no picture, not Cordial's icon back.
    #[test]
    fn a_cleared_image_writes_no_key() {
        let payload = PresencePayload::parse(&json!({"client_id": snowflake(), "large_image_key": ""})).unwrap();
        let activity = payload.to_activity();
        assert!(activity["assets"]["large_image"].is_null(), "a cleared image must not become a URL: {activity}");
    }

    /// A game clears a line by setting it to `""`, which arrives here as an empty string.
    #[test]
    fn a_cleared_line_is_left_out_of_the_activity() {
        let payload = json!({"client_id": snowflake(), "details": "", "state": "In a lobby"});
        let activity = PresencePayload::parse(&payload).unwrap().to_activity();
        assert!(activity.get("details").is_none(), "a cleared line must not be sent: {activity}");
        assert_eq!(activity["state"], "In a lobby");

        let payload = json!({"client_id": snowflake(), "details": "Round 3", "state": ""});
        let activity = PresencePayload::parse(&payload).unwrap().to_activity();
        assert_eq!(activity["details"], "Round 3");
        assert!(activity.get("state").is_none(), "a cleared line must not be sent: {activity}");
    }

    #[test]
    fn text_of_one_character_is_left_out_of_the_activity() {
        let payload = json!({"client_id": snowflake(), "details": "5", "state": "ab", "large_text": "x",
            "small_text": "y"});
        let activity = PresencePayload::parse(&payload).unwrap().to_activity();
        assert!(activity.get("details").is_none(), "{activity}");
        assert_eq!(activity["state"], "ab");
        assert!(activity["assets"]["large_text"].is_null(), "{activity}");
        assert!(activity["assets"]["small_text"].is_null(), "{activity}");
    }

    /// Stands in for Discord: accepts one connection, answers the handshake and reports the
    /// `SET_ACTIVITY` frame. Not a substitute for watching a real Discord client.
    fn spawn_fake_discord(path: PathBuf) -> std::sync::mpsc::Receiver<(u32, Value)> {
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let (op, body) = read_frame(&mut stream).unwrap();
            assert_eq!(op, OP_HANDSHAKE);
            let handshake: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(handshake["v"], 1);
            tx.send((op, handshake)).unwrap();
            // Acknowledge the handshake the way Discord does, so
            // DiscordPresence::ensure_connected's read_frame does not hang.
            write_frame(&mut stream, OP_FRAME, &json!({"evt": "READY"})).unwrap();

            let (op, body) = read_frame(&mut stream).unwrap();
            let cmd: Value = serde_json::from_slice(&body).unwrap();
            tx.send((op, cmd)).unwrap();
            write_frame(&mut stream, OP_FRAME, &json!({"evt": null})).unwrap();
        });
        rx
    }

    // XDG_RUNTIME_DIR is process-wide and tests run in parallel, so every test that sets it holds
    // this.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn presence_set_speaks_discords_framing_to_a_local_socket() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("cordial-discord-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("XDG_RUNTIME_DIR", &dir);
        let socket_path = dir.join("discord-ipc-0");

        let rx = spawn_fake_discord(socket_path.clone());

        let mut presence = DiscordPresence::new();
        let payload = PresencePayload::parse(&json!({
            "client_id": snowflake(),
            "details": "Playing Baseplate",
            "state": "In a server",
        }))
        .unwrap();
        presence.set(&payload).expect("the fake Discord should accept a well-formed activity");

        let (op, handshake_body) = rx.recv().unwrap();
        assert_eq!(op, OP_HANDSHAKE);
        assert_eq!(handshake_body["client_id"], snowflake());

        let (op, activity_frame) = rx.recv().unwrap();
        assert_eq!(op, OP_FRAME);
        assert_eq!(activity_frame["cmd"], "SET_ACTIVITY");
        assert_eq!(activity_frame["args"]["activity"]["details"], "Playing Baseplate");
        assert_eq!(activity_frame["args"]["activity"]["state"], "In a server");

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A fake Discord that refuses the activity the way the real one does.
    fn spawn_refusing_discord(path: PathBuf) -> std::sync::mpsc::Receiver<Value> {
        let listener = UnixListener::bind(&path).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            read_frame(&mut stream).unwrap();
            write_frame(&mut stream, OP_FRAME, &json!({"evt": "READY"})).unwrap();

            let (_, body) = read_frame(&mut stream).unwrap();
            tx.send(serde_json::from_slice(&body).unwrap()).unwrap();
            // The shape Discord answers with when it will not store the
            // activity: a perfectly well-formed frame that happens to say no.
            write_frame(
                &mut stream,
                OP_FRAME,
                &json!({
                    "cmd": "SET_ACTIVITY",
                    "evt": "ERROR",
                    "data": {"code": 4000, "message": "Invalid activity"},
                }),
            )
            .unwrap();
        });
        rx
    }

    /// Discord refuses an activity with a well-formed reply, which must not read as success.
    #[test]
    fn a_refused_activity_is_reported_as_a_failure() {
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("cordial-discord-refuse-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("XDG_RUNTIME_DIR", &dir);

        let rx = spawn_refusing_discord(dir.join("discord-ipc-0"));

        let mut presence = DiscordPresence::new();
        let payload = PresencePayload::parse(&json!({"client_id": snowflake()})).unwrap();
        let err = presence.set(&payload).expect_err("Discord said ERROR, so this must not report success");

        // The message carries Discord's own words, because "it failed" without
        // them sends the reader back to a packet capture.
        assert!(err.contains("refused"), "got: {err}");
        assert!(err.contains("4000"), "Discord's code must survive: {err}");
        assert!(err.contains("Invalid activity"), "Discord's message must survive: {err}");

        // And the activity really was sent -- this is a refusal, not a
        // failure to transmit.
        assert_eq!(rx.recv().unwrap()["cmd"], "SET_ACTIVITY");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn presence_set_fails_cleanly_when_nothing_is_listening() {
        // The normal case: Discord is not running. This must return an
        // error promptly, not hang and not panic.
        let _guard = ENV_LOCK.lock().unwrap();
        let dir = std::env::temp_dir().join(format!("cordial-discord-absent-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::env::set_var("XDG_RUNTIME_DIR", &dir);

        let mut presence = DiscordPresence::new();
        let payload = PresencePayload::parse(&json!({"client_id": snowflake()})).unwrap();
        let err = presence.set(&payload).expect_err("nothing is listening on any candidate socket");
        assert!(err.contains("not running"), "{err}");

        let _ = std::fs::remove_dir_all(&dir);
    }
}
