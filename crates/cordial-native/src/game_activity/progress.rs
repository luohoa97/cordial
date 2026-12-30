use super::*;

/// How many times the engine has reported a place finished loading, through
/// either `gameLoadedCallback` or `onGameLoaded` (builds differ). A count, not a
/// flag, so the join watchdog sees a second join in the same session.
pub fn games_loaded() -> u32 {
    // SAFETY: a plain atomic load on the C++ side.
    unsafe { cordial_games_loaded() }
}

/// How many times the app shell itself (place 0) has loaded: once per start
/// of the Lua app.
pub fn app_loads() -> u32 {
    // SAFETY: a plain atomic load on the C++ side.
    unsafe { cordial_app_loads() }
}

/// How many times the engine has announced an experience starting, which
/// comes before [`games_loaded`] moves. Used to start `NewGameSeed`'s window
/// when the new DataModel appears rather than after it has settled.
pub fn experience_starts() -> u32 {
    // SAFETY: a plain atomic load on the C++ side.
    unsafe { cordial_experience_starts() }
}

/// Whether an experience has started and not yet stopped. Teleports within one
/// announce neither, so this stays true across them.
pub fn in_experience() -> bool {
    // SAFETY: a plain atomic load on the C++ side.
    unsafe { cordial_in_experience() }
}

/// How many times the engine has reported its flag load failed, which is
/// what a launch with no usable flag cache gets.
pub fn flags_failed() -> u32 {
    // SAFETY: a plain atomic load on the C++ side.
    unsafe { cordial_flags_failed() }
}

/// How many times the engine has announced `Home` ready. Non-zero once the
/// first Lua app has reached its home screen.
pub fn home_ready() -> u32 {
    // SAFETY: a plain atomic load on the C++ side.
    unsafe { cordial_home_ready() }
}

/// How many times the engine has reported `HOME_PAGE_INTERACTIVE` — later
/// than `home_ready`, and the point at which the home feed has been laid
/// out. The late post waits for this on a slow network.
pub fn home_interactive() -> u32 {
    // SAFETY: a plain atomic load on the C++ side.
    unsafe { cordial_home_interactive() }
}

/// The place id of the most recent load, or 0 if none has been reported.
pub fn last_place() -> i64 {
    // SAFETY: a plain atomic load on the C++ side.
    unsafe { cordial_last_place() }
}
