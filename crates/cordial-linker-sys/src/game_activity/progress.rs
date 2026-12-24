use super::*;

/// The focused box's spec, or `None` when nothing is focused or the engine
/// gave Cordial no `NativeTextBoxInfo` for it.
///
/// `None` is not a zeroed box. A caller must not fall back to drawing an
/// editor at the origin: an editor in the wrong place reads as a layout bug
/// and hides the fact that the value never arrived.
/// How many times the engine has reported a place finished loading.
///
/// Both `gameLoadedCallback` and `onGameLoaded` bump it, because either
/// means the join completed and different builds have been seen to call
/// different ones. The join watchdog waits for this to move; it is a count
/// rather than a flag so a second join in the same session is visible.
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
