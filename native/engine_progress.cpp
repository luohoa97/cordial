// How far the engine has got, as it says itself: the app shell, places,
// experiences and its flags. The JNI classes note each announcement and the Rust
// side reads the counts.

#include <atomic>

/// How many times the engine has said a place finished loading, and which one.
///
/// `NativeGLJavaInterface::gameLoadedCallback` and `NativeHelper::onGameLoaded`
/// both report it and both bump this counter, so the join watchdog need not know
/// which build calls which.
static std::atomic<unsigned> g_games_loaded{0};
static std::atomic<long long> g_last_place{0};

extern "C" void cordial_note_game_loaded(long long place_id) {
    g_games_loaded.fetch_add(1, std::memory_order_release);
    g_last_place.store(place_id, std::memory_order_release);
}

extern "C" unsigned cordial_games_loaded(void) {
    return g_games_loaded.load(std::memory_order_acquire);
}

/// How many times the app shell's own DataModel (place 0) has loaded, once per
/// start of the Lua app. Bumped by `NativeHelper::onGameLoaded` alone, because
/// the engine makes both callbacks for one load and this one has to be a count
/// of starts. `deeplink.rs` holds a link until the last of them.
static std::atomic<unsigned> g_app_loads{0};

extern "C" void cordial_note_app_loaded(void) {
    g_app_loads.fetch_add(1, std::memory_order_release);
}

extern "C" unsigned cordial_app_loads(void) {
    return g_app_loads.load(std::memory_order_acquire);
}

/// How many times the engine has said an experience is starting, which is
/// earlier than a load: it follows a press of Play by a moment and comes before
/// the new DataModel's surface and its first frame. Counted for
/// `input::NewGameSeed`, which wants to start offering input as soon as the new
/// DataModel exists rather than once it has already decided what the movement
/// controls are (#29).
static std::atomic<unsigned> g_experience_starts{0};

/// Whether the last experience announcement was a start and not a stop, which is
/// what holds the screen on (`wayland/idle.rs`). A flag and not a pair of
/// counts, so an unmatched announcement cannot leave it stuck.
static std::atomic<bool> g_in_experience{false};

extern "C" void cordial_note_experience_start(void) {
    g_experience_starts.fetch_add(1, std::memory_order_release);
    g_in_experience.store(true, std::memory_order_release);
}

extern "C" void cordial_note_experience_stop(void) {
    g_in_experience.store(false, std::memory_order_release);
}

extern "C" bool cordial_in_experience(void) {
    return g_in_experience.load(std::memory_order_acquire);
}

extern "C" unsigned cordial_experience_starts(void) {
    return g_experience_starts.load(std::memory_order_acquire);
}

/// Whether the engine has announced `Home` as ready. The startup freeze (#92)
/// depends on whether `postClientSettingsLoadedInitialization3` lands before or
/// after the render job's first step, about 30 ms after this announcement, so
/// the post can be held until then.
static std::atomic<unsigned> g_home_ready{0};

extern "C" void cordial_note_home_ready(void) {
    g_home_ready.fetch_add(1, std::memory_order_release);
}

extern "C" unsigned cordial_home_ready(void) {
    return g_home_ready.load(std::memory_order_acquire);
}

/// How many times the engine has reported `HOME_PAGE_INTERACTIVE`, later than
/// `APP_READY Home`. The late post-settings call is held until this on a slow
/// network: posting while startup HTTP is outstanding wedges the render thread,
/// at Home + 80 ms still 1 or 2 presents in a minute (ADR-076).
static std::atomic<unsigned> g_home_interactive{0};

extern "C" void cordial_note_home_interactive(void) {
    g_home_interactive.fetch_add(1, std::memory_order_release);
}

extern "C" unsigned cordial_home_interactive(void) {
    return g_home_interactive.load(std::memory_order_acquire);
}

/// How many times the engine has said its flag load failed. Without a usable
/// flag cache it answers Cordial's bootstrap with `onFlagsFailed`; with one it
/// answers `onFlagsLoaded` and starts its Lua app at the first `onStart`,
/// without waiting for the post-settings call. `CORDIAL_POST_AFTER_HOME_MS`
/// has to know which (#92).
static std::atomic<unsigned> g_flags_failed{0};

extern "C" void cordial_note_flags_failed(void) {
    g_flags_failed.fetch_add(1, std::memory_order_release);
}

extern "C" unsigned cordial_flags_failed(void) {
    return g_flags_failed.load(std::memory_order_acquire);
}

extern "C" long long cordial_last_place(void) {
    return g_last_place.load(std::memory_order_acquire);
}
