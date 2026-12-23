//! What this session adds to the profile's play history: how long each game ran,
//! where its server was and how well it ran.
//!
//! The launcher shows it; nothing here appears in the game (ADR-083). Leaving is
//! not always seen, because closing the window in a game ends the run without
//! it. So this is also saved where the pump ends, and every minute until then.

use std::sync::Mutex;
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

static NOW: Mutex<Option<Session>> = Mutex::new(None);

fn now() -> std::sync::MutexGuard<'static, Option<Session>> {
    NOW.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn joined(universe: u64, place: u64) {
    let mut now = now();
    // Another place of the same game: a teleport, which is not a new session.
    if now.as_ref().is_some_and(|session| session.game.universe == universe) {
        return;
    }
    end_session(&mut now);
    let game = Played { universe, place, ..Default::default() };
    *now = Some(Session { game, address: String::new(), counted: Instant::now() });
    frame_pacing::count_session();
}

/// What Roblox calls the game. `place` is its first one: a session can start in
/// a place that only a teleport can reach.
pub fn named(universe: u64, details: &crate::roblox_api::GameDetails) {
    if let Some(session) = now().as_mut().filter(|session| session.game.universe == universe) {
        session.game.name.clone_from(&details.name);
        session.game.creator.clone_from(&details.creator);
        session.game.place = details.root_place.unwrap_or(session.game.place);
    }
}

/// Look the server up, on its own thread: a silent one takes seconds.
pub fn server(address: &str) {
    if let Some(session) = now().as_mut() {
        address.clone_into(&mut session.address);
        (session.game.server, session.game.ping_ms) = (None, None);
    }
    let address = address.to_owned();
    std::thread::spawn(move || {
        let (place, ping) = server_place::locate(&address);
        tracing::info!(target: "game", "server place {}, ping {ping:?}", place.unwrap_or("not known"));
        if let Some(session) = now().as_mut().filter(|session| session.address == address) {
            session.game.server = place.map(str::to_owned);
            session.game.ping_ms = ping.map(|ping| ping.as_millis().max(1) as u32);
        }
    });
}

/// Save what is due, off this thread: the pump must not wait for a disk.
pub fn tick() {
    let Ok(now) = NOW.try_lock() else { return };
    if now.as_ref().is_some_and(|session| session.counted.elapsed() >= EVERY) {
        drop(now);
        std::thread::spawn(|| {
            if let Some(session) = self::now().as_mut() {
                save(session);
            }
        });
    }
}

/// The player left, or the run is over.
pub fn end() {
    end_session(&mut now());
}

fn end_session(now: &mut Option<Session>) {
    if let Some(mut session) = now.take() {
        save(&mut session);
    }
}

fn save(session: &mut Session) {
    let seconds = session.counted.elapsed().as_secs();
    session.counted += Duration::from_secs(seconds);
    let (fps, low_fps) = frame_pacing::session_fps().unzip();
    let last_played = std::time::UNIX_EPOCH.elapsed().map_or(0, |since| since.as_secs());
    let entry = Played { seconds, fps, low_fps, last_played, ..session.game.clone() };
    if let Err(e) = play_history::add(&crate::profile::active(), entry) {
        tracing::warn!(target: "game", "could not save the play history: {e}");
    }
}
