//! What the client is doing right now, kept by Cordial and read by plugins, so they do not each
//! fold the event stream into their own copy. `cordial_runtime::game_log` derives it from the
//! engine's log and publishes the core events from the same updates, so the two cannot drift.
//!
//! Deliberately absent: **username and display name** (only the numeric id is logged; a name would
//! need a request to `users.roblox.com` on the player's behalf); **a server location** (the
//! launcher's table, `cordial_host_core::server_place`, ADR-083, is partial and goes stale, so
//! plugins get [`SessionState::server_address`] and no guess); and **anything the engine did not
//! say** (frame rate, memory, player list), which needs introspection ADR-001 and ADR-003 rule
//! out.

use serde::{Deserialize, Serialize};

/// A snapshot of the session. Every field is `Option`, and absent means *not known*, not zero.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionState {
    /// The place being played. What `roblox.com/games/<id>` names.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub place_id: Option<u64>,
    /// The experience the place belongs to. This is the one that resolves to a
    /// title through Roblox's API -- `games?universeIds=` takes universes, not
    /// places -- which is why both are carried rather than just the place.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub universe_id: Option<u64>,
    /// The server instance, a UUID, as a `&gameInstanceId=` deep link needs to join *this*
    /// server.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    /// The address the client is connected through, from `UDMUX Address`. Not the "RCC Server
    /// Address" on the same line, which is private to Roblox's network.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub server_address: Option<String>,
    /// Who is playing, as a Roblox user id.
    ///
    /// From the same log line as the place. No name -- see the module comment.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_id: Option<u64>,
    /// Unix seconds at which the current game was joined. Not a duration, which would be stale
    /// when read.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub joined_at: Option<u64>,
}

impl SessionState {
    /// Forget the game, keeping nothing, `user_id` included, or a plugin on the home screen would
    /// believe it current.
    pub fn left(&mut self) {
        *self = SessionState::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An absent key cannot be misread, unlike `"place_id": null`.
    #[test]
    fn nothing_known_is_an_empty_document() {
        let json = serde_json::to_string(&SessionState::default()).unwrap();
        assert_eq!(json, "{}");
    }

    #[test]
    fn a_full_state_round_trips() {
        let state = SessionState {
            place_id: Some(17625359962),
            universe_id: Some(6035872082),
            job_id: Some("3182c122-8e1c-4f50-b0ac-6fb67ba0082f".into()),
            server_address: Some("128.116.51.33".into()),
            user_id: Some(1826805362),
            joined_at: Some(1788200000),
        };
        let text = serde_json::to_string(&state).unwrap();
        assert_eq!(serde_json::from_str::<SessionState>(&text).unwrap(), state);
    }

    /// Including who was playing; see [`SessionState::left`].
    #[test]
    fn leaving_keeps_nothing() {
        let mut state = SessionState { place_id: Some(1), user_id: Some(2), joined_at: Some(3), ..Default::default() };
        state.left();
        assert_eq!(state, SessionState::default());
    }

    /// A job id surviving a teleport would make "Join server" name a server the player has left.
    /// `game_log` clears it whenever the place changes.
    #[test]
    fn a_new_place_keeps_nothing_from_the_old_one() {
        let mut state = SessionState {
            place_id: Some(1),
            job_id: Some("3182c122-8e1c-4f50-b0ac-6fb67ba0082f".into()),
            server_address: Some("128.116.51.33".into()),
            user_id: Some(42),
            ..Default::default()
        };
        // What `game_log` does on a join for a different place.
        state.left();
        state.place_id = Some(2);

        assert_eq!(state.job_id, None, "the old server must not follow the player");
        assert_eq!(state.server_address, None);
    }
}
