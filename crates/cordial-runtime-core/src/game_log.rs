//! What a Roblox client's own log says happened: joined, left, server address.
//!
//! Runtime-agnostic. The Android runtime tails the engine's log file and the
//! macOS client's lines are expected to read the same, so the format knowledge
//! lives here once and each runtime only decides where its lines come from.
//! Moved out of `cordial-runtime` so the Rosemary parser stops being a second
//! copy that can drift from it.

/// The marker a `[BloxstrapRPC]` line carries; decoded elsewhere.
pub const RPC_MARKER: &str = "[BloxstrapRPC]";

/// Something worth knowing that happened in a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A game was joined. Both ids come off the same line.
    ///
    /// `universe_id` is the one to resolve to a title -- Roblox's
    /// `games?universeIds=` takes universes, not places -- and `place_id` is
    /// the one a `roblox://` deep link uses. Neither is looked up here.
    Joined { place_id: u64, universe_id: u64, user_id: u64 },
    /// The server instance being joined, from the line before the join.
    ///
    /// `job_id` is what a `roblox://experiences/start?...&gameInstanceId=`
    /// deep link needs to put somebody in *this* server rather than a fresh
    /// one, which is how Bloxstrap's "Join server" button works -- a plain URL
    /// button, not Discord's join-secret machinery. Adapted from Bloxstrap
    /// (MIT, Bloxstrap Labs): the marker and the shape, not its implementation.
    Joining { job_id: String, place_id: u64 },
    /// The address the client is connected through, from the same join.
    ///
    /// Reported separately from [`Event::Joined`] because it arrives on its own
    /// line a few milliseconds later, and because a consumer that wants the
    /// join does not necessarily want the address.
    Server { address: String, port: u16 },
    /// The user left the game and went back to the app.
    ///
    /// `leaveUGCGameInternal`, not a disconnect. The log carries several
    /// disconnects per session -- a websocket giving up, a teleport between
    /// places, the peer going away -- and treating any of those as "left"
    /// would close the client mid-teleport. This one fires when the engine
    /// returns to its own home screen, twice in the capture and both times
    /// after the user actually left.
    Left,
    /// A `[BloxstrapRPC]` line, handed on verbatim for
    /// `bloxstrap_rpc::parse_line` in the Android runtime to decode.
    ///
    /// Passed through rather than parsed here so that this module stays "what
    /// the log said" and the protocol stays in the module that documents it.
    Rpc(String),
    /// The engine's settings reloader ran and applied Roblox's settings document.
    ///
    /// Not about a game at all, and here because this is the one place that
    /// already tails the engine's log. It is what `flag_reapply` waits for: the
    /// refresh reverts every `DF*` override, so the overrides go back in
    /// straight after it. The line is the last of the refresh, written after
    /// the flag cache is, and has been in every log that ran past two minutes
    /// at about 120, 241 and 362 seconds.
    ///
    /// `Could not fetch settings` means the fetch failed, which reverts nothing
    /// and is deliberately not this event. The `Skipping flag cache write`
    /// wording was found in a contributor's log (pull request 73).
    SettingsRefreshed,
}

/// One log line, or `None` if it is not one of the four.
///
/// Pure, and the whole of the format knowledge. Every field is found by name
/// rather than by position: the join line has eight comma-separated fields
/// today and a build that adds a ninth must not shift the meaning of the ones
/// before it.
pub fn parse_line(line: &str) -> Option<Event> {
    if line.contains(RPC_MARKER) {
        return Some(Event::Rpc(line.to_owned()));
    }
    if line.contains("[FLog::SingleSurfaceApp] leaveUGCGameInternal") {
        return Some(Event::Left);
    }
    // Two wordings of the end of a refresh: `finished flag fetch`, seen in every
    // log that ran past two minutes, and `Skipping flag cache write: ...`, which
    // a contributor's log shows in its place in a session on another channel.
    // The failed fetch (`Could not fetch settings`) and the rollout-time line
    // after it apply no document and revert nothing, so they are not events.
    if line.contains("[FLog::DynamicFastVariableReloader]")
        && (line.contains("finished flag fetch") || line.contains("Skipping flag cache write"))
    {
        return Some(Event::SettingsRefreshed);
    }
    if line.contains("[FLog::GameJoinLoadTime]") && line.contains("game_join_loadtime") {
        // All three or none. A join with one id and not the others is a line
        // this parser does not understand, and reporting part of it would put
        // a zero in front of somebody as though it were a place or a person.
        let place_id = field_u64(line, "placeid:")?;
        let universe_id = field_u64(line, "universeid:")?;
        let user_id = field_u64(line, "userid:")?;
        return Some(Event::Joined { place_id, universe_id, user_id });
    }
    // `! Joining game '<jobid>' place <placeid> at <address>`. The job id is
    // the only place the server instance is named, and without it a "Join
    // server" button can only start a *new* server, which is not joining.
    if line.contains("! Joining game '") {
        let job_id = field_after(line, "! Joining game '", &['\''])?.to_owned();
        // A job id is a UUID. Checked rather than trusted because it goes into
        // a URL handed to another program: 36 characters of hex and dashes is
        // the same shape Bloxstrap's own pattern requires, and anything else
        // means this line is not what it looks like.
        if job_id.len() != 36 || !job_id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-') {
            return None;
        }
        let place_id = field_u64(line, "' place ")?;
        return Some(Event::Joining { job_id, place_id });
    }
    if line.contains("[FLog::Network] UDMUX Address") {
        // The UDMUX address, not the "RCC Server Address" later on the same
        // line -- that one is 10.60.2.168 in the capture, a private address on
        // Roblox's own network that means nothing outside it.
        let address = field_after(line, "UDMUX Address = ", &[',', ' ', '|'])?;
        let rest = line.split_once("UDMUX Address")?.1;
        let port = field_after(rest, "Port = ", &[',', ' ', '|'])?.parse().ok()?;
        return Some(Event::Server { address: address.to_owned(), port });
    }
    None
}

/// The digits following `key`, stopping at the first non-digit.
fn field_u64(line: &str, key: &str) -> Option<u64> {
    let rest = line.split_once(key)?.1;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

/// The text following `key`, up to any of `stop`.
fn field_after<'a>(line: &'a str, key: &str, stop: &[char]) -> Option<&'a str> {
    let rest = line.split_once(key)?.1;
    let end = rest.find(|c| stop.contains(&c)).unwrap_or(rest.len());
    let value = &rest[..end];
    (!value.is_empty()).then_some(value)
}

