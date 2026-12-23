//! What this session adds to the profile's play history: how long each game ran,
//! where its server was and how well it ran.
//!
//! The launcher shows it; nothing here appears in the game (ADR-083). Leaving is
//! not always seen, because closing the window in a game ends the run without
//! it. So this is also saved where the pump ends, and every minute until then.

use std::path::PathBuf;
use std::sync::{mpsc, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use cordial_host_core::play_history::{self, Played};

use crate::android::frame_pacing;
use crate::server_place;

const EVERY: Duration = Duration::from_secs(60);

struct Session {
    /// `seconds` in here is always zero: the file has the total.
    game: Played,
    address: String,
    /// Up to when the time played has been saved.
    counted: Instant,
}

/// Writes to the history on a thread of its own, since the pump must not wait
/// for a disk. One thread for all of them, so they are written in order.
struct Writer {
    to: mpsc::Sender<Played>,
    thread: JoinHandle<()>,
}

impl Writer {
    fn new(profile_dir: PathBuf) -> Writer {
        let (to, saves) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            for entry in saves {
                if let Err(e) = play_history::add(&profile_dir, entry) {
                    tracing::warn!(target: "game", "could not save the play history: {e}");
                }
            }
        });
        Writer { to, thread }
    }

    /// Returns when everything is written.
    fn finish(self) {
        drop(self.to);
        let _ = self.thread.join();
    }
}

struct Now {
    session: Option<Session>,
    /// From the first game to the end of the run.
    writer: Option<Writer>,
}

static NOW: Mutex<Now> = Mutex::new(Now { session: None, writer: None });

fn now() -> MutexGuard<'static, Now> {
    NOW.lock().unwrap_or_else(|e| e.into_inner())
}

impl Now {
    fn save(&mut self) {
        let (Some(session), Some(writer)) = (&mut self.session, &self.writer) else { return };
        let seconds = session.counted.elapsed().as_secs();
        session.counted += Duration::from_secs(seconds);
        let (fps, low_fps) = frame_pacing::session_fps().unzip();
        let last_played = std::time::UNIX_EPOCH.elapsed().map_or(0, |since| since.as_secs());
        let _ = writer.to.send(Played { seconds, fps, low_fps, last_played, ..session.game.clone() });
    }

    fn end_session(&mut self) {
        self.save();
        self.session = None;
    }
}

pub fn joined(universe: u64, place: u64) {
    let mut now = now();
    // Another place of the same game: a teleport, which is not a new session.
    if now.session.as_ref().is_some_and(|session| session.game.universe == universe) {
        return;
    }
    now.end_session();
    now.writer.get_or_insert_with(|| Writer::new(crate::profile::active()));
    let game = Played { universe, place, ..Default::default() };
    now.session = Some(Session { game, address: String::new(), counted: Instant::now() });
    frame_pacing::count_session();
}

/// What Roblox calls the game. `place` is its first one: a session can start in
/// a place that only a teleport can reach.
pub fn named(universe: u64, details: &crate::roblox_api::GameDetails) {
    if let Some(session) = now().session.as_mut().filter(|session| session.game.universe == universe) {
        session.game.name.clone_from(&details.name);
        session.game.creator.clone_from(&details.creator);
        session.game.place = details.root_place.unwrap_or(session.game.place);
    }
}

/// Look the server up, on its own thread: a silent one takes seconds.
pub fn server(address: &str) {
    if let Some(session) = now().session.as_mut() {
        address.clone_into(&mut session.address);
        (session.game.server, session.game.ping_ms) = (None, None);
    }
    let address = address.to_owned();
    std::thread::spawn(move || {
        let (place, ping) = server_place::locate(&address);
        let shown = ping.map_or_else(|| "not known".to_owned(), |ping| format!("{} ms", ping.as_millis()));
        tracing::info!(target: "game", "server place {}, ping {shown}", place.unwrap_or("not known"));
        if let Some(session) = now().session.as_mut().filter(|session| session.address == address) {
            session.game.server = place.map(str::to_owned);
            session.game.ping_ms = ping.map(|ping| ping.as_millis().max(1) as u32);
        }
    });
}

/// Save what is due.
pub fn tick() {
    let mut now = now();
    if now.session.as_ref().is_some_and(|session| session.counted.elapsed() >= EVERY) {
        now.save();
    }
}

/// The player left the game.
pub fn end() {
    now().end_session();
}

/// The run is over. Waits for the disk, because the profile is another client's
/// to open as soon as this process is gone.
pub fn finish() {
    let mut now = now();
    now.end_session();
    let writer = now.writer.take();
    drop(now);
    if let Some(writer) = writer {
        writer.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saves_are_written_in_order_and_all_of_them_before_the_end() {
        let dir = std::env::temp_dir().join(format!("cordial-play-session-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let writer = Writer::new(dir.clone());
        for i in 0..20 {
            let game = Played { universe: i % 2, seconds: 1, last_played: i, ..Default::default() };
            writer.to.send(game).unwrap();
        }
        writer.finish();
        let games = play_history::load(&dir).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();
        let games: Vec<_> = games.iter().map(|game| (game.universe, game.seconds, game.last_played)).collect();
        assert_eq!(games, [(1, 10, 19), (0, 10, 18)]);
    }
}
