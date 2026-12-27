//! Adds games played in the macOS client to the profile's play history
//! (ADR-083), without name or FPS, which this runtime does not have. Saved every
//! minute too, because closing the window may not report leaving.

use cordial_host_core::play_history::{self, Played};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const EVERY: Duration = Duration::from_secs(60);

pub struct History {
    profile_dir: PathBuf,
    /// The game, with the seconds that could not be saved yet, and up to when the
    /// time in it has been counted.
    session: Option<(Played, Instant)>,
}

impl History {
    pub fn new(profile_dir: PathBuf) -> History {
        History { profile_dir, session: None }
    }

    pub fn joined(&mut self, universe: u64, place: u64) {
        // Another place of the same game: a teleport, which is not a new session.
        if self.session.as_ref().is_some_and(|(game, _)| game.universe == universe) {
            return;
        }
        self.end();
        self.session = Some((Played { universe, place, ..Default::default() }, Instant::now()));
    }

    /// Save what is due.
    pub fn tick(&mut self) {
        if self.session.as_ref().is_some_and(|(_, counted)| counted.elapsed() >= EVERY) {
            self.save();
        }
    }

    /// The player left the game, or the run is over.
    pub fn end(&mut self) {
        self.save();
        self.session = None;
    }

    fn save(&mut self) {
        let Some((game, counted)) = &mut self.session else { return };
        let seconds = counted.elapsed().as_secs();
        *counted += Duration::from_secs(seconds);
        game.seconds += seconds;
        let last_played = std::time::UNIX_EPOCH.elapsed().map_or(0, |since| since.as_secs());
        match play_history::add(&self.profile_dir, Played { last_played, ..game.clone() }) {
            Ok(()) => game.seconds = 0,
            Err(e) => tracing::warn!(target: "game", "could not save the play history: {e}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_that_could_not_be_saved_is_saved_later() {
        let dir = std::env::temp_dir().join(format!("cordial-rosemary-history-late-{}", std::process::id()));
        let mut history = History::new(dir.clone());
        history.joined(99, 1818);
        history.session.as_mut().unwrap().1 -= Duration::from_secs(61);
        history.tick();
        std::fs::create_dir_all(&dir).unwrap();
        history.end();
        let games = play_history::load(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(games.iter().map(|game| game.seconds).collect::<Vec<_>>(), [61]);
    }

    #[test]
    fn a_teleport_stays_one_session_and_time_is_counted_once() {
        let dir = std::env::temp_dir().join(format!("cordial-rosemary-history-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let mut history = History::new(dir.clone());
        let ago = |history: &mut History, seconds| {
            history.session.as_mut().unwrap().1 -= Duration::from_secs(seconds);
        };
        history.end();
        assert!(play_history::load(&dir).unwrap().is_empty(), "nothing was played");

        history.joined(99, 1818);
        history.tick();
        assert!(play_history::load(&dir).unwrap().is_empty(), "not due yet");
        ago(&mut history, 61);
        history.tick();
        history.joined(99, 1819);
        ago(&mut history, 10);
        // Another game without a leave in between, then the end of the run.
        history.joined(7, 70);
        history.end();
        history.end();

        let games = play_history::load(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let short: Vec<_> = games.iter().map(|game| (game.universe, game.place, game.seconds)).collect();
        assert_eq!(short, [(7, 70, 0), (99, 1818, 71)]);
        assert!(games.iter().all(|game| game.last_played > 0));
    }
}
