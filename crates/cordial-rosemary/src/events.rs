//! Turning the macOS client's log lines into `game.joined` and `game.left`. It
//! runs the same engine as Android (see `game_log.rs`), so the same lines matter:
//! `game_join_loadtime`, `leaveUGCGameInternal` and `! Joining game`, which names
//! the server instance. They appear in the output Rosemary passes through.
//!
//! A join is reported only with all three ids, and a leave only for that exact
//! marker, because a disconnect and a teleport are not leaving.

use cordial_protocol::msg::{GameJoined, GameLeft, SessionState};
use cordial_protocol_runtime::game_log::{parse_line, Event};

/// What one log line amounted to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observed {
    Joined(GameJoined, SessionState),
    Left(GameLeft),
    /// The client turned its own "launch on login" on or off.
    LoginItem(bool),
}

/// What the fork prints when a guest registers or unregisters a login item
/// (`servicemanagement::NOTICE` there; the two are separate repositories).
const LOGIN_ITEM_NOTICE: &str = "rosemary-login-item:";

/// The login items Roblox's own settings drive, the app and its menu bar helper.
/// Any other identifier is not Cordial's to act on, so a game printing this line
/// for another name cannot touch the switch.
const ROBLOX_LOGIN_ITEMS: [&str; 2] = ["com.roblox.RobloxPlayer", "com.roblox.RobloxPlayer.MenuBar"];

/// `enabled`/`disabled` from a login item notice for Roblox's own item.
pub fn login_item(line: &str) -> Option<bool> {
    let rest = line.strip_prefix(LOGIN_ITEM_NOTICE)?.trim();
    let (state, id) = rest.split_once(' ')?;
    if !ROBLOX_LOGIN_ITEMS.contains(&id) {
        return None;
    }
    match state {
        "enabled" => Some(true),
        "disabled" => Some(false),
        _ => None,
    }
}

/// Remembers the server instance from the line before the join, which is the
/// only place it is named.
#[derive(Debug, Default)]
pub struct LineParser {
    joining: Option<(String, u64)>,
}

impl LineParser {
    /// Feed one line. `now_ms` is Unix milliseconds, passed in for tests.
    pub fn feed(&mut self, line: &str, now_ms: u64) -> Option<Observed> {
        if let Some(enabled) = login_item(line) {
            return Some(Observed::LoginItem(enabled));
        }
        match parse_line(line)? {
            Event::Left => {
                self.joining = None;
                Some(Observed::Left(GameLeft { at: now_ms }))
            }
            Event::Joining { job_id, place_id } => {
                self.joining = Some((job_id, place_id));
                None
            }
            Event::Joined { place_id, universe_id, user_id } => {
                let job_id = self.joining.take().filter(|(_, p)| *p == place_id).map(|(j, _)| j);
                Some(Observed::Joined(
                    GameJoined { place_id, universe_id: Some(universe_id), job_id, at: now_ms },
                    // A join carries a user id, so someone is signed in; no more is claimed.
                    SessionState { signed_in: true, user_id: Some(user_id) },
                ))
            }
            // Server address, RPC and settings refresh have no protocol message here yet.
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const JOB: &str = "0123abcd-4567-89ef-0123-456789abcdef";

    fn join_line() -> String {
        "2026-12-18T01:00:00.000Z,1.0,1,6 [FLog::GameJoinLoadTime] Report game_join_loadtime: placeid:1818,universeid:99,userid:42,joinU:5".into()
    }

    #[test]
    fn roblox_turning_launch_on_login_on_and_off_is_seen() {
        let mut p = LineParser::default();
        let on = "rosemary-login-item: enabled com.roblox.RobloxPlayer.MenuBar";
        let off = "rosemary-login-item: disabled com.roblox.RobloxPlayer.MenuBar";
        assert_eq!(p.feed(on, 0), Some(Observed::LoginItem(true)));
        assert_eq!(p.feed(off, 0), Some(Observed::LoginItem(false)));
        // "Launch at login" drives the app itself.
        assert_eq!(p.feed("rosemary-login-item: enabled com.roblox.RobloxPlayer", 0), Some(Observed::LoginItem(true)));
        assert_eq!(
            p.feed("rosemary-login-item: disabled com.roblox.RobloxPlayer", 0),
            Some(Observed::LoginItem(false))
        );
    }

    #[test]
    fn another_programs_login_item_or_a_malformed_line_is_not_acted_on() {
        let mut p = LineParser::default();
        for line in [
            "rosemary-login-item: enabled com.example.Other",
            "rosemary-login-item: enabled",
            "rosemary-login-item: maybe com.roblox.RobloxPlayer.MenuBar",
            "x rosemary-login-item: enabled com.roblox.RobloxPlayer.MenuBar",
        ] {
            assert_eq!(p.feed(line, 0), None, "{line}");
        }
    }

    #[test]
    fn a_join_carries_all_three_ids_and_the_server_named_just_before() {
        let mut p = LineParser::default();
        assert_eq!(p.feed(&format!("x ! Joining game '{JOB}' place 1818 at 1.2.3.4"), 1), None);
        let Some(Observed::Joined(j, s)) = p.feed(&join_line(), 7) else { panic!("no join") };
        assert_eq!((j.place_id, j.universe_id, j.job_id.as_deref(), j.at), (1818, Some(99), Some(JOB), 7));
        assert_eq!(s, SessionState { signed_in: true, user_id: Some(42) });
    }

    #[test]
    fn a_server_for_another_place_is_not_attached_and_a_partial_join_is_ignored() {
        let mut p = LineParser::default();
        p.feed(&format!("! Joining game '{JOB}' place 5 at x"), 1);
        let Some(Observed::Joined(j, _)) = p.feed(&join_line(), 2) else { panic!() };
        assert_eq!(j.job_id, None);
        assert_eq!(p.feed("[FLog::GameJoinLoadTime] game_join_loadtime: placeid:1,universeid:2", 3), None);
    }

    #[test]
    fn only_the_leave_marker_is_a_leave() {
        let mut p = LineParser::default();
        assert_eq!(
            p.feed("[FLog::SingleSurfaceApp] leaveUGCGameInternal", 9),
            Some(Observed::Left(GameLeft { at: 9 }))
        );
        assert_eq!(p.feed("[FLog::Network] Disconnect: peer went away", 9), None);
        // A job id that is not a UUID is dropped rather than carried.
        p.feed("! Joining game 'x --evil' place 1818 at y", 1);
        let Some(Observed::Joined(j, _)) = p.feed(&join_line(), 2) else { panic!() };
        assert_eq!(j.job_id, None);
    }
}
