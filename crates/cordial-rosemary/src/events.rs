//! Turning the client's own log lines into `game.joined` and `game.left`.
//!
//! The Android runtime tails the engine's log file for these (`game_log.rs` in
//! `cordial-runtime`). The macOS client runs the same engine, so the two lines
//! that matter are expected to read the same, and this module understands only
//! those: the join (`game_join_loadtime`, with place, universe and user ids)
//! and `leaveUGCGameInternal`, plus the `! Joining game` line that names the
//! server instance.
//!
//! **INFERRED, and the first thing to measure:** that the macOS client writes
//! these lines to the stdout or stderr that Rosemary passes through, and not
//! only to a log file under the prefix. Nothing here was run against Rosemary
//! or Roblox. If the lines are only in a file, the fix is to tail that file
//! into [`LineParser::feed`]; the parsing does not change. Until that is
//! measured the manifest keeps declaring no events, so a consumer is not told
//! this runtime publishes something it may not.
//!
//! A join is reported only with all three ids, and a leave only for the exact
//! `leaveUGCGameInternal` marker, for the reason `game_log.rs` gives: a
//! disconnect and a teleport are not leaving.

use cordial_protocol::msg::{GameJoined, GameLeft, SessionState};

/// What one log line amounted to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Observed {
    Joined(GameJoined, SessionState),
    Left(GameLeft),
}

/// Remembers the server instance from the line before the join, which is the
/// only place it is named.
#[derive(Debug, Default)]
pub struct LineParser {
    joining: Option<(String, u64)>,
}

impl LineParser {
    /// Feed one line; `now_ms` is Unix milliseconds, passed in so tests are exact.
    pub fn feed(&mut self, line: &str, now_ms: u64) -> Option<Observed> {
        if line.contains("[FLog::SingleSurfaceApp] leaveUGCGameInternal") {
            self.joining = None;
            return Some(Observed::Left(GameLeft { at: now_ms }));
        }
        if let Some(rest) = line.split_once("! Joining game '").map(|(_, r)| r) {
            let job = rest.split('\'').next().unwrap_or("");
            // A UUID, because it can end up in a URL given to another program.
            let uuid = job.len() == 36 && job.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
            if uuid {
                if let Some(place) = digits_after(line, "' place ") {
                    self.joining = Some((job.to_owned(), place));
                }
            }
            return None;
        }
        if line.contains("[FLog::GameJoinLoadTime]") && line.contains("game_join_loadtime") {
            // All three or none: part of a join line is a line not understood.
            let place_id = digits_after(line, "placeid:")?;
            let universe_id = digits_after(line, "universeid:")?;
            let user_id = digits_after(line, "userid:")?;
            let job_id = self.joining.take().filter(|(_, p)| *p == place_id).map(|(j, _)| j);
            return Some(Observed::Joined(
                GameJoined { place_id, universe_id: Some(universe_id), job_id, at: now_ms },
                // A join carries a user id, so someone is signed in; no more is claimed.
                SessionState { signed_in: true, user_id: Some(user_id) },
            ));
        }
        None
    }
}

fn digits_after(line: &str, key: &str) -> Option<u64> {
    let rest = line.split_once(key)?.1;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    digits.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const JOB: &str = "0123abcd-4567-89ef-0123-456789abcdef";

    fn join_line() -> String {
        "2026-12-18T01:00:00.000Z,1.0,1,6 [FLog::GameJoinLoadTime] Report game_join_loadtime: placeid:1818,universeid:99,userid:42,joinU:5".into()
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
        assert_eq!(p.feed("[FLog::SingleSurfaceApp] leaveUGCGameInternal", 9), Some(Observed::Left(GameLeft { at: 9 })));
        assert_eq!(p.feed("[FLog::Network] Disconnect: peer went away", 9), None);
        // A job id that is not a UUID is dropped rather than carried.
        p.feed("! Joining game 'x --evil' place 1818 at y", 1);
        let Some(Observed::Joined(j, _)) = p.feed(&join_line(), 2) else { panic!() };
        assert_eq!(j.job_id, None);
    }
}
