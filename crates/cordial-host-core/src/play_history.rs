//! The games played on a profile, written by the client and read by the launcher.
//!
//! One small file in the profile, so it is per account and goes when the profile
//! does. Nothing sends it anywhere (ADR-083). Only the client that holds the
//! profile writes it; the launcher reads it, or deletes the whole file.

use crate::i18n::{fill, tr};
use serde::{Deserialize, Serialize};
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

/// One game. The last four are the last session's, and `None` is not known.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Played {
    pub universe: u64,
    /// What to join to play it again.
    pub place: u64,
    /// Empty when Roblox did not say.
    pub name: String,
    pub creator: String,
    /// Unix seconds.
    pub last_played: u64,
    /// In every session together.
    pub seconds: u64,
    pub server: Option<String>,
    pub ping_ms: Option<u32>,
    pub fps: Option<u32>,
    pub low_fps: Option<u32>,
}

pub fn path_in(profile_dir: &Path) -> PathBuf {
    profile_dir.join("play-history.json")
}

fn tmp_in(profile_dir: &Path) -> PathBuf {
    profile_dir.join("play-history.json.tmp")
}

/// Where the launcher keeps the pictures of the games on its cards. They show
/// what was played, so they are per profile and go when the history does.
pub fn icons_dir(profile_dir: &Path) -> PathBuf {
    let profile = profile_dir.file_name().unwrap_or("unnamed".as_ref());
    cordial_update::install::cache_root().join("game-icons").join(profile)
}

/// Every game, the last one played first.
pub fn load(profile_dir: &Path) -> io::Result<Vec<Played>> {
    let text = match std::fs::read(path_in(profile_dir)) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    Ok(serde_json::from_slice(&text)?)
}

/// Add `session` to its game's entry: its `seconds` to the total, and the rest
/// in place of what was there. A name Roblox did not give keeps the old one.
///
/// The file is read again each time, so clearing it while a game runs works.
pub fn add(profile_dir: &Path, session: Played) -> io::Result<()> {
    add_with(profile_dir, session, &|| ())
}

/// `written` is called between writing the new file and putting it in place, for
/// the test.
fn add_with(profile_dir: &Path, session: Played, written: &dyn Fn()) -> io::Result<()> {
    // Before reading, so that `clear` finds it if it runs from here on.
    let tmp = tmp_in(profile_dir);
    let mut file = std::fs::File::create(&tmp)?;
    let mut games = match load(profile_dir) {
        Ok(games) => games,
        // Written whole and renamed, so this is not a write cut short. Nothing
        // can be read out of it, and keeping it would stop the history for good.
        Err(e) if e.kind() == io::ErrorKind::InvalidData || e.kind() == io::ErrorKind::UnexpectedEof => {
            tracing::warn!(target: "game", "starting a new play history, the old one cannot be read: {e}");
            Vec::new()
        }
        Err(e) => return Err(e),
    };
    let mut entry = session.clone();
    if let Some(at) = games.iter().position(|game| game.universe == entry.universe) {
        let old = games.remove(at);
        entry.seconds = entry.seconds.saturating_add(old.seconds);
        if entry.name.is_empty() {
            (entry.name, entry.creator, entry.place) = (old.name, old.creator, old.place);
        }
    }
    games.insert(0, entry);
    file.write_all(&serde_json::to_vec(&games)?)?;
    // Or a power cut can leave the new name on an empty file, and with it goes
    // every game there was.
    file.sync_all()?;
    written();
    match std::fs::rename(&tmp, path_in(profile_dir)) {
        // Cleared since it was read, so what was read must not come back.
        Err(e) if e.kind() == io::ErrorKind::NotFound => add_with(profile_dir, session, written),
        done => done,
    }
}

/// The history and the pictures.
pub fn clear(profile_dir: &Path) -> io::Result<()> {
    clear_both(profile_dir, &icons_dir(profile_dir))
}

fn clear_both(profile_dir: &Path, icons: &Path) -> io::Result<()> {
    let gone = |done: io::Result<()>| match done {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    };
    // A client may be saving what it read before this. Without its new file it
    // starts again, and one it put in place just before that goes too.
    for file in [path_in(profile_dir), tmp_in(profile_dir), path_in(profile_dir)] {
        gone(std::fs::remove_file(file))?;
    }
    gone(std::fs::remove_dir_all(icons))
}

/// `9000` as `2 h 30 min`.
pub fn time_played(seconds: u64) -> String {
    match (seconds / 3600, seconds / 60 % 60) {
        (0, 0) => tr("under a minute"),
        (0, m) => fill(&tr("{m} min"), &[("m", &m)]),
        (h, m) if m > 0 && h < 10 => fill(&tr("{h} h {m} min"), &[("h", &h), ("m", &m)]),
        (h, _) => fill(&tr("{h} h"), &[("h", &h)]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(universe: u64, seconds: u64) -> Played {
        Played { universe, place: universe * 10, name: format!("Game {universe}"), seconds, ..Default::default() }
    }

    #[test]
    fn time_adds_up_and_the_last_game_comes_first() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()).unwrap(), []);
        add(dir.path(), Played { fps: Some(60), ..session(1, 100) }).unwrap();
        add(dir.path(), session(2, 5)).unwrap();
        add(dir.path(), Played { fps: Some(144), ..session(1, 20) }).unwrap();
        let games = load(dir.path()).unwrap();
        assert_eq!(games, [Played { fps: Some(144), ..session(1, 120) }, session(2, 5)]);
        let icons = dir.path().join("icons");
        std::fs::create_dir(&icons).unwrap();
        std::fs::write(icons.join("1-256.png"), "").unwrap();
        clear_both(dir.path(), &icons).unwrap();
        clear_both(dir.path(), &icons).unwrap();
        assert_eq!(load(dir.path()).unwrap(), []);
        assert!(!icons.exists());
    }

    #[test]
    fn what_is_cleared_during_a_save_does_not_come_back() {
        let dir = tempfile::tempdir().unwrap();
        add(dir.path(), session(1, 100)).unwrap();
        add(dir.path(), session(2, 100)).unwrap();
        let cleared = std::cell::Cell::new(false);
        let clear_once = || {
            if !cleared.replace(true) {
                clear_both(dir.path(), &dir.path().join("icons")).unwrap();
            }
        };
        add_with(dir.path(), session(1, 5), &clear_once).unwrap();
        assert_eq!(load(dir.path()).unwrap(), [session(1, 5)]);
        // What a crash left goes as well.
        std::fs::write(tmp_in(dir.path()), "[]").unwrap();
        clear_both(dir.path(), &dir.path().join("icons")).unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn a_game_keeps_its_name_when_roblox_does_not_answer() {
        let dir = tempfile::tempdir().unwrap();
        add(dir.path(), session(1, 1)).unwrap();
        add(dir.path(), Played { universe: 1, place: 99, seconds: 1, ..Default::default() }).unwrap();
        assert_eq!(load(dir.path()).unwrap(), [session(1, 2)]);
    }

    #[test]
    fn a_file_that_cannot_be_read_is_replaced_and_one_from_a_later_version_is_not() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(path_in(dir.path()), "[{\"universe\":").unwrap();
        assert!(load(dir.path()).is_err());
        add(dir.path(), session(1, 1)).unwrap();
        assert_eq!(load(dir.path()).unwrap().len(), 1);
        std::fs::write(path_in(dir.path()), r#"[{"universe":7,"seconds":3,"new":true}]"#).unwrap();
        assert_eq!(load(dir.path()).unwrap()[0].seconds, 3);
    }

    #[test]
    fn times_are_short() {
        let shown = [0, 59, 60, 3599, 3600, 9000, 35_999, 36_060, 360_000].map(time_played);
        let expected =
            ["under a minute", "under a minute", "1 min", "59 min", "1 h", "2 h 30 min", "9 h 59 min", "10 h", "100 h"];
        assert_eq!(shown, expected);
    }
}
