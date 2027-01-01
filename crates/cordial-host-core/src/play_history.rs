//! The games played on a profile, written by the client and read by the launcher.
//!
//! One small file in the profile, so it is per account and goes when the profile
//! does. Nothing sends it anywhere (ADR-083). The client that holds the profile
//! adds to it. The launcher reads it, takes one game out of it, or deletes the
//! whole file.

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
    change(profile_dir, &|games| add_to(games, session.clone()), &|| ())
}

fn add_to(games: &mut Vec<Played>, mut entry: Played) {
    if let Some(at) = games.iter().position(|game| game.universe == entry.universe) {
        let old = games.remove(at);
        entry.seconds = entry.seconds.saturating_add(old.seconds);
        if entry.name.is_empty() {
            (entry.name, entry.creator, entry.place) = (old.name, old.creator, old.place);
        }
    }
    games.insert(0, entry);
}

/// Take one game out of the history, with its pictures. A client still in that
/// game adds it again with what is played from here on.
pub fn remove(profile_dir: &Path, universe: u64) -> io::Result<()> {
    change(profile_dir, &|games| games.retain(|game| game.universe != universe), &|| ())?;
    remove_pictures(&icons_dir(profile_dir), universe);
    Ok(())
}

/// The launcher names them after the game and their size, the square ones in a
/// folder of their own.
fn remove_pictures(icons: &Path, universe: u64) {
    let of_game = format!("{universe}-");
    for dir in [icons.to_owned(), icons.join("square")] {
        for file in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            if file.file_name().to_string_lossy().starts_with(&of_game) {
                let _ = std::fs::remove_file(file.path());
            }
        }
    }
}

/// Read the history, `edit` it and put it back. `written` is called between writing
/// the new file and putting it in place, for the test.
fn change(profile_dir: &Path, edit: &dyn Fn(&mut Vec<Played>), written: &dyn Fn()) -> io::Result<()> {
    // The launcher and a client can both be here, and each would put back what the
    // other just changed. On the folder, because the file itself is replaced. A
    // filesystem without locks still gets the change.
    let folder = std::fs::File::open(profile_dir)?;
    let _ = folder.lock();
    change_locked(profile_dir, edit, written)
}

fn change_locked(profile_dir: &Path, edit: &dyn Fn(&mut Vec<Played>), written: &dyn Fn()) -> io::Result<()> {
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
    edit(&mut games);
    file.write_all(&serde_json::to_vec(&games)?)?;
    // Or a power cut can leave the new name on an empty file, and with it goes
    // every game there was.
    file.sync_all()?;
    written();
    match std::fs::rename(&tmp, path_in(profile_dir)) {
        // Cleared since it was read, so what was read must not come back.
        Err(e) if e.kind() == io::ErrorKind::NotFound => change_locked(profile_dir, edit, written),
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
        change(dir.path(), &|games| add_to(games, session(1, 5)), &clear_once).unwrap();
        assert_eq!(load(dir.path()).unwrap(), [session(1, 5)]);
        // What a crash left goes as well.
        std::fs::write(tmp_in(dir.path()), "[]").unwrap();
        clear_both(dir.path(), &dir.path().join("icons")).unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn one_game_is_removed_with_its_pictures_and_the_rest_stays() {
        let dir = tempfile::tempdir().unwrap();
        [1, 12, 2].into_iter().for_each(|universe| add(dir.path(), session(universe, 60)).unwrap());
        remove(dir.path(), 1).unwrap();
        assert_eq!(load(dir.path()).unwrap(), [session(2, 60), session(12, 60)]);
        let icons = dir.path().join("icons");
        std::fs::create_dir_all(icons.join("square")).unwrap();
        let files = ["1-480.jpg", "12-480.jpg", "square/1-150.jpg", "square/12-150.jpg"].map(|file| icons.join(file));
        files.iter().for_each(|file| std::fs::write(file, "").unwrap());
        remove_pictures(&icons, 1);
        assert_eq!(files.map(|file| file.exists()), [false, true, false, true]);
    }

    #[test]
    fn a_removal_during_a_save_waits_and_neither_undoes_the_other() {
        let dir = tempfile::tempdir().unwrap();
        [1, 2].into_iter().for_each(|universe| add(dir.path(), session(universe, 60)).unwrap());
        std::thread::scope(|scope| {
            let meanwhile = || {
                scope.spawn(|| remove(dir.path(), 1).unwrap());
                std::thread::sleep(std::time::Duration::from_millis(100));
            };
            change(dir.path(), &|games| add_to(games, session(2, 5)), &meanwhile).unwrap();
        });
        assert_eq!(load(dir.path()).unwrap(), [session(2, 65)]);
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
