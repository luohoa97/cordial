//! What a Roblox client's own log says happened: joined, left, server address.
//! Runtime-agnostic, so the format knowledge lives once and each runtime only
//! decides where its lines come from.

/// The marker a `[BloxstrapRPC]` line carries; decoded elsewhere.
pub const RPC_MARKER: &str = "[BloxstrapRPC]";

/// Something worth knowing that happened in a game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// A game was joined. Resolve `universe_id` for a title; `place_id` is what a
    /// `roblox://` deep link uses.
    Joined { place_id: u64, universe_id: u64, user_id: u64 },
    /// The server instance being joined, from the line before the join. A deep
    /// link with `gameInstanceId=job_id` puts somebody in this server. Marker and
    /// shape adapted from Bloxstrap (MIT, Bloxstrap Labs).
    Joining { job_id: String, place_id: u64 },
    /// The address the client is connected through. It arrives on its own line
    /// after [`Event::Joined`].
    Server { address: String, port: u16 },
    /// The user left the game for the app (`leaveUGCGameInternal`). Disconnects
    /// do not count: a session has several (teleports, websockets), and closing
    /// on one would close mid-teleport.
    Left,
    /// A `[BloxstrapRPC]` line, verbatim, for `bloxstrap_rpc::parse_line` in the
    /// Android runtime.
    Rpc(String),
    /// The settings reloader applied Roblox's settings document, which reverts
    /// every `DF*` override, so `flag_reapply` puts them back. It runs about every
    /// two minutes. A failed fetch reverts nothing and is not this event.
    SettingsRefreshed,
    /// The engine has taken its copy of the launch settings and is writing it to its
    /// flag cache. `flag_reapply` sends nothing before this (ADR-051).
    FlagCacheCopied,
}

/// One log line as an [`Event`], or `None`. Pure, and fields are found by name,
/// so a build that adds one does not shift the others.
pub fn parse_line(line: &str) -> Option<Event> {
    if line.contains(RPC_MARKER) {
        return Some(Event::Rpc(line.to_owned()));
    }
    if line.contains("[FLog::SingleSurfaceApp] leaveUGCGameInternal") {
        return Some(Event::Left);
    }
    // Two wordings end a refresh: `finished flag fetch`, and on another channel
    // `Skipping flag cache write` (pull request 73). A failed fetch applies
    // nothing.
    if line.contains("[FLog::DynamicFastVariableReloader]")
        && (line.contains("finished flag fetch") || line.contains("Skipping flag cache write"))
    {
        return Some(Event::SettingsRefreshed);
    }
    // Not `Writing pending flag cache to disk`, which comes before the copy.
    if line.contains("[FlagCache] writeFlagCache: Writing flag cache file") {
        return Some(Event::FlagCacheCopied);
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
        // Checked because it goes into a URL handed to another program: a job id
        // is 36 characters of hex and dashes.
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
